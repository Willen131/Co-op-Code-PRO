//! Drive the Codex subprocess protocol with cancellation and bounded output.
use super::{EffectExecutionContext, Job, events::Turn, mcp_apps, tools::TurnTools};
#[path = "approval.rs"]
mod approval;
#[path = "codex_support.rs"]
mod support;
pub(super) use support::{environment, supported_options};
use support::{terminal_failure, turn_params};
use coop_process_guard::{GuardedChild, SpawnSpec};
use coop_provider_codex::{
    CODEX_CLIENT_INFO_NAME, CODEX_INITIALIZE_TIMEOUT, InboundFrame, InitializeGate, JsonRpcRouter,
    build_turn_interrupt_params, codex_app_server_args,
};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    time::timeout,
};

type Result<T> = std::result::Result<T, &'static str>;
const MAX_FRAME: usize = 8 * 1024 * 1024;
const MAX_OUTPUT: usize = 16 * 1024 * 1024;

pub(super) async fn execute(
    exe: &Path,
    job: &Job,
    ctx: &EffectExecutionContext,
    state: &mut Turn<'_>,
    home: Option<&Path>,
    variables:&[(String,String)],
) -> Result<()> {
    if ctx.is_cancelled() || *job.cancel.borrow() {
        return Err("interrupted");
    }
    let has_managed_auth = home.is_some_and(|h| h.join("auth.json").is_file());
    let envs = if has_managed_auth {
        environment(home)?
            .into_iter()
            .chain(variables.iter().map(|(k, v)| (k.into(), v.into())))
            .collect()
    } else {
        let mut extra = Vec::new();
        if let Some(h) = home {
            extra.push(("CODEX_HOME".into(), h.to_string_lossy().into_owned()));
        }
        super::native::sanitized_process_env(variables, &extra)
    };
    let mut child = GuardedChild::spawn(SpawnSpec {
        program: exe.to_owned(),
        args: codex_app_server_args(&[])
            .into_iter()
            .map(Into::into)
            .collect(),
        cwd: Some(job.cwd.clone().into()),
        env_clear: true,
        envs,
        kill_on_parent_death: true,
        hide_window: true,
        extra_pipes: 0,
    })
    .map_err(|_| "Codex guarded launch failed")?;
    let mut input = child.take_stdin().ok_or("missing Codex stdin")?;
    let output = child.take_stdout().ok_or("missing Codex stdout")?;
    let drain = super::native::spawn_stderr_tail(child.take_stderr().ok_or("missing Codex stderr")?);
    let rpc = JsonRpcRouter::new(MAX_FRAME);
    let mut user = job.cancel.subscribe();
    let mut worker = ctx.cancel_rx.clone();
    let result = tokio::select! {
        biased;
        _=user.wait_for(|v|*v)=>Err("interrupted"),
        _=worker.wait_for(|v|*v)=>Err("interrupted"),
        result=super::compaction::bounded(job,session(&rpc,job,state,&mut input,output))=>result,
    };
    if result.is_err()
        && let (Some(t), Some(id)) = (&state.thread_id, &state.turn_id)
    {
        let _ = timeout(
            Duration::from_secs(1),
            request(
                &rpc,
                &mut input,
                "turn/interrupt",
                build_turn_interrupt_params(t, id),
            ),
        )
        .await;
    }
    drop(input);
    let reaped =
        tokio::task::spawn_blocking(move || child.kill_tree_and_wait(Duration::from_secs(5))).await;
    let stderr_tail = timeout(Duration::from_millis(250), drain)
        .await
        .ok()
        .and_then(std::result::Result::ok)
        .unwrap_or_default();
    if let Err(err) = result
        && !stderr_tail.is_empty()
    {
        tracing::warn!(error = err, stderr = %stderr_tail, "Codex turn failed");
    }
    reaped
        .map_err(|_| "Codex guard join failed")?
        .map_err(|_| "Codex tree cleanup failed")?;
    result
}

pub(super) async fn send(w: &mut (impl AsyncWrite + Unpin), mut line: String) -> Result<()> {
    line.push('\n');
    w.write_all(line.as_bytes())
        .await
        .map_err(|_| "Codex write failed")
}
pub(super) async fn request(
    rpc: &JsonRpcRouter,
    w: &mut (impl AsyncWrite + Unpin),
    method: &str,
    params: Value,
) -> Result<()> {
    let (_, line) = rpc
        .encode_request(method, Some(params))
        .map_err(|_| "Codex request encoding failed")?;
    send(w, line).await
}

pub(super) async fn read(
    rpc: &JsonRpcRouter,
    r: &mut BufReader<impl AsyncRead + Unpin>,
) -> Result<InboundFrame> {
    let mut line = String::new();
    loop {
        line.clear();
        let n = (&mut *r)
            .take((MAX_FRAME + 1) as u64)
            .read_line(&mut line)
            .await
            .map_err(|_| "Codex read failed")?;
        if n == 0 {
            return Err("Codex exited without terminal confirmation");
        }
        if n > MAX_FRAME {
            return Err("Codex frame too large");
        }
        match rpc
            .ingest_line(&line)
            .map_err(|_| "invalid Codex protocol")?
        {
            Some(InboundFrame::Response {
                method,
                error: Some(_),
                ..
            }) if method.as_deref() != Some("turn/steer")
                && !method.as_deref().is_some_and(mcp_apps::handles) =>
            {
                return Err("Codex rejected request");
            }
            Some(frame) => return Ok(frame),
            None => continue,
        }
    }
}

async fn handshake(
    rpc: &JsonRpcRouter,
    job: &Job,
    sink: &super::EventSink,
    w: &mut (impl AsyncWrite + Unpin),
    r: &mut BufReader<impl AsyncRead + Unpin>,
    early: &mut Vec<(String, Value)>,
    tools: Option<&TurnTools>,
) -> Result<(String, String)> {
    let init = InitializeGate::build_initialize_params(
        CODEX_CLIENT_INFO_NAME,
        "Co-op Code",
        env!("CARGO_PKG_VERSION"),
    );
    request(rpc, w, "initialize", init).await?;
    let mut thread = String::new();
    let mut bytes = 0usize;
    let open = if job.resume.is_some() {
        "thread/resume"
    } else {
        "thread/start"
    };
    let start = if job.compact() {
        "thread/compact/start"
    } else {
        "turn/start"
    };
    let mut compact_turn = None;
    for stage in ["initialize", open, start] {
        let mut accepted = false;
        let response = loop {
            match read(rpc, r).await? {
                InboundFrame::Response {
                    method: Some(method),
                    result: Some(v),
                    ..
                } if method == stage => {
                    if stage != "thread/compact/start" || v["turn"]["id"].is_string() {
                        break v;
                    }
                    accepted = true;
                    if let Some(turn) = compact_turn.take() {
                        break turn;
                    }
                }
                InboundFrame::Notification {
                    method,
                    params: Some(v),
                    ..
                } if stage == "thread/compact/start"
                    && method == "turn/started"
                    && v["threadId"] == thread =>
                {
                    if accepted {
                        break v;
                    }
                    compact_turn = Some(v);
                }
                InboundFrame::Notification {
                    method,
                    params: Some(v),
                    ..
                } if stage == start
                    && v["threadId"] == thread
                    && matches!(
                        method.as_str(),
                        "item/agentMessage/delta"
                            | "item/started"
                            | "item/completed"
                            | "turn/completed"
                            | "thread/tokenUsage/updated"
                    ) =>
                {
                    // Correlate early notifications only after the turn/start reply.
                    bytes = bytes.saturating_add(v.to_string().len());
                    if bytes > MAX_OUTPUT || early.len() >= 1024 {
                        return Err("Codex early output limit exceeded");
                    }
                    early.push((method, v));
                }
                InboundFrame::Notification { .. } => {}
                _ => return Err("unexpected Codex response"),
            }
        };
        match stage {
            "initialize" => {
                let initialized = rpc
                    .encode_notification("initialized", None)
                    .map_err(|_| "Codex handshake failed")?;
                send(w, initialized).await?;
                let defaults = coop_provider_codex::codex_runtime_mode_defaults(
                    job.access.mode,
                    job.access.read_only,
                );
                let sandbox = match defaults.sandbox_policy["type"].as_str() {
                    Some("dangerFullAccess") => "danger-full-access",
                    Some("workspaceWrite") => "workspace-write",
                    _ => "read-only",
                };
                let mcp_servers = tools.map(|t| {
                    coop_provider_codex::build_codex_mcp_server_config(
                        &t.session.endpoint,
                        Some(&t.session.raw_token),
                        &[],
                    )
                });
                let mut extra = serde_json::Map::new();
                extra.insert("cwd".into(), json!(job.cwd));
                extra.insert("model".into(), job.effective_selection()["model"].clone());
                extra.insert("sandbox".into(), json!(sandbox));
                extra.insert("approvalPolicy".into(), json!(defaults.approval_policy));
                extra.insert("approvalsReviewer".into(), json!(defaults.approvals_reviewer));
                let params = if let Some(id) = &job.resume {
                    extra.insert("excludeTurns".into(), json!(true));
                    coop_provider_codex::build_thread_resume_params_with_mcp(
                        id,
                        mcp_servers.as_ref(),
                        &extra,
                    )
                } else {
                    if let Some(mcp) = mcp_servers {
                        extra.insert("config".into(), json!({"mcp_servers": mcp}));
                    }
                    if let Some(tools) = tools {
                        extra.insert("dynamicTools".into(), json!(tools.definitions()));
                    }
                    Value::Object(extra)
                };
                request(rpc, w, open, params).await?;
            }
            "thread/start" | "thread/resume" => {
                thread = response["thread"]["id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or("missing Codex thread id")?
                    .into();
                if job
                    .resume
                    .as_ref()
                    .is_some_and(|expected| expected != &thread)
                {
                    return Err("Codex resumed a different thread");
                }
                let body = if job.compact() {
                    json!({"threadId":thread})
                } else {
                    turn_params(job, thread.clone(), sink)
                };
                request(rpc, w, start, body).await?;
            }
            _ => {
                let id = response["turn"]["id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or("missing Codex turn id")?
                    .to_owned();
                return Ok((thread, id));
            }
        }
    }
    Err("incomplete Codex handshake")
}

pub(super) async fn session(
    rpc: &JsonRpcRouter,
    job: &Job,
    state: &mut Turn<'_>,
    w: &mut (impl AsyncWrite + Unpin),
    output: impl AsyncRead + Unpin,
) -> Result<()> {
    let mut r = BufReader::new(output);
    let mut early = Vec::new();
    let tools = TurnTools::open(job).await?;
    let (thread, id) = timeout(
        CODEX_INITIALIZE_TIMEOUT,
        handshake(rpc, job, state.sink, w, &mut r, &mut early, tools.as_ref()),
    )
    .await
    .map_err(|_| "Codex startup timed out")??;
    state.thread_id = Some(thread.clone());
    state.turn_id = Some(id.clone());
    let mut apps = mcp_apps::Pending::open(job, &thread)?;
    state
        .publish("running", None)
        .await
        .map_err(|_| "Codex start event commit failed")?;
    let mut pending = early.into_iter();
    let mut steering = None;
    let mut delta_bytes = 0usize;
    let mut finished = std::collections::HashSet::new();
    let mut bytes = 0usize;
    loop {
        let (method, v) = if let Some(pair) = pending.next() {
            pair
        } else {
            // A steer wake must not cancel a partially read JSON line.
            let frame = read(rpc, &mut r);
            tokio::pin!(frame);
            let frame = loop {
                tokio::select! {
                    biased;
                    _ = job.steering.notified(), if steering.is_none() => {
                        if let Some(claimed) = job.steering.claim()? {
                            let input: Vec<Value> = std::iter::once(
                                json!({"type":"text","text":claimed.prompt,"text_elements":[]}),
                            )
                            .chain(claimed.images.iter().map(|p| json!({"type":"localImage","path":p})))
                            .collect();
                            let params = coop_provider_codex::build_turn_steer_params(&thread, &id, input);
                            let (request_id, line) = rpc.encode_request("turn/steer", Some(params))
                                .map_err(|_| "Codex steer encoding failed")?;
                            send(w, line).await?;
                            steering = Some((request_id, claimed.effect_id));
                        }
                    }
                    incoming = &mut frame => break incoming?,
                    Some(request) = apps.next() => {
                        apps.forward(rpc, w, request).await?;
                    }
                }
            };
            match frame {
                InboundFrame::Response {
                    id,
                    method: Some(method),
                    error,
                    result,
                    ..
                } if mcp_apps::handles(&method) => {
                    apps.finish(id, if error.is_some() { None } else { result });
                    continue;
                }
                InboundFrame::Response {
                    id: reply_id,
                    method: Some(method),
                    error,
                    result,
                    ..
                } if method == "turn/steer" => {
                    let (expected, effect_id) =
                        steering.take().ok_or("unexpected Codex steer response")?;
                    if reply_id != expected {
                        return Err("Codex steer response mismatch");
                    }
                    job.steering.ack(
                        effect_id,
                        error.is_none() && result.is_some_and(|v| v["turnId"] == id),
                    )?;
                    continue;
                }
                InboundFrame::Request {
                    id: request_id,
                    method,
                    params: Some(params),
                    ..
                } => {
                    if params["threadId"] != thread || params["turnId"] != id {
                        return Err("Codex tool request does not belong to this turn");
                    }
                    if method != "item/tool/call" {
                        approval::respond(state.sink, job, rpc, w, &request_id, &method, &params)
                            .await?;
                        continue;
                    }
                    let tools = tools.as_ref().ok_or("Codex tools unavailable")?;
                    let reply = rpc
                        .encode_response(&request_id, tools.invoke(&params).await)
                        .map_err(|_| "Codex tool response encoding failed")?;
                    send(w, reply).await?;
                    continue;
                }
                InboundFrame::Notification {
                    method,
                    params: Some(v),
                    ..
                } => (method, v),
                _ => continue,
            }
        };
        if v["threadId"] != thread {
            continue;
        }
        match method.as_str() {
            "item/started" | "item/completed"
                if v["turnId"] == id && v["item"]["type"] == "contextCompaction" =>
            {
                state
                    .compact_update("codex", &v["item"], method == "item/completed")
                    .await?;
            }
            "thread/tokenUsage/updated" if v["turnId"] == id => {
                state.compaction.used = v["tokenUsage"]["last"]["totalTokens"].as_u64();
                state.compaction.limit = v["tokenUsage"]["modelContextWindow"].as_u64();
            }
            "item/agentMessage/delta" if v["turnId"] == id => {
                let key = v["itemId"].as_str().ok_or("missing Codex delta item")?;
                let delta = v["delta"].as_str().ok_or("missing Codex delta")?;
                if delta.is_empty() || finished.contains(key) {
                    continue;
                }
                delta_bytes = delta_bytes
                    .saturating_add(delta.len())
                    .saturating_add(key.len());
                if delta_bytes > MAX_OUTPUT {
                    return Err("Codex stream limit exceeded");
                }
                let index = if let Some(index) = state.messages.iter().position(|(k, _)| k == key) {
                    index
                } else {
                    if state.messages.len() >= 1024 {
                        return Err("too many Codex items");
                    }
                    state.messages.push((key.into(), String::new()));
                    state.messages.len() - 1
                };
                let text = &mut state.messages[index].1;
                let before = text.len();
                text.push_str(delta);
                // Bound repeated snapshot bytes even on a long, token-at-a-time response.
                if before == 0
                    || (before / 128).checked_ilog2() != (text.len() / 128).checked_ilog2()
                {
                    state
                        .partial(index)
                        .await
                        .map_err(|_| "cannot persist streaming message")?;
                }
            }
            "item/completed" if v["turnId"] == id && v["item"]["type"] == "agentMessage" => {
                let item = &v["item"];
                let native = item["id"].as_str().ok_or("missing Codex message id")?;
                let text = item["text"].as_str().ok_or("missing Codex message text")?;
                bytes = bytes
                    .saturating_add(text.len())
                    .saturating_add(native.len());
                if bytes > MAX_OUTPUT || state.messages.len() >= 1024 {
                    return Err("Codex output limit exceeded");
                }
                if !finished.insert(native.to_owned()) {
                    continue;
                }
                if let Some((_, current)) = state.messages.iter_mut().find(|(k, _)| k == native) {
                    *current = text.into();
                } else {
                    state.messages.push((native.into(), text.into()));
                }
            }
            "item/reasoning/textDelta"
            | "item/commandExecution/outputDelta"
            | "item/fileChange/outputDelta"
                if v["turnId"] == id =>
            {
                let is_reason = method == "item/reasoning/textDelta";
                let delta = v["delta"].as_str().unwrap_or_default();
                if !delta.is_empty() {
                    let act = if is_reason {
                        json!({"type":"reasoning","status":"running","streaming":true,"text":delta})
                    } else {
                        json!({"type":"dynamic_tool","status":"running","toolName":method.as_str(),"output":delta})
                    };
                    let _ = state.activity(if is_reason { 0 } else { 1 }, act).await;
                }
            }
            "turn/completed" if v["turn"]["id"] == id => {
                return match v["turn"]["status"].as_str() {
                    Some("completed") if v["turn"]["error"].is_null() => Ok(()),
                    Some("interrupted") => Err("interrupted"),
                    Some("failed") => {
                        if let Some(msg) = v["turn"]["error"]["message"].as_str() {
                            tracing::warn!(codex_error = %msg, "Codex turn failed");
                        }
                        state.failure_kind = terminal_failure(&v["turn"]["error"]["codexErrorInfo"]);
                        Err(match state.failure_kind {
                            Some(("usage_limit", _)) => "Codex usage limit reached",
                            Some(("transport_error", _)) => "Codex connection failed",
                            _ => "Codex turn failed",
                        })
                    }
                    _ => Err("Codex turn failed or returned an unknown terminal status"),
                };
            }
            _ => {}
        }
    }
}
