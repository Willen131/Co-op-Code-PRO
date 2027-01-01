//! Probe with an isolated, credential-free client. No request uses the workspace browser.
use reqwest::{Client, Proxy, Url, redirect::Policy};
use serde_json::{Value, json};
use std::{net::IpAddr, time::Duration};

#[path = "chat_browser/partition.rs"]
mod partition;
#[path = "chat_browser/proxy.rs"]
mod proxy;
pub(super) use partition::dispatch as clear;

fn loopback(url: &Url) -> bool {
    let host = url.host_str().unwrap_or_default().trim_matches(['[', ']']);
    host == "localhost"
        || host.ends_with(".localhost")
        || host.parse::<IpAddr>().is_ok_and(|addr| addr.is_loopback())
}

pub(super) fn detect(payload: &Value) -> Result<Value, String> {
    if !payload.is_null() {
        return Err("Expected no proxy detection parameters.".into());
    }
    Ok(json!(proxy::saved_address()))
}

pub(super) fn test(payload: &Value) -> Result<Value, String> {
    let address = payload["address"]
        .as_str()
        .ok_or("Missing proxy address.")?;
    let targets = payload["urls"]
        .as_array()
        .filter(|urls| (1..=10).contains(&urls.len()))
        .ok_or("Supply between 1 and 10 HTTP URLs.")?;
    let manual = if address.is_empty() {
        None
    } else {
        proxy::local(address).ok_or("Expected a loopback HTTP proxy address and port.")?;
        Some(Url::parse(&format!("http://{address}")).map_err(|_| "Invalid proxy address.")?)
    };
    let mut urls = Vec::new();
    for raw in targets {
        let raw = raw
            .as_str()
            .filter(|s| s.encode_utf16().count() <= 2048)
            .ok_or("Invalid URL.")?;
        let url = Url::parse(raw).map_err(|_| "Invalid URL.")?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
            || url.as_str() != raw
        {
            return Err("Expected a normalized HTTP URL without credentials or fragment.".into());
        }
        if !urls.contains(&url) {
            urls.push(url);
        }
    }
    let config = if manual.is_none() && urls.iter().any(|u| !loopback(u)) {
        proxy::system()?
    } else {
        proxy::System::default()
    };
    let network = move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| "Cannot start the proxy test runtime.")?;
        rt.block_on(probe(urls, manual, config))
    };
    if tokio::runtime::Handle::try_current().is_ok() {
        return std::thread::Builder::new()
            .spawn(network)
            .map_err(|_| "Cannot start proxy check.")?
            .join()
            .map_err(|_| "Proxy check interrupted.")?;
    }
    network()
}

async fn probe(
    urls: Vec<Url>,
    manual: Option<Url>,
    config: proxy::System,
) -> Result<Value, String> {
    let mut jobs = tokio::task::JoinSet::new();
    let mut results = vec![Value::Null; urls.len()];
    let mut items = urls.into_iter().enumerate();
    loop {
        while jobs.len() < 4 {
            let Some((index, url)) = items.next() else {
                break;
            };
            let proxy = if let Some(addr) = &manual {
                Some(addr.clone())
            } else if loopback(&url) {
                None
            } else {
                config.proxy(&url)?
            };
            let route = if manual.is_some() {
                "manual"
            } else if proxy.is_some() {
                "system"
            } else {
                "direct"
            };
            let mut client = Client::builder()
                .no_proxy()
                .redirect(Policy::none())
                .timeout(Duration::from_secs(8));
            if let Some(endpoint) = proxy {
                client = client.proxy(Proxy::all(endpoint).map_err(|_| "Invalid HTTP proxy.")?);
            }
            let client = client
                .build()
                .map_err(|_| "Proxy client initialization failed.")?;
            jobs.spawn(async move {
                let reply = client
                    .head(url.clone())
                    .header("cache-control", "no-store")
                    .send()
                    .await;
                let (outcome, status) = match reply {
                    Ok(response) => {
                        let code = response.status().as_u16();
                        let outcome = match code {
                            407 => "proxyAuthRequired",
                            404 | 410 => "notFound",
                            _ => "reachable",
                        };
                        (outcome, Some(code))
                    }
                    Err(err) if err.is_timeout() => ("timeout", None),
                    Err(err) if err.is_connect() && dns_failure(&err) => ("domainNotFound", None),
                    Err(_) => ("unreachable", None),
                };
                (
                    index,
                    json!({"url":url.as_str(),"route":route,"outcome":outcome,"httpStatus":status}),
                )
            });
        }
        let Some(job) = jobs.join_next().await else {
            break;
        };
        let (index, row) = job.map_err(|_| "Proxy check interrupted.")?;
        results[index] = row;
    }
    Ok(Value::Array(results))
}

fn dns_failure(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut cause = error.source();
    while let Some(e) = cause {
        if e.downcast_ref::<std::io::Error>()
            .is_some_and(|e| matches!(e.raw_os_error(), Some(11001..=11004)))
            || e.to_string().to_ascii_lowercase().contains("dns error")
        {
            return true;
        }
        cause = e.source();
    }
    false
}

#[cfg(test)]
#[path = "chat_browser/tests.rs"]
mod tests;
