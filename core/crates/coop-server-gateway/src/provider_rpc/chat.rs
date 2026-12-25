//! Official OpenID discovery and verified ChatGPT profile transfer.
use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use reqwest::{Client, Url};
use ring::signature;
use std::time::Duration;
#[path = "chat_login.rs"]
pub(super) mod login;

#[cfg(test)]
#[path = "chat_tests.rs"]
mod tests;

const ISSUER: &str = "https://auth.openai.com";
const SCOPE: &str = "chatgpt.tokens.use.direct";
const RESOURCE: &str = "https://api.openai.com/v1";

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn official(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).map_err(|_| denied())?;
    if url.origin().ascii_serialization() != ISSUER
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(denied());
    }
    Ok(url)
}

fn client_id(s: &str) -> bool {
    s.strip_prefix("oaiapp_").is_some_and(|id| {
        !id.is_empty()
            && id.len() < 512
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
    })
}

pub(super) fn callback(raw: &str, target: &str, state: &str) -> Result<Url> {
    if raw.len() > 16384 || state.is_empty() {
        return Err(denied());
    }
    let raw = raw.trim();
    let url = Url::parse(&if raw.contains("://") {
        raw.into()
    } else {
        format!("http://{raw}")
    })
    .map_err(|_| denied())?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || format!("{}{}", url.origin().ascii_serialization(), url.path()) != target
    {
        return Err(denied());
    }
    let single = |key: &str| -> Result<Option<String>> {
        let mut values = url
            .query_pairs()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| v.into_owned());
        let first = values.next();
        if values.next().is_some() || first.as_ref().is_some_and(String::is_empty) {
            return Err(denied());
        }
        Ok(first)
    };
    if single("state")?.as_deref() != Some(state)
        || single("client_id")?.is_some_and(|s| !client_id(&s))
        || single("error")?.is_some() == single("code")?.is_some()
    {
        return Err(denied());
    }
    Ok(url)
}

async fn fetch(request: reqwest::RequestBuilder) -> Result<Value> {
    let failed = || unavailable("ChatGPT sign-in service unavailable.");
    let mut res = request.send().await.map_err(|_| failed())?;
    if !res.status().is_success() {
        return Err(failed());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(|_| failed())? {
        if bytes.len() + chunk.len() > 1024 * 1024 {
            return Err(failed());
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| failed())
}

struct Discovery {
    revoke: Option<Url>,
    client: Client,
    authorize: Url,
    token: Url,
    jwks: Url,
}
impl Discovery {
    async fn open() -> Result<Self> {
        let client = Client::builder()
            .https_only(true)
            .timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| denied())?;
        let body = fetch(client.get(format!("{ISSUER}/.well-known/openid-configuration"))).await?;
        if body["issuer"] != ISSUER {
            return Err(denied());
        }
        let revoke = body
            .get("revocation_endpoint")
            .map(|_| official(field(&body, "revocation_endpoint")?))
            .transpose()?;
        Ok(Self {
            revoke,
            authorize: official(field(&body, "authorization_endpoint")?)?,
            token: official(field(&body, "token_endpoint")?)?,
            jwks: official(field(&body, "jwks_uri")?)?,
            client,
        })
    }
    async fn keys(&self) -> Result<Value> {
        fetch(self.client.get(self.jwks.clone())).await
    }
}

pub(super) async fn revoke(session: &Value) -> Result<()> {
    let Some(token) = session["refreshToken"].as_str().filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let id = field(session, "clientId")?;
    if !client_id(id) || session["issuer"] != ISSUER {
        return Err(denied());
    }
    let discovery = Discovery::open().await?;
    let endpoint = discovery.revoke.ok_or_else(denied)?;
    let result = discovery
        .client
        .post(endpoint)
        .form(&[
            ("token", token),
            ("token_type_hint", "refresh_token"),
            ("client_id", id),
        ])
        .send()
        .await
        .map_err(|_| denied())?;
    if result.status() != 200 {
        return Err(denied());
    }
    Ok(())
}

fn decode(raw: &str) -> Result<Vec<u8>> {
    B64.decode(raw).map_err(|_| denied())
}
fn verify(token: &str, client: &str, set: &Value, now: i64) -> Result<Value> {
    if token.len() > 16384 || !client_id(client) {
        return Err(denied());
    }
    let (input, sig) = token.rsplit_once('.').ok_or_else(denied)?;
    let (header, payload) = input.split_once('.').ok_or_else(denied)?;
    let header: Value = serde_json::from_slice(&decode(header)?).map_err(|_| denied())?;
    let kid = field(&header, "kid")?;
    let alg = field(&header, "alg")?;
    if header.get("crit").is_some() || header.get("b64").is_some() {
        return Err(denied());
    }
    let mut keys = set["keys"]
        .as_array()
        .ok_or_else(denied)?
        .iter()
        .filter(|key| {
            key["kid"] == kid
                && key.get("use").is_none_or(|v| v == "sig")
                && key.get("alg").is_none_or(|v| v == alg)
                && key.get("key_ops").is_none_or(|v| {
                    v.as_array()
                        .is_some_and(|ops| ops.iter().any(|op| op == "verify"))
                })
        });
    let key = keys.next().ok_or_else(denied)?;
    if keys.next().is_some() {
        return Err(denied());
    }
    let signature = decode(sig)?;
    match (alg, field(key, "kty")?) {
        ("RS256", "RSA") => signature::RsaPublicKeyComponents {
            n: decode(field(key, "n")?)?,
            e: decode(field(key, "e")?)?,
        }
        .verify(
            &signature::RSA_PKCS1_2048_8192_SHA256,
            input.as_bytes(),
            &signature,
        )
        .map_err(|_| denied())?,
        ("ES256", "EC") if key["crv"] == "P-256" => {
            let mut point = vec![4];
            for coord in ["x", "y"] {
                let b = decode(field(key, coord)?)?;
                if b.len() != 32 {
                    return Err(denied());
                }
                point.extend(b);
            }
            signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, point)
                .verify(input.as_bytes(), &signature)
                .map_err(|_| denied())?;
        }
        _ => return Err(denied()),
    }
    let claims: Value = serde_json::from_slice(&decode(payload)?).map_err(|_| denied())?;
    let aud = &claims["aud"];
    if claims["iss"] != ISSUER
        || (aud != client
            && !aud
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v == client) && a.iter().all(Value::is_string)))
        || claims["exp"].as_i64().is_none_or(|exp| exp <= now - 5)
        || claims
            .get("nbf")
            .is_some_and(|v| v.as_i64().is_none_or(|nbf| nbf > now + 5))
        || claims.get("azp").is_some_and(|v| v != client)
        || !(claims["email"].is_null() || claims["email"].is_string())
    {
        return Err(denied());
    }
    field(&claims, "sub")?;
    Ok(claims)
}

fn registration(value: &Value) -> Result<()> {
    if !client_id(field(value, "clientId")?)
        || value.get("subject").is_some_and(|v| !v.is_string())
        || !(value["email"].is_null() || value["email"].is_string())
        || value.get("connectionLabel").is_some_and(|v| !v.is_string())
        || value.get("sharingEnabled").is_some_and(|v| !v.is_boolean())
        || value
            .get("idTokenHint")
            .is_some_and(|v| v.as_str().is_none_or(|s| s.len() > 16384))
    {
        return Err(denied());
    }
    if value.get("redirectUri").is_some() {
        let uri = field(value, "redirectUri")?;
        let url = Url::parse(uri).map_err(|_| denied())?;
        if !matches!(url.host_str(), Some("localhost" | "127.0.0.1"))
            || !url.port().is_some_and(|p| p > 0)
            || format!(
                "http://{}:{}/auth/callback",
                url.host_str().unwrap_or_default(),
                url.port().unwrap_or_default()
            ) != uri
        {
            return Err(denied());
        }
    }
    Ok(())
}
fn precheck(profile: &Value, now: i64) -> Result<()> {
    let c = &profile["credentials"];
    let r = &profile["registration"];
    registration(r)?;
    if c["clientId"] != r["clientId"]
        || c["issuer"] != ISSUER
        || c["subject"] != r["subject"]
        || r.get("email").is_some_and(|v| v != &c["email"])
        || c["expiresAt"].as_f64().is_none_or(|exp| exp <= now as f64)
        || c["scopes"]
            .as_array()
            .is_none_or(|v| !v.iter().any(|s| s == SCOPE) || !v.iter().all(Value::is_string))
        || field(c, "accessToken")?.len() > 16384
        || field(c, "idToken")?.len() > 16384
        || c.get("refreshToken")
            .is_none_or(|v| !v.is_null() && v.as_str().is_none_or(|s| s.len() > 16384))
        || c.get("earliestRefreshAt")
            .is_none_or(|v| !v.is_null() && !v.is_number())
        || c.get("email")
            .is_none_or(|v| !v.is_null() && !v.is_string())
    {
        return Err(denied());
    }
    Ok(())
}
fn validate(profile: &Value, keys: &Value, now: i64) -> Result<()> {
    precheck(profile, now)?;
    let c = &profile["credentials"];
    let claims = verify(
        field(c, "idToken")?,
        field(c, "clientId")?,
        keys,
        now / 1000,
    )?;
    if claims["sub"] != c["subject"] || claims["email"] != c["email"] {
        return Err(denied());
    }
    Ok(())
}

pub(super) async fn verify_transfer(profile: &Value) -> Result<()> {
    precheck(profile, now_ms())?;
    let keys = Discovery::open().await?.keys().await?;
    validate(profile, &keys, now_ms())
}
