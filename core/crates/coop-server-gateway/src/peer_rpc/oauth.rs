use super::*;
use crate::{
    auth::{random_b64url, random_hex},
    auth_schema::format_unix_secs_rfc3339,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use coop_server_runtime::ServerSecretStore;
use sha2::{Digest, Sha256};
use std::time::Duration;

const REDIRECT: &str = "http://127.0.0.1/coop-peer-link";
pub(super) fn client(seconds: u64) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(seconds))
        .build()
        .map_err(|_| fail())
}

fn origin(raw: &str) -> Option<String> {
    let url = reqwest::Url::parse(raw).ok()?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.fragment().is_some()
        || url.query().is_some()
    {
        return None;
    }
    let local = match url.host_str()? {
        "localhost" | "[::1]" => true,
        name => name.parse::<std::net::Ipv4Addr>().is_ok_and(|ip| {
            ip.is_loopback()
                || ip.is_private()
                || ip.octets()[0] == 100 && (64..128).contains(&ip.octets()[1])
        }),
    };
    if url.scheme() != "https" && !(url.scheme() == "http" && local) {
        return None;
    }
    Some(url.origin().ascii_serialization())
}
async fn read(request: reqwest::RequestBuilder) -> Result<Value> {
    let mut response = request
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|_| bad("Peer did not accept the request."))?;
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| fail())? {
        if data.len() + chunk.len() > 65536 {
            return Err(bad("Invalid peer response."));
        }
        data.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&data).map_err(|_| bad("Invalid peer response."))
}
pub(super) async fn describe(client: &reqwest::Client, url: &str) -> Option<Value> {
    let base = origin(url)?;
    read(client.get(format!("{base}/.well-known/coop/environment")))
        .await
        .ok()
}

pub(super) async fn connect(shell: &ShellStore, env: &str, input: &Value) -> Result<Value> {
    let client = client(8)?;
    let urls = input["urls"]
        .as_array()
        .filter(|v| (1..=12).contains(&v.len()))
        .ok_or_else(|| bad("Invalid peer URL list."))?;
    let access = field(input, "access")?;
    if !matches!(
        access,
        "read-only" | "approval-required" | "auto-accept-edits" | "auto" | "full-access"
    ) {
        return Err(bad("Invalid peer access."));
    }
    let mut origins = Vec::new();
    let mut id = input["environmentId"].as_str().map(str::to_owned);
    let mut label = String::new();
    for candidate in urls {
        let Some(base) = candidate.as_str().and_then(origin) else {
            continue;
        };
        let Some(peer) = describe(&client, &base).await else {
            continue;
        };
        let observed = field(&peer, "environmentId")?;
        if observed == env
            || id.as_deref().is_some_and(|v| v != observed)
            || peer["capabilities"]["mcpModeLimitHeader"] != true
            || peer["capabilities"]["linkFence"] != true
        {
            continue;
        }
        if origins.is_empty() {
            label = field(&peer, "label")?.to_owned();
            id = Some(observed.into());
        }
        if !origins.contains(&base) {
            origins.push(base);
        }
    }
    let primary = origins.first().ok_or_else(|| bad("No eligible peer."))?;
    let id = id.ok_or_else(fail)?;
    let previous=shell.sqlite().read(|db|Ok(db.query_row(
        "SELECT secret_name,urls_json,fenced=1 AND unixepoch(expires_at)>unixepoch() FROM peer_environment_links WHERE environment_id=?",
        [&id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,bool>(2)?))).optional()?)).map_err(|_|fail())?;
    if input.get("environmentId").is_none()
        && let Some((_, stored, true)) = &previous
        && !serde_json::from_str::<Vec<String>>(stored)
            .map_err(|_| fail())?
            .contains(primary)
    {
        return Err(bad("Peer already linked elsewhere."));
    }
    let req = |endpoint: &str| client.post(format!("{primary}/oauth/mcp/{endpoint}"));
    let registered=read(req("register").json(&json!({"client_name":"Co-op Code","redirect_uris":[REDIRECT],"software_id":"coop-peer-link"}))).await?;
    let client_id = field(&registered, "client_id")?;
    let verifier = random_b64url(32);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let state = random_b64url(16);
    let resource = format!("{primary}/mcp");
    let decision=read(req("decision").json(&json!({"authorization":{"response_type":"code","client_id":client_id,
        "redirect_uri":REDIRECT,"code_challenge":challenge,"code_challenge_method":"S256","state":state,"resource":resource},
        "decision":{"_tag":"pairing-code","access":access,"code":field(input,"pairingCode")?}}))).await?;
    let redirect = reqwest::Url::parse(field(&decision, "redirectTo")?).map_err(|_| fail())?;
    if redirect.as_str().split('?').next() != Some(REDIRECT)
        || !redirect
            .query_pairs()
            .any(|(k, v)| k == "state" && v == state)
    {
        return Err(bad("Invalid peer approval."));
    }
    let code = redirect
        .query_pairs()
        .find(|(k, _)| k == "code")
        .ok_or_else(fail)?
        .1
        .into_owned();
    let issued = read(req("token").json(
        &json!({"grant_type":"authorization_code","code":code,"redirect_uri":REDIRECT,
        "client_id":client_id,"code_verifier":verifier,"resource":resource}),
    ))
    .await?;
    let now = crate::unix_now_secs();
    let expires = issued["expires_in"]
        .as_i64()
        .filter(|s| *s > 0 && *s <= 315360000)
        .ok_or_else(fail)?;
    let secrets =
        ServerSecretStore::new(shell.home_dir().join("userdata/secrets")).map_err(|_| fail())?;
    let secret = format!("peer-link-{}", random_hex(16));
    secrets
        .create(&secret, field(&issued, "access_token")?.as_bytes())
        .map_err(|_| fail())?;
    let result = json!({"environmentId":id,"label":label,"access":access});
    let secret_name = secret.clone();
    let access = access.to_owned();
    let recorded=shell.sqlite().submit_write(move|db|{
        let current=db.query_row("SELECT secret_name FROM peer_environment_links WHERE environment_id=?",[&id],|r|r.get::<_,String>(0)).optional()?;
        if current.as_ref()!=previous.as_ref().map(|p|&p.0){return Err(coop_sqlite::SqliteError::WriteRejected{reason:"Peer changed during approval.".into()});}
        db.execute("INSERT OR REPLACE INTO peer_environment_links(environment_id,secret_name,label,urls_json,access,linked_at,expires_at,last_reached_at,last_error,fenced)
            VALUES(?1,?2,?3,?4,?5,?6,?7,?6,NULL,1)",rusqlite::params![id,secret_name,label,json!(origins).to_string(),access,
            format_unix_secs_rfc3339(now),format_unix_secs_rfc3339(now+expires)])?;
        Ok(current)
    });
    match recorded {
        Ok(Some(old)) if old.starts_with("peer-link-") => {
            let _ = secrets.delete(&old);
        }
        Err(_) => {
            let _ = secrets.delete(&secret);
            return Err(fail());
        }
        _ => {}
    }
    Ok(result)
}
