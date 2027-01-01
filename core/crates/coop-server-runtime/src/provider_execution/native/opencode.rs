use super::*;
use coop_provider_rpc_http::{self as rpc, OpenCode2Route, OpenCodeGeneration, routes};
use reqwest::{Client, RequestBuilder, Response};
use std::collections::HashSet;
use tokio::io::AsyncReadExt;

pub(super) fn launch() -> Result<rpc::OpenCodeV1LaunchSpec> {
    let password =
        rpc::generate_opencode2_password().map_err(|_| "OpenCode password generation failed")?;
    let base_env = std::collections::BTreeMap::new();
    let mut spec = rpc::build_opencode_v1_launch("opencode", None, 0, Some(&password), &base_env);
    // Both generations share the serve command. Only the child receives this per-turn password.
    spec.env.insert(rpc::OPENCODE_PASSWORD_ENV.into(), password);
    Ok(spec)
}

fn local_origin(url: &str) -> Result<String> {
    let port = url
        .trim_end_matches('/')
        .strip_prefix("http://127.0.0.1:")
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|p| *p != 0)
        .ok_or("invalid OpenCode listener")?;
    Ok(format!("http://127.0.0.1:{port}"))
}

async fn send(request: RequestBuilder) -> Result<Response> {
    send_checked(request, None).await
}

async fn send_checked(request: RequestBuilder, rejection: Option<&mut Value>) -> Result<Response> {
    let mut resp = request
        .send()
        .await
        .map_err(|err| ProviderExecError::failed(format!("OpenCode connection failed: {err}")))?;
    if resp.status().is_success() {
        return Ok(resp);
    }
    let status = resp.status();
    let mut bytes = Vec::new();
    while bytes.len() < 8192 {
        let Ok(Some(part)) = resp.chunk().await else {
            break;
        };
        bytes.extend_from_slice(&part[..part.len().min(8192 - bytes.len())]);
    }
    let body = String::from_utf8_lossy(&bytes);
    let snippet: String = body.chars().take(512).collect();
    tracing::warn!(%status, "OpenCode HTTP request rejected");
    let raw = serde_json::from_str::<Value>(&body).unwrap_or_default();
    let detail = extract_json_error(&raw).or_else(|| {
        let trimmed = snippet.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    });
    if let Some(rejection) = rejection {
        *rejection = json!({"httpStatus":status.as_u16(),"error":raw});
    }
    Err(ProviderExecError::failed(match detail {
        Some(msg) => format!("OpenCode HTTP {}: {msg}", status.as_u16()),
        None => format!("OpenCode request rejected (HTTP {})", status.as_u16()),
    }))
}

fn record_rejection(state: &mut Turn<'_>, raw: &Value, err: &ProviderExecError) {
    if !raw.is_null()
        && let Some(reason) = err.as_reason()
    {
        state.record_failure(raw, reason);
    }
}

async fn submit(state: &mut Turn<'_>, request: RequestBuilder) -> Result<Response> {
    let mut raw = Value::Null;
    send_checked(request, Some(&mut raw))
        .await
        .inspect_err(|err| record_rejection(state, &raw, err))
}

async fn read_json(request: RequestBuilder) -> Result<Value> {
    decode_json(send(request).await?).await
}

async fn current_message(request: RequestBuilder) -> Result<Option<Value>> {
    let response = request
        .send()
        .await
        .map_err(|err| ProviderExecError::failed(format!("OpenCode connection failed: {err}")))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !response.status().is_success() {
        let status = response.status();
        let detail = decode_json(response)
            .await
            .ok()
            .and_then(|v| extract_json_error(&v));
        return Err(ProviderExecError::failed(match detail {
            Some(msg) => format!("OpenCode HTTP {}: {msg}", status.as_u16()),
            None => format!("OpenCode request rejected (HTTP {})", status.as_u16()),
        }));
    }
    Ok(Some(session_data(decode_json(response).await?)))
}

async fn decode_json(mut response: Response) -> Result<Value> {
    let mut bytes = vec![];
    while let Some(chunk) = response.chunk().await.map_err(|_| "OpenCode read failed")? {
        if bytes.len() + chunk.len() > LIMIT {
            return Err("OpenCode response too large".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| ProviderExecError::from("invalid OpenCode response"))
}

struct Server {
    http: Client,
    origin: String,
}
pub(super) struct Interrupt {
    request: RequestBuilder,
    events: Option<Box<v2::Subscription>>,
}

pub(super) async fn cancel(interrupt: Interrupt, state: &mut Turn<'_>) -> Result {
    state.end_output();
    let Some(mut events) = interrupt.events else {
        send(interrupt.request).await?;
        return Ok(());
    };
    // The HTTP acknowledgement can precede persistence of the interrupted message.
    if read_json(interrupt.request).await?["interrupted"] != true {
        return Ok(());
    }
    events.drain(state).await
}
impl Server {
    fn request(&self, route: OpenCode2Route) -> RequestBuilder {
        let url = route.url_for(&self.origin);
        self.http.request(route.method, url)
    }
    async fn generation(&self) -> Result<OpenCodeGeneration> {
        let mut info = read_json(
            self.request(routes::server_info())
                .timeout(rpc::OPENCODE_V2_INFO_TIMEOUT),
        )
        .await;
        if info.is_err() {
            info = read_json(
                self.http
                    .get(format!("{}/api/server/info", self.origin))
                    .timeout(rpc::OPENCODE_V2_INFO_TIMEOUT),
            )
            .await;
        }
        if let Ok(info) = info
            && let Some(version) = info["version"].as_str()
            && rpc::select_opencode_generation(Some(version)) == OpenCodeGeneration::V2
        {
            return Ok(OpenCodeGeneration::V2);
        }
        let health = read_json(
            self.http
                .get(format!("{}/global/health", self.origin))
                .timeout(rpc::OPENCODE_V2_INFO_TIMEOUT),
        )
        .await?;
        if health["healthy"] == true
            && health["version"]
                .as_str()
                .is_some_and(|v| v.trim_start_matches('v').starts_with("1."))
        {
            return Ok(OpenCodeGeneration::V1);
        }
        Err("unknown OpenCode server version".into())
    }
}

fn session_id(session: &Value, job: &Job) -> Result<String> {
    let id = session["id"]
        .as_str()
        .filter(|v| {
            !v.is_empty()
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        })
        .ok_or("invalid OpenCode session")?;
    if job.resume.as_deref().is_some_and(|previous| previous != id) {
        return Err("OpenCode session changed".into());
    }
    Ok(id.into())
}

mod catalog;
mod interaction;
mod usage;
mod v1;
mod v2;
use v1::v1;
#[cfg(test)]
use v1::{new_summaries, v1_message};
use v2::v2;

async fn finish_compaction(state: &mut Turn<'_>, message: &Value) -> Result {
    let previous = state.compaction.completed.then_some(state.compaction.index);
    state.compact_update("opencode", message, true).await?;
    if !state.compaction.completed || previous == Some(state.compaction.index) {
        return Ok(());
    }
    let tokens = usage::breakdown(&message["tokens"]);
    if tokens.input_tokens.is_some() && tokens.output_tokens.is_some() {
        state.compaction.ledger.add_compaction(tokens);
    }
    state.publish_usage(false).await?;
    state.evaluate_budget(None)
}

fn confirmed_summary(message: &Value, id: &str) -> Result<bool> {
    if message["type"] != "compaction" || message["id"] != id {
        return Err("Unexpected OpenCode compaction message".into());
    }
    match message["status"].as_str() {
        Some("running" | "pending") => Ok(false),
        Some("completed")
            if message["summary"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty()) =>
        {
            Ok(true)
        }
        _ => Err("OpenCode context compaction failed".into()),
    }
}

fn session_data(mut response: Value) -> Value {
    if response["data"].is_object() {
        response["data"].take()
    } else {
        response
    }
}

fn step_tokens(t: &Value) -> Option<u64> {
    t["input"]
        .as_u64()?
        .checked_add(t["output"].as_u64()?)?
        .checked_add(t["reasoning"].as_u64().unwrap_or(0))?
        .checked_add(t["cache"]["read"].as_u64().unwrap_or(0))?
        .checked_add(t["cache"]["write"].as_u64().unwrap_or(0))
}

mod reply;
use reply::Reply;

pub(super) async fn run(
    mut pipe: Pipe,
    spec: &rpc::OpenCodeV1LaunchSpec,
    interrupt: &mut Option<Interrupt>,
    job: &Job,
    state: &mut Turn<'_>,
) -> Result {
    let slug =
        rpc::parse_open_code_model_slug(model(job)?).ok_or("expected OpenCode provider/model")?;
    let url = rpc::wait_for_server_ready(
        (&mut pipe.output).take(LIMIT as u64),
        spec.timeout,
        "opencode",
    )
    .await
    .map_err(|_| "OpenCode startup failed")?;
    let origin = local_origin(&url)?;
    let mut auth = reqwest::header::HeaderValue::from_str(&rpc::basic_auth_header(
        spec.server_password
            .as_deref()
            .ok_or("missing OpenCode password")?,
    ))
    .map_err(|_| "invalid OpenCode authorization")?;
    auth.set_sensitive(true);
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(reqwest::header::AUTHORIZATION, auth);
    let http = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .default_headers(headers)
        .build()
        .map_err(|_| "OpenCode client unavailable")?;
    let server = Server { http, origin };
    let session = async {
        match server.generation().await? {
            OpenCodeGeneration::V1 => v1(&server, interrupt, job, state, slug).await,
            OpenCodeGeneration::V2 => v2(&server, false, interrupt, job, state, slug).await,
        }
    };
    let mut discard = tokio::io::sink();
    tokio::select! {
        result=session=>result,
        _=tokio::io::copy(&mut pipe.output,&mut discard)=>Err("OpenCode server exited".into()),
    }
}

pub(super) async fn run_external(
    origin: &str,
    env_vars: &[(String, String)],
    interrupt: &mut Option<Interrupt>,
    job: &Job,
    state: &mut Turn<'_>,
) -> Result {
    let slug =
        rpc::parse_open_code_model_slug(model(job)?).ok_or("expected OpenCode provider/model")?;
    let origin = origin.trim_end_matches('/').to_owned();
    if !(origin.starts_with("http://") || origin.starts_with("https://")) {
        return Err("invalid OpenCode server URL".into());
    }
    let mut headers = reqwest::header::HeaderMap::new();
    let password = env_vars
        .iter()
        .find(|(k, _)| k == rpc::OPENCODE_PASSWORD_ENV || k == rpc::OPENCODE_SERVER_PASSWORD_ENV)
        .map(|(_, v)| v.as_str());
    if let Some(pw) = password.filter(|p| !p.is_empty())
        && let Ok(mut auth) = reqwest::header::HeaderValue::from_str(&rpc::basic_auth_header(pw))
    {
        auth.set_sensitive(true);
        headers.insert(reqwest::header::AUTHORIZATION, auth);
    }
    let http = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .default_headers(headers)
        .build()
        .map_err(|_| "OpenCode client unavailable")?;
    let server = Server { http, origin };
    match server.generation().await? {
        OpenCodeGeneration::V1 => v1(&server, interrupt, job, state, slug).await,
        OpenCodeGeneration::V2 => v2(&server, true, interrupt, job, state, slug).await,
    }
}

#[cfg(test)]
mod tests;
