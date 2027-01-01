use super::{DownloadConfig, ExtensionError, ProxyConfig, non_empty_env};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::{
    Client, Proxy, Url,
    header::{LOCATION, RANGE},
};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            !ip.is_private()
                && !ip.is_loopback()
                && !ip.is_link_local()
                && !ip.is_documentation()
                && !matches!(
                    ip.octets(),
                    [0 | 224.., ..]
                        | [100, 64..=127, ..]
                        | [192, 0, 0, _]
                        | [192, 88, 99, _]
                        | [198, 18..=19, ..]
                )
        }
        // Only global unicast, excluding special-purpose and transition prefixes.
        IpAddr::V6(ip) => {
            matches!(ip.segments()[0], 0x2000..=0x3fff)
                && !matches!(
                    ip.segments(),
                    [0x2001, 0..=0x1ff | 0xdb8, ..] | [0x2002, ..] | [0x3fff, ..]
                )
        }
    }
}

fn public_domain(host: &str) -> bool {
    let host = host.trim_end_matches('.');
    host.contains('.')
        && host.len() <= 253
        && host.split('.').all(|part| {
            !part.is_empty()
                && part.len() <= 63
                && !part.starts_with('-')
                && !part.ends_with('-')
                && part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
        && host.parse::<IpAddr>().is_err()
        && host != "metadata.goog"
        && ![
            ".internal",
            ".localhost",
            ".local",
            ".localdomain",
            ".home.arpa",
        ]
        .iter()
        .any(|suffix| host.ends_with(suffix))
}

fn checked_answers(addresses: Vec<SocketAddr>, tls_domain: bool) -> std::io::Result<Addrs> {
    let allowed = |ip| {
        // TUN implementations use the benchmarking range as a synthetic address.
        // Only a verified HTTPS name may reach it, never a URL literal.
        public(ip)
            || (tls_domain
                && matches!(ip, IpAddr::V4(v4)
            if matches!(v4.octets(), [198, 18..=19, ..])))
    };
    if addresses.is_empty() || addresses.iter().any(|addr| !allowed(addr.ip())) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "extension DNS returned no usable public address",
        ));
    }
    Ok(Box::new(addresses.into_iter()))
}

struct PublicResolver {
    https_only: bool,
}

impl Resolve for PublicResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let tls_domain = self.https_only && public_domain(name.as_str());
        Box::pin(async move {
            // Feed exactly the checked answers to the connector to prevent rebinding.
            let answers = tokio::net::lookup_host((name.as_str(), 0)).await?;
            Ok(checked_answers(answers.collect(), tls_domain)?)
        })
    }
}

fn local_http(url: &Url) -> bool {
    url.scheme() == "http" && matches!(url.host_str(), Some("127.0.0.1" | "[::1]"))
}

pub(super) fn allowed_url(url: &Url, allow_http: bool) -> bool {
    if !url.username().is_empty()
        || url.password().is_some()
        || !(url.scheme() == "https" || (url.scheme() == "http" && allow_http))
    {
        return false;
    }
    match url.domain() {
        Some(host) => public_domain(host),
        None => {
            local_http(url)
                || url.host_str().is_some_and(|host| {
                    host.trim_matches(['[', ']'])
                        .parse::<IpAddr>()
                        .is_ok_and(public)
                })
        }
    }
}

pub(super) fn allowed_redirect(from: &Url, to: &Url, allow_http: bool) -> bool {
    allowed_url(to, allow_http)
        && !(from.scheme() == "https" && to.scheme() != "https")
        && (!local_http(to) || from.origin() == to.origin())
}

pub(super) struct NetworkPolicy {
    https: Client,
    http: Option<Client>,
    direct: bool,
    proxy_http: bool,
    trusted_http_proxy: bool,
    timeout: Duration,
}

impl NetworkPolicy {
    pub(super) fn permits(&self, url: &Url) -> bool {
        if !allowed_url(url, self.http.is_some()) {
            return false;
        }
        if local_http(url) {
            return self.direct;
        }
        // A configured CONNECT proxy is trusted for origin DNS. The host name
        // and certificate are still checked by rustls inside the tunnel.
        url.scheme() == "https"
            || !self.proxy_http
            || url.domain().is_none()
            || self.trusted_http_proxy
    }

    pub(super) async fn get(
        &self,
        raw: &str,
        offset: u64,
        id: &str,
    ) -> Result<reqwest::Response, ExtensionError> {
        let failure = |reason: &str| ExtensionError::Download {
            id: id.into(),
            reason: reason.into(),
        };
        let mut url = Url::parse(raw).map_err(|_| failure("invalid extension URL"))?;
        let start = tokio::time::Instant::now();
        // Re-select the connector after every hop, including HTTP -> HTTPS.
        for hop in 0..=5 {
            if !self.permits(&url) {
                return Err(failure("URL blocked by extension network policy"));
            }
            let client = if url.scheme() == "https" {
                &self.https
            } else {
                self.http.as_ref().ok_or_else(|| failure("HTTP disabled"))?
            };
            let mut request = client
                .get(url.clone())
                .timeout(self.timeout.saturating_sub(start.elapsed()));
            if offset > 0 {
                request = request.header(RANGE, format!("bytes={offset}-"));
            }
            let response = request
                .send()
                .await
                .map_err(|e| failure(&format!("extension request failed: {}", e.without_url())))?;
            if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
                return Ok(response);
            }
            let next = response
                .headers()
                .get(LOCATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| url.join(v).ok())
                .ok_or_else(|| failure("invalid extension redirect"))?;
            if hop == 5
                || !allowed_redirect(&url, &next, self.http.is_some())
                || (url.scheme() == "http"
                    && self.trusted_http_proxy
                    && url.origin() != next.origin())
            {
                return Err(failure("extension redirect blocked"));
            }
            url = next;
        }
        Err(failure("too many extension redirects"))
    }
}

#[cfg(any(windows, test))]
fn local_proxy(rules: &str) -> Option<String> {
    let address = if rules.contains('=') {
        rules
            .split(';')
            .filter_map(|p| p.trim().split_once('='))
            .find(|(scheme, _)| scheme.eq_ignore_ascii_case("https"))?
            .1
    } else {
        rules
    };
    let address = address.trim();
    let mut url = if address.contains("://") {
        Url::parse(address).ok()?
    } else {
        Url::parse(&format!("http://{address}")).ok()?
    };
    if !matches!(url.scheme(), "http" | "https")
        || url.port_or_known_default()? == 0
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    if url.host_str() == Some("localhost") && url.scheme() == "http" {
        url.set_host(Some("127.0.0.1")).ok()?;
    }
    matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost")).then(|| url.to_string())
}

fn system_https_proxy() -> Option<String> {
    #[cfg(windows)]
    {
        use winreg::{RegKey, enums::HKEY_CURRENT_USER};
        let settings = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings")
            .ok()?;
        let enabled: u32 = settings.get_value("ProxyEnable").ok()?;
        if enabled != 0 {
            return local_proxy(&settings.get_value::<String, _>("ProxyServer").ok()?);
        }
    }
    None
}

fn client(
    config: &DownloadConfig,
    tls: bool,
    proxy: Option<&str>,
) -> Result<Client, ExtensionError> {
    let err = |reason: &str| ExtensionError::Download {
        id: "http-client".into(),
        reason: reason.into(),
    };
    let mut builder = Client::builder()
        .no_proxy()
        .https_only(tls)
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
        .timeout(config.timeout)
        .connect_timeout(config.timeout.min(Duration::from_secs(10)))
        .read_timeout(config.timeout.min(Duration::from_secs(30)));
    if let Some(endpoint) = proxy {
        // Only the configured proxy is dialed locally, possibly on loopback.
        let proxy = Proxy::all(endpoint).map_err(|_| err("invalid extension proxy endpoint"))?;
        builder = builder.proxy(proxy);
    } else {
        builder = builder.dns_resolver(Arc::new(PublicResolver { https_only: tls }));
    }
    builder
        .build()
        .map_err(|_| err("failed to construct extension HTTP client"))
}

pub(super) fn build_http_client(config: &DownloadConfig) -> Result<NetworkPolicy, ExtensionError> {
    build_with(config, non_empty_env, system_https_proxy)
}

fn build_with(
    config: &DownloadConfig,
    env: impl Fn(&str) -> Option<String>,
    system: impl FnOnce() -> Option<String>,
) -> Result<NetworkPolicy, ExtensionError> {
    let (https, http) = match &config.proxy {
        ProxyConfig::None => (None, None),
        ProxyConfig::Custom(endpoint) => (Some(endpoint.clone()), Some(endpoint.clone())),
        ProxyConfig::Env => (
            env("HTTPS_PROXY")
                .or_else(|| env("https_proxy"))
                .or_else(system),
            env("HTTP_PROXY").or_else(|| env("http_proxy")),
        ),
    };
    Ok(NetworkPolicy {
        https: client(config, true, https.as_deref())?,
        http: config
            .allow_insecure_http
            .then(|| client(config, false, http.as_deref()))
            .transpose()?,
        direct: matches!(config.proxy, ProxyConfig::None),
        proxy_http: http.is_some(),
        trusted_http_proxy: matches!(config.proxy, ProxyConfig::Custom(_)),
        timeout: config.timeout,
    })
}

#[cfg(test)]
#[path = "download_dns_tests.rs"]
mod tests;
