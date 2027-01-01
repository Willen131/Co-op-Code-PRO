//! Desktop SSH tokens stay on a direct loopback request, including when a proxy is configured.
use super::*;

pub(super) async fn request(channel: &str, p: &Value) -> Response {
    let invalid = "Invalid SSH loopback URL.";
    let mut url =
        reqwest::Url::parse(p["httpBaseUrl"].as_str().ok_or(invalid)?).map_err(|_| invalid)?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"))
    {
        return Err(invalid.into());
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| "SSH HTTP client unavailable.")?;
    let endpoint = |route: &str| format!("{}{route}", url.path().trim_end_matches('/'));
    let path = match channel {
        FETCH_SSH_ENVIRONMENT_DESCRIPTOR_CHANNEL => endpoint("/.well-known/coop/environment"),
        FETCH_SSH_SESSION_STATE_CHANNEL => endpoint("/api/auth/session"),
        BOOTSTRAP_SSH_BEARER_SESSION_CHANNEL => endpoint("/oauth/token"),
        _ => return Err("Unknown SSH operation.".into()),
    };
    url.set_path(&path);
    let field = |k: &str| {
        p[k].as_str()
            .filter(|v| !v.trim().is_empty())
            .ok_or("Missing SSH credential.")
    };
    let request = match channel {
        BOOTSTRAP_SSH_BEARER_SESSION_CHANNEL => client.post(url).form(&[
            (
                "grant_type",
                "urn:ietf:params:oauth:grant-type:token-exchange",
            ),
            ("subject_token", field("credential")?),
            (
                "subject_token_type",
                "urn:coop:params:oauth:token-type:environment-bootstrap",
            ),
            (
                "requested_token_type",
                "urn:ietf:params:oauth:token-type:access_token",
            ),
        ]),
        FETCH_SSH_SESSION_STATE_CHANNEL => client.get(url).bearer_auth(field("bearerToken")?),
        _ => client.get(url),
    };
    let mut reply = request.send().await.map_err(|_| "SSH API unavailable.")?;
    if !reply.status().is_success() {
        return Err(format!(
            "[ssh_http:{}] SSH API request failed.",
            reply.status().as_u16()
        ));
    }
    let mut data = Vec::new();
    while let Some(chunk) = reply
        .chunk()
        .await
        .map_err(|_| "SSH API response interrupted.")?
    {
        if data.len() + chunk.len() > 1024 * 1024 {
            return Err("SSH API response too large.".into());
        }
        data.extend_from_slice(&chunk);
    }
    let bad = "Invalid SSH API response.";
    let v = serde_json::from_slice::<Value>(&data).map_err(|_| bad)?;
    let valid = match channel {
        FETCH_SSH_ENVIRONMENT_DESCRIPTOR_CHANNEL => {
            v["environmentId"].as_str().is_some_and(|s| !s.is_empty())
        }
        FETCH_SSH_SESSION_STATE_CHANNEL => v["authenticated"].is_boolean(),
        _ => v["access_token"].as_str().is_some_and(|s| !s.is_empty()),
    };
    if !valid {
        return Err(bad.into());
    }
    Ok(v)
}
