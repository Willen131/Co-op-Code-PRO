use super::*;
use reqwest::{Client, Url, header, redirect::Policy};
use std::{
    net::{IpAddr, Ipv4Addr},
    time::Duration,
};

fn public_v4(ip: Ipv4Addr) -> bool {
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

pub(super) fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => public_v4(v),
        // Reject tunnelling, translation and scoped addresses even if the suffix looks public.
        IpAddr::V6(v) => {
            matches!(v.segments()[0], 0x2000..=0x3fff)
                && !matches!(
                    v.segments(),
                    [0x2001, 0..=0x1ff | 0xdb8, ..] | [0x2002, ..] | [0x3fff, ..]
                )
        }
    }
}

pub(super) fn validate(raw: &str) -> Result<Url, McpError> {
    let url = Url::parse(raw.trim()).map_err(|_| invalid("Invalid URL."))?;
    let host = url
        .host_str()
        .ok_or_else(denied)?
        .trim_matches(['[', ']'])
        .trim_end_matches('.');
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || matches!(host, "" | "localhost" | "metadata" | "metadata.goog")
        || [".internal", ".localhost", ".local"]
            .iter()
            .any(|suffix| host.ends_with(suffix))
        || host.parse().is_ok_and(|ip| !public(ip))
    {
        return Err(denied());
    }
    Ok(url)
}

fn clean_html(raw: &str) -> Result<String, McpError> {
    let mut content = raw.to_owned();
    for pattern in [
        r"(?is)<script\b[^>]*>.*?</script>",
        r"(?is)<style\b[^>]*>.*?</style>",
        r"(?is)<noscript\b[^>]*>.*?</noscript>",
        r"(?s)<[^>]+>",
        r"[ \t]+",
    ] {
        let re = regex::Regex::new(pattern).map_err(|_| invalid("Invalid HTML filter."))?;
        content = re.replace_all(&content, " ").into_owned();
    }
    Ok(content.trim().to_owned())
}

pub(super) async fn get(raw: &str, limit: usize, offset: usize) -> ResultValue {
    let mut url = validate(raw)?;
    let network = || invalid("Public URL unavailable.");
    for _ in 0..=4 {
        let host = url.host_str().ok_or_else(denied)?.trim_matches(['[', ']']);
        let port = url.port_or_known_default().ok_or_else(denied)?;
        let addresses = tokio::net::lookup_host((host, port))
            .await
            .map_err(|_| network())?
            .collect::<Vec<_>>();
        if addresses.is_empty() || addresses.iter().any(|a| !public(a.ip())) {
            return Err(denied());
        }
        // Pin the validated answers and repeat the check for each redirect.
        let client = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .resolve_to_addrs(host, &addresses)
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| network())?;
        let mut response = client
            .get(url.clone())
            .header(
                header::ACCEPT,
                "text/plain, text/markdown, text/html, application/json;q=0.9, */*;q=0.5",
            )
            .send()
            .await
            .map_err(|_| network())?;
        let status = response.status();
        if status.is_redirection()
            && let Some(location) = response.headers().get(header::LOCATION)
        {
            let next = url
                .join(location.to_str().map_err(|_| network())?)
                .map_err(|_| network())?;
            url = validate(next.as_str())?;
            continue;
        }
        let mime = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let mut bytes = Vec::new();
        let mut truncated = false;
        while !status.is_redirection()
            && let Some(chunk) = response.chunk().await.map_err(|_| network())?
        {
            let remaining = 131_072 - bytes.len();
            bytes.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
            if chunk.len() > remaining {
                truncated = true;
                break;
            }
        }
        let raw = String::from_utf8_lossy(&bytes);
        let content = if mime.to_ascii_lowercase().contains("text/html") {
            clean_html(&raw)?
        } else {
            raw.into_owned()
        };
        let mut chars = content.chars().skip(offset);
        let content = chars.by_ref().take(limit).collect::<String>();
        let next = chars.next().map(|_| offset + limit);
        return Ok(
            json!({"url":url.as_str(),"status":status.as_u16(),"contentType":mime,"truncated":truncated || next.is_some(),"clamped":truncated,
                "nextOffset":next,"content":content}),
        );
    }
    Err(invalid("Too many redirects."))
}

pub(super) async fn fetch(raw: &str, limit: usize, offset: usize) -> ResultValue {
    tokio::time::timeout(Duration::from_secs(10), get(raw, limit, offset))
        .await
        .map_err(|_| invalid("URL fetch timed out."))?
}
