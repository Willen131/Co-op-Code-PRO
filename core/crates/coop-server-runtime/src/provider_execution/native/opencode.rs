use super::*;
use coop_provider_rpc_http::{self as rpc, OpenCode2Route, OpenCodeGeneration, routes};
use reqwest::{Client, RequestBuilder, Response};
use std::collections::HashSet;

pub(super) fn launch() -> Result<rpc::OpenCodeV1LaunchSpec> {
    let password = rpc::generate_opencode2_password().map_err(|_| "OpenCode password generation failed")?;
    let mut base_env = std::collections::BTreeMap::new();
    if let Ok(cfg) = std::env::var(rpc::OPENCODE_CONFIG_CONTENT_ENV)
        && !cfg.trim().is_empty()
    {
        base_env.insert(rpc::OPENCODE_CONFIG_CONTENT_ENV.into(), cfg);
    }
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
    let resp = request
        .send()
        .await
        .map_err(|_| "OpenCode connection failed")?;
    if resp.status().is_success() {
        return Ok(resp);
    }
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    let snippet: String = body.chars().take(512).collect();
    tracing::warn!(%status, body = %snippet, "OpenCode HTTP request rejected");
    Err("OpenCode request rejected")
}

async fn read_json(request: RequestBuilder) -> Result<Value> {
    decode_json(send(request).await?).await
}

async fn current_message(request: RequestBuilder) -> Result<Option<Value>> {
    let response = request.send().await.map_err(|_| "OpenCode connection failed")?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !response.status().is_success() {
        return Err("OpenCode request rejected");
    }
    Ok(Some(session_data(decode_json(response).await?)))
}

async fn decode_json(mut response: Response) -> Result<Value> {
    let mut bytes = vec![];
    while let Some(chunk) = response.chunk().await.map_err(|_| "OpenCode read failed")? {
        if bytes.len() + chunk.len() > LIMIT {
            return Err("OpenCode response too large");
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| "invalid OpenCode response")
}

struct Server {
    http: Client,
    origin: String,
}
pub(super) struct Interrupt {
    request: RequestBuilder,
    events: Option<(Response, String)>,
}

pub(super) async fn cancel(interrupt: Interrupt) -> Result {
    let Some((mut stream, id)) = interrupt.events else {
        send(interrupt.request).await?;
        return Ok(());
    };
    // The HTTP acknowledgement can precede persistence of the interrupted message.
    if read_json(interrupt.request).await?["interrupted"] != true {
        return Ok(());
    }
    let mut decoder = rpc::SseDecoder::new();
    let mut pending = Vec::new();
    while let Ok(Some(chunk)) = stream.chunk().await {
        for bytes in chunk.split_inclusive(|b| *b == b'\n') {
            if pending.len() + bytes.len() > LIMIT {
                return Err("OpenCode event too large");
            }
            pending.extend_from_slice(bytes);
            if !pending.ends_with(b"\n") {
                continue;
            }
            for frame in decoder.push(std::str::from_utf8(&pending).map_err(|_| "invalid SSE text")?) {
                let event: Value = serde_json::from_str(&frame.data).map_err(|_| "invalid OpenCode event")?;
                if event["data"]["sessionID"] == id
                    && matches!(
                        event["type"].as_str(),
                        Some(
                            "session.execution.interrupted"
                                | "session.execution.failed"
                                | "session.execution.succeeded"
                        )
                    )
                {
                    return Ok(());
                }
            }
            pending.clear();
        }
    }
    Ok(())
}
impl Server {
    fn request(&self, route: OpenCode2Route) -> RequestBuilder {
        let url = route.url_for(&self.origin);
        self.http.request(route.method, url)
    }
    async fn generation(&self) -> Result<OpenCodeGeneration> {
        let mut info =
            read_json(self.request(routes::server_info()).timeout(rpc::OPENCODE_V2_INFO_TIMEOUT)).await;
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
            self.http.get(format!("{}/global/health", self.origin)).timeout(rpc::OPENCODE_V2_INFO_TIMEOUT),
        )
        .await?;
        if health["healthy"] == true
            && health["version"].as_str().is_some_and(|v| v.trim_start_matches('v').starts_with("1."))
        {
            return Ok(OpenCodeGeneration::V1);
        }
        Err("unknown OpenCode server version")
    }
}

fn session_id(session: &Value, job: &Job) -> Result<String> {
    let id = session["id"]
        .as_str()
        .filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')))
        .ok_or("invalid OpenCode session")?;
    if job.resume.as_deref().is_some_and(|previous| previous != id) {
        return Err("OpenCode session changed");
    }
    Ok(id.into())
}

mod v1;
use v1::v1;
#[cfg(test)]
use v1::{new_summaries, v1_message};

async fn v2(
    server: &Server,
    external: bool,
    interrupt: &mut Option<Interrupt>,
    job: &Job,
    state: &mut Turn<'_>,
    slug: rpc::ParsedOpenCodeModelSlug,
) -> Result {
    let mut model = json!({"providerID":slug.provider_id,"id":slug.model_id});
    if let Some(variant) = option(job) {
        model["variant"] = json!(variant);
    }
    let permissions = json!([{"action":"*","resource":"*","effect":if full(job){"allow"}else{"ask"}}]);
    let session = if let Some(id) = &job.resume {
        let existing = session_data(read_json(server.request(routes::session_get(id))).await?);
        session_id(&existing, job)?;
        if existing["location"]["directory"]
            .as_str()
            .is_some_and(|dir| std::path::Path::new(dir) != std::path::Path::new(&job.cwd))
        {
            return Err("OpenCode session belongs to a different workspace");
        }
        send(server.request(routes::session_update(id)).json(&json!({"permissions":permissions}))).await?;
        send(server.request(routes::session_switch_model(id)).json(&json!({"model":model}))).await?;
        existing
    } else {
        session_data(
            read_json(
                server
                    .request(routes::session_create())
                    .json(&json!({"location":{"directory":job.cwd},"model":model,"permissions":permissions})),
            )
            .await?,
        )
    };
    let id = session_id(&session, job)?;
    let tools = if !job.access.read_only {
        TurnTools::open(job).await?
    } else {
        None
    };
    let mcp_name = tools.as_ref().map(|_| rpc::session_mcp_server_name(&id));
    if let (Some(tools), Some(server_name)) = (&tools, &mcp_name) {
        let auth = format!("Bearer {}", tools.session.raw_token);
        let mcp_body = rpc::build_v2_mcp_put_body(&tools.session.endpoint, Some(&auth), Some(&job.cwd));
        let _ = send(
            server
                .request(rpc::extra_routes::mcp_put_for_directory(server_name, &job.cwd))
                .json(&mcp_body),
        )
        .await;
    }
    let stream = timeout(
        rpc::OPENCODE_V2_SUBSCRIPTION_TIMEOUT,
        send(server.request(routes::events()).header("accept", "text/event-stream")),
    )
    .await
    .map_err(|_| "OpenCode subscription timeout")??;
    running(job, state, id.clone()).await?;
    let message_id = format!("msg_coop_turn_{id}:{}", job.attempt["id"].as_str().ok_or("missing attempt")?);
    let (route, body) = if job.compact() {
        (routes::session_compact(&id), json!({"id":message_id}))
    } else {
        (
            routes::session_prompt(&id),
            rpc::build_v2_prompt_body(&message_id, &job.text, &job.resolved_attachments, external),
        )
    };
    *interrupt = Some(Interrupt {
        request: server.request(routes::session_interrupt(&id)).query(&[("resume", "false")]),
        events: Some((stream, id.clone())),
    });
    send(server.request(route).json(&body)).await?;
    let (stream, _) =
        interrupt.as_mut().and_then(|i| i.events.as_mut()).ok_or("OpenCode event subscription missing")?;
    let mut decoder = rpc::SseDecoder::new();
    let mut pending = Vec::new();
    let mut reply = Reply::default();
    let mut frame_bytes = 0;
    loop {
        let chunk = timeout(rpc::OPENCODE_V2_SILENT_STREAM_TIMEOUT, stream.chunk())
            .await
            .map_err(|_| "OpenCode stream timeout")?
            .map_err(|_| "OpenCode stream failed")?
            .ok_or("OpenCode stream closed")?;
        for bytes in chunk.split_inclusive(|b| *b == b'\n') {
            frame_bytes += bytes.len();
            if frame_bytes > LIMIT {
                return Err("OpenCode event too large");
            }
            pending.extend_from_slice(bytes);
            if !pending.ends_with(b"\n") {
                continue;
            }
            if pending == b"\n" || pending == b"\r\n" {
                frame_bytes = 0;
            }
            let frames = decoder.push(std::str::from_utf8(&pending).map_err(|_| "invalid SSE text")?);
            pending.clear();
            for frame in frames {
                let event = match rpc::decode_v2_sse_event(&frame.data) {
                    rpc::OpenCode2StreamEvent::Event(ev) => ev,
                    rpc::OpenCode2StreamEvent::UnreadableExecutionEnded { .. } => {
                        return Err("OpenCode execution stream became unreadable");
                    }
                    rpc::OpenCode2StreamEvent::UnreadableExecutionStarted { .. }
                    | rpc::OpenCode2StreamEvent::Skipped { .. } => continue,
                };
                let data = Value::Object(event.data);
                if data["sessionID"] != id {
                    continue;
                }
                if event.event_type == "session.compaction.failed"
                    && data["reason"] == "manual"
                    && data["inputID"].as_str().is_some_and(|v| v != message_id)
                {
                    continue;
                }
                if job.compact() {
                    if !matches!(
                        event.event_type.as_str(),
                        "session.compaction.failed"
                            | "session.compaction.ended"
                            | "session.execution.succeeded"
                            | "session.execution.failed"
                            | "session.execution.interrupted"
                    ) {
                        continue;
                    }
                    // Restarting a session may first emit the interrupted predecessor's terminal event.
                    let Some(message) = current_message(server.http.get(format!(
                        "{}/api/session/{id}/message/{}",
                        server.origin,
                        rpc::percent_encode_segment(&message_id)
                    )))
                    .await?
                    else {
                        continue;
                    };
                    if !confirmed_summary(&message, &message_id)? {
                        continue;
                    }
                    finish_compaction(state, &message).await?;
                    if let Ok(usage) = read_json(
                        server
                            .http
                            .get(format!("{}/api/experimental/session/{id}/context/usage", server.origin))
                            .timeout(Duration::from_secs(5)),
                    )
                    .await
                    {
                        let usage = session_data(usage);
                        if usage["sessionID"] == id && usage["compacted"] == true {
                            state.compaction.estimate = usage["estimatedTotal"].as_u64();
                            state.compaction.limit = usage["window"]["limit"].as_u64().filter(|n| *n > 0);
                        }
                    }
                    return Ok(());
                }
                match event.event_type.as_str() {
                    "session.compaction.started" => {
                        state.compact_update("opencode", &data, false).await?;
                    }
                    "session.compaction.failed" => {
                        state.compact_update("opencode", &data, false).await?;
                        return Err("OpenCode context compaction failed");
                    }
                    "session.compaction.ended" => {
                        finish_compaction(state, &data).await?;
                    }
                    "session.step.ended" | "session.step.failed" => {
                        if let Some(used) = step_tokens(&data["tokens"]) {
                            state.compaction.used = Some(used);
                        }
                    }
                    "permission.asked" => {
                        let req = data["id"].as_str().ok_or("missing permission id")?;
                        let allow = if full(job) {
                            true
                        } else if job.access.read_only {
                            false
                        } else {
                            let action = data["action"].as_str().ok_or("missing OpenCode action")?;
                            let resource = data["resources"]
                                .as_array()
                                .filter(|v| !v.is_empty())
                                .ok_or("missing OpenCode resources")?;
                            permission::ask(job, state, "opencode", &format!("{action} {}", json!(resource)))
                                .await?
                        };
                        send(
                            server
                                .request(rpc::extra_routes::permission_reply(&id, req))
                                .json(&json!({"decision":if allow{"once"}else{"reject"}})),
                        )
                        .await?;
                    }
                    "form.asked" => {
                        let req = data["id"].as_str().ok_or("missing form id")?;
                        let title = data["title"].as_str().unwrap_or("OpenCode form request");
                        let approved = if full(job) {
                            true
                        } else if job.access.read_only {
                            false
                        } else {
                            permission::ask(job, state, "opencode", title).await?
                        };
                        if approved {
                            let body = rpc::build_v2_form_reply_body(json!({}));
                            let _ = send(server.request(rpc::extra_routes::form_reply(&id, req)).json(&body)).await;
                        } else {
                            let body = rpc::build_v2_form_cancel_body(None);
                            let _ = send(server.request(rpc::extra_routes::form_cancel(&id, req)).json(&body)).await;
                        }
                    }
                    kind => {
                        let done=reply.observe(kind,&data)?;
                        if kind.starts_with("session.text.") || done {
                            reply.flush(state,done || kind=="session.text.ended").await?;
                        }
                        if kind.starts_with("session.tool.") || kind.starts_with("session.reasoning.") {
                            reply.activity(state,kind,&data).await?;
                        }
                        if done {return Ok(());}
                    }
                }
            }
        }
    }
}

async fn finish_compaction(state: &mut Turn<'_>, message: &Value) -> Result {
    let previous = state.compaction.completed.then_some(state.compaction.index);
    state.compact_update("opencode", message, true).await?;
    if !state.compaction.completed || previous == Some(state.compaction.index) {
        return Ok(());
    }
    let tokens = &message["tokens"];
    if let (Some(total), Some(output)) = (step_tokens(tokens), tokens["output"].as_u64()) {
        let output_total = output.saturating_add(tokens["reasoning"].as_u64().unwrap_or(0));
        state.compaction.add_usage(total - output_total, output_total);
    }
    Ok(())
}

fn confirmed_summary(message: &Value, id: &str) -> Result<bool> {
    if message["type"] != "compaction" || message["id"] != id {
        return Err("Unexpected OpenCode compaction message");
    }
    match message["status"].as_str() {
        Some("running" | "pending") => Ok(false),
        Some("completed") if message["summary"].as_str().is_some_and(|s| !s.trim().is_empty()) => Ok(true),
        _ => Err("OpenCode context compaction failed"),
    }
}

fn session_data(mut response: Value) -> Value {
    if response["data"].is_object() { response["data"].take() } else { response }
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
    let slug = rpc::parse_open_code_model_slug(model(job)?).ok_or("expected OpenCode provider/model")?;
    let url = rpc::wait_for_server_ready((&mut pipe.output).take(LIMIT as u64), spec.timeout, "opencode")
        .await
        .map_err(|_| "OpenCode startup failed")?;
    let origin = local_origin(&url)?;
    let mut auth = reqwest::header::HeaderValue::from_str(&rpc::basic_auth_header(
        spec.server_password.as_deref().ok_or("missing OpenCode password")?,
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
        _=tokio::io::copy(&mut pipe.output,&mut discard)=>Err("OpenCode server exited"),
    }
}

pub(super) async fn run_external(
    origin: &str,
    env_vars: &[(String, String)],
    interrupt: &mut Option<Interrupt>,
    job: &Job,
    state: &mut Turn<'_>,
) -> Result {
    let slug = rpc::parse_open_code_model_slug(model(job)?).ok_or("expected OpenCode provider/model")?;
    let origin = origin.trim_end_matches('/').to_owned();
    if !(origin.starts_with("http://") || origin.starts_with("https://")) {
        return Err("invalid OpenCode server URL");
    }
    let mut headers = reqwest::header::HeaderMap::new();
    let password = env_vars
        .iter()
        .find(|(k, _)| k == rpc::OPENCODE_PASSWORD_ENV || k == rpc::OPENCODE_SERVER_PASSWORD_ENV)
        .map(|(_, v)| v.clone())
        .or_else(|| std::env::var(rpc::OPENCODE_PASSWORD_ENV).ok())
        .or_else(|| std::env::var(rpc::OPENCODE_SERVER_PASSWORD_ENV).ok());
    if let Some(pw) = password.filter(|p| !p.is_empty())
        && let Ok(mut auth) = reqwest::header::HeaderValue::from_str(&rpc::basic_auth_header(&pw))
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
