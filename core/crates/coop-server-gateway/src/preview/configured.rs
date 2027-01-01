//! Probe only explicitly configured loopback web URLs, without following redirects.
use super::*;
use crate::{GatewayError, ws_rpc::WsRpcOutcome};
use futures_util::stream;
use reqwest::{Client, Url};
use std::collections::{BTreeMap, HashSet};

fn configured(p: &Value) -> Result<Vec<Url>, GatewayError> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let Some(raw) = p.get("configuredUrls") else {
        return Ok(out);
    };
    let urls =
        raw.as_array()
            .filter(|a| a.len() <= 32)
            .ok_or_else(|| GatewayError::BadRequest {
                reason: "Expected at most 32 configured URLs".into(),
            })?;
    for raw in urls {
        let Some(raw) = raw.as_str().filter(|s| s.len() <= 2048) else {
            continue;
        };
        let Ok(mut url) = Url::parse(raw) else {
            continue;
        };
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
        {
            continue;
        }
        match url.host_str() {
            Some("0.0.0.0") => {
                let _ = url.set_host(Some("localhost"));
            }
            Some("localhost" | "[::1]" | "127.0.0.1") => {}
            _ => continue,
        }
        let mut key = url.clone();
        key.set_fragment(None);
        if url.as_str().len() <= 2048 && seen.insert(key) {
            out.push(url);
        }
    }
    Ok(out)
}

async fn page(client: &Client, url: Url) -> Option<(u16, Value)> {
    let port = url.port_or_known_default()?;
    let response = client.get(url.clone()).send().await.ok()?;
    let headers = response.headers();
    let status = response.status().as_u16();
    let redirect = matches!(status, 301 | 302 | 303 | 307 | 308)
        && headers
            .get("location")
            .and_then(|h| h.to_str().ok())
            .is_some_and(|s| !s.trim().is_empty());
    let html = matches!(status,200..=203|206..=299)
        && headers
            .get("content-type")
            .and_then(|h| h.to_str().ok())
            .and_then(|s| s.split(';').next())
            .is_some_and(|s| {
                matches!(
                    s.trim().to_ascii_lowercase().as_str(),
                    "text/html" | "application/xhtml+xml"
                )
            });
    (redirect||html).then(||(port,json!({"host":url.host_str(),"port":port,"url":url.as_str(),"processName":null,"pid":null,"terminal":null})))
}

async fn probe(client: &Client, urls: &[Url]) -> Vec<Value> {
    let mut servers = BTreeMap::new();
    let mut replies = stream::iter(urls.iter().cloned().map(|url| page(client, url))).buffered(16);
    while let Some(response) = replies.next().await {
        if let Some((port, item)) = response {
            servers.entry(port).or_insert(item);
        }
    }
    servers.into_values().collect()
}

fn chunk(servers: &[Value]) -> Value {
    json!({"servers":servers,"configuredUrlProbing":true,"scannedAt":crate::auth_schema::format_unix_secs_rfc3339(unix_now_secs())})
}

pub(super) async fn subscribe(p: &Value) -> Result<WsRpcOutcome, GatewayError> {
    let urls = configured(p)?;
    let client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(1))
        .resolve_to_addrs(
            "localhost",
            &[
                ([127, 0, 0, 1], 0).into(),
                (std::net::Ipv6Addr::LOCALHOST, 0).into(),
            ],
        )
        .build()
        .map_err(|_| GatewayError::ServiceUnavailable {
            reason: "Preview probing unavailable".into(),
        })?;
    let mut previous = probe(&client, &urls).await;
    let initial = chunk(&previous);
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    tokio::spawn(async move {
        if urls.is_empty() {
            tx.closed().await;
            return;
        }
        loop {
            tokio::select! {_=tx.closed()=>break,_=tokio::time::sleep(Duration::from_secs(15))=>{}}
            let next = probe(&client, &urls).await;
            if next != previous {
                if tx.send(chunk(&next)).await.is_err() {
                    break;
                }
                previous = next;
            }
        }
    });
    Ok(WsRpcOutcome::LiveStream {
        initial_chunks: vec![initial],
        rx,
        is_terminal: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, response::Html, routing::get};
    #[tokio::test]
    async fn configured_urls_deduplicate_by_resource_and_require_an_html_response()
    -> Result<(), Box<dyn std::error::Error>> {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let addr = listener.local_addr()?;
        let app = Router::new()
            .route("/ok", get(|| async { Html("ready") }))
            .route("/text", get(|| async { "plain" }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let payload = json!({"configuredUrls":["file:///local","https://remote.invalid",format!("http://{addr}/text"),format!("http://{addr}/ok#one"),format!("http://{addr}/ok#two")]});
        assert_eq!(configured(&payload)?.len(), 2);
        let WsRpcOutcome::LiveStream { initial_chunks, .. } = subscribe(&payload).await? else {
            return Err("no stream".into());
        };
        assert_eq!(
            initial_chunks[0]["servers"][0]["url"],
            format!("http://{addr}/ok#one")
        );
        server.abort();
        let _ = server.await;
        Ok(())
    }
}
