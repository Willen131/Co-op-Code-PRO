//! Research data is fetched through the same public-network guard as coop_web_fetch.
use super::super::tk_agent::fetch_public;
use super::generator::guard;
use super::{Failure, LIMIT, Outcome};
use reqwest::Url;
use serde_json::{Value, json};

const INVALID: Failure = Failure(
    "invalid_context",
    "Official sources must be public HTTPS URLs without credentials.",
);

fn public_url(raw: &str, keys: &[String]) -> Outcome<Url> {
    if guard(raw, "block", keys)? != raw {
        return Err(INVALID);
    }
    let mut url = Url::parse(raw).map_err(|_| INVALID)?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.domain().is_none_or(|host| {
            !host.contains('.')
                || host.ends_with(".local")
                || host.ends_with(".localhost")
                || host.ends_with(".internal")
        })
    {
        return Err(INVALID);
    }
    for (key, value) in url.query_pairs() {
        if ["key", "token", "password", "secret", "signature", "auth"]
            .iter()
            .any(|k| key.to_lowercase().contains(k))
        {
            return Err(INVALID);
        }
        guard(&value, "block", keys)?;
    }
    url.set_fragment(None);
    Ok(url)
}

pub(super) async fn collect(
    task: &Value,
    budget: usize,
    keys: &[String],
    mode: &str,
) -> Outcome<Vec<Value>> {
    let mut urls = Vec::new();
    for raw in task["official_urls"].as_array().into_iter().flatten() {
        let url = public_url(raw.as_str().ok_or(INVALID)?, keys)?;
        if !urls.contains(&url) {
            urls.push(url);
        }
    }
    if urls.is_empty() {
        let query = task["search_query"]
            .as_str()
            .or_else(|| task["objective"].as_str())
            .unwrap_or_default()
            .to_lowercase();
        let words = query
            .split(|c: char| !c.is_alphanumeric())
            .collect::<Vec<_>>();
        for (name, start) in [
            ("python", "https://www.python.org/downloads/"),
            ("node", "https://nodejs.org/en/download"),
            ("nodejs", "https://nodejs.org/en/download"),
            ("rust", "https://www.rust-lang.org/learn"),
            ("golang", "https://go.dev/doc/devel/release"),
            (
                "sqlite",
                if words.contains(&"wal") {
                    "https://sqlite.org/wal.html"
                } else {
                    "https://sqlite.org/docs.html"
                },
            ),
            ("postgresql", "https://www.postgresql.org/docs/"),
            ("react", "https://react.dev/reference/react"),
            ("electron", "https://www.electronjs.org/docs/latest/"),
            ("typescript", "https://www.typescriptlang.org/docs/"),
            ("pnpm", "https://pnpm.io/installation"),
        ] {
            if words.contains(&name) {
                let url = public_url(start, keys)?;
                if !urls.contains(&url) {
                    urls.push(url);
                }
            }
        }
    }
    if urls.is_empty() {
        return Err(Failure(
            "invalid_context",
            "Supply official_urls for this research topic.",
        ));
    }
    let mut evidence = Vec::new();
    let capacity = budget / urls.len().min(5);
    if capacity < 512 {
        return Err(LIMIT);
    }
    for url in urls.into_iter().take(5) {
        let Ok(text) = fetch_public(url.as_str()).await else {
            continue;
        };
        let safe = guard(&text, mode, keys)?;
        if safe.trim().is_empty() {
            continue;
        }
        let title = url.domain().ok_or(INVALID)?;
        let excerpt = safe
            .chars()
            .take((capacity / 2).min(4000))
            .collect::<String>();
        evidence.push(
            json!({"id":format!("source-{}",evidence.len()+1),"title":title,"url":url.as_str(),
            "type":"official","excerpt":excerpt}),
        );
    }
    if evidence.is_empty() {
        return Err(Failure("upstream", "No official source could be read."));
    }
    Ok(evidence)
}

#[test]
fn rejects_credentials_and_nonpublic_sources_before_fetch() {
    for url in [
        "http://example.org",
        "https://127.0.0.1/",
        "https://localhost/",
        "https://[::1]/",
        "https://test:pass@example.org/",
        "https://example.org?a%75th_token=x",
        "https://example.org:8443",
    ] {
        assert!(public_url(url, &[]).is_err());
    }
}
