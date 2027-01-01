//! Drive the Codex subprocess protocol with cancellation and bounded output.
use super::{
    EffectExecutionContext, Job,
    events::Turn,
    exec_error::{ExecResult, ProviderExecError, wait_cancelled},
    mcp_apps,
    tools::TurnTools,
};
#[path = "approval.rs"]
mod approval;
mod items;
mod messages;
#[path = "codex_support.rs"]
mod support;
#[cfg(test)]
mod tests;
mod updates;
mod usage;
use super::compaction::TokenBreakdown;
use coop_process_guard::{GuardedChild, SpawnSpec};
use coop_provider_codex::{
    CODEX_CLIENT_INFO_NAME, CODEX_INITIALIZE_TIMEOUT, InboundFrame, InitializeGate, JsonRpcRouter,
    build_turn_interrupt_params, codex_app_server_args,
};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};
pub(super) use support::{environment, supported_options};
use support::{format_rpc_error, terminal_failure, turn_params};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    time::timeout,
};

type Result<T> = ExecResult<T>;
const MAX_FRAME: usize = 8 * 1024 * 1024;
const MAX_RETAINED_FRAME: usize = 64 * 1024;
const MAX_OUTPUT: usize = 16 * 1024 * 1024;
const FLUSH_INTERVAL: Duration = Duration::from_millis(80);

pub(super) async fn execute(
    exe: &Path,
    job: &Job,
    ctx: &EffectExecutionContext,
    state: &mut Turn<'_>,
    home: Option<&Path>,
    variables: &[(String, String)],
) -> Result<()> {
    if ctx.is_cancelled() || *job.cancel.borrow() {
        return Err(ProviderExecError::Interrupted);
    }
    let envs = environment(home, variables, false)?;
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
    .map_err(|err| ProviderExecError::failed(format!("Codex guarded launch failed: {err}")))?;
    let mut input = child.take_stdin().ok_or("missing Codex stdin")?;
    let mut output = BufReader::new(child.take_stdout().ok_or("missing Codex stdout")?);
    let mut partial = Vec::new();
    let mut updates = updates::Updates::default();
    let mut drain =
        super::native::spawn_stderr_tail(child.take_stderr().ok_or("missing Codex stderr")?);
    let rpc = JsonRpcRouter::new(MAX_FRAME);
    let mut user = job.cancel.subscribe();
    let mut worker = ctx.cancel_rx.clone();
    let result = tokio::select! {
        biased;
        _=wait_cancelled(&mut user)=>Err(ProviderExecError::Interrupted),
        _=wait_cancelled(&mut worker)=>Err(ProviderExecError::Interrupted),
        result=super::compaction::bounded(job,drive(&rpc,job,state,&mut input,&mut output,&mut partial,&mut updates))=>result,
    };
    state.end_output();
    let interrupted = result
        .as_ref()
        .is_err_and(ProviderExecError::is_interrupted);
    let timed_out = result.as_ref().is_err_and(ProviderExecError::is_timeout);
    if result.is_err()
        && let (Some(t), Some(id)) = (&state.thread_id, &state.turn_id)
    {
        if interrupted || timed_out {
            let grace = state.cancel_grace();
            let deadline = tokio::time::Instant::now() + grace;
            if interrupt(&rpc, &mut input, t, id, grace).await {
                let drain_usage = updates::drain_usage(
                    &rpc,
                    &mut output,
                    &mut partial,
                    t,
                    id,
                    &mut state.compaction,
                    &mut updates.meter,
                );
                if tokio::time::timeout_at(deadline, drain_usage)
                    .await
                    .is_err()
                {
                    tracing::debug!("Codex interrupt grace elapsed");
                }
            }
        } else {
            interrupt(&rpc, &mut input, t, id, Duration::from_secs(1)).await;
        }
    }
    drop(input);
    drop(output);
    let reaped =
        tokio::task::spawn_blocking(move || child.kill_tree_and_wait(Duration::from_secs(5))).await;
    let stderr_tail =
        if !interrupted && let Ok(tail) = timeout(Duration::from_millis(250), &mut drain).await {
            tail.unwrap_or_default()
        } else {
            drain.abort();
            let _ = drain.await;
            String::new()
        };
    reaped
        .map_err(|_| "Codex guard join failed")?
        .map_err(|_| "Codex tree cleanup failed")?;
    result.map_err(|err| {
        if timed_out {
            tracing::warn!(reason = %err, stderr_bytes = stderr_tail.len(), "Codex watchdog expired");
            return err;
        }
        if !stderr_tail.is_empty() {
            tracing::warn!(stderr_bytes = stderr_tail.len(), "Codex turn failed");
        }
        err.with_stderr(&stderr_tail)
    })
}

async fn interrupt(
    rpc: &JsonRpcRouter,
    input: &mut (impl AsyncWrite + Unpin),
    thread: &str,
    turn: &str,
    wait: Duration,
) -> bool {
    let params = build_turn_interrupt_params(thread, turn);
    match timeout(wait, request(rpc, input, "turn/interrupt", params)).await {
        Ok(Ok(())) => return true,
        Ok(Err(_)) => tracing::debug!("Codex interrupt write failed before cleanup"),
        Err(_) => tracing::debug!("Codex interrupt write timed out before cleanup"),
    }
    false
}

pub(super) async fn send(w: &mut (impl AsyncWrite + Unpin), mut line: String) -> Result<()> {
    line.push('\n');
    w.write_all(line.as_bytes())
        .await
        .map_err(|_| ProviderExecError::from("Codex write failed"))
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
    read_pending(rpc, r, &mut Vec::new()).await
}

// An interrupt may arrive midway through a JSON line, including a UTF-8 scalar.
async fn read_pending(
    rpc: &JsonRpcRouter,
    r: &mut BufReader<impl AsyncRead + Unpin>,
    partial: &mut Vec<u8>,
) -> Result<InboundFrame> {
    read_frame(rpc, r, partial, None).await
}

async fn read_frame(
    rpc: &JsonRpcRouter,
    r: &mut BufReader<impl AsyncRead + Unpin>,
    partial: &mut Vec<u8>,
    state: Option<&mut Turn<'_>>,
) -> Result<InboundFrame> {
    loop {
        let n = (&mut *r)
            .take((MAX_FRAME + 1).saturating_sub(partial.len()) as u64)
            .read_until(b'\n', partial)
            .await
            .map_err(|_| "Codex read failed")?;
        if n == 0 && partial.is_empty() {
            return Err("Codex exited without terminal confirmation".into());
        }
        if partial.len() > MAX_FRAME {
            return Err("Codex frame too large".into());
        }
        let line = std::str::from_utf8(partial).map_err(|_| "Codex read failed")?;
        let frame = rpc
            .ingest_line(line)
            .map_err(|err| ProviderExecError::failed(format!("invalid Codex protocol: {err}")))?;
        if partial.capacity() > MAX_RETAINED_FRAME {
            *partial = Vec::new();
        } else {
            partial.clear();
        }
        match frame {
            Some(InboundFrame::Response {
                method,
                error: Some(err),
                ..
            }) if method.as_deref() != Some("turn/steer")
                && !method.as_deref().is_some_and(mcp_apps::handles) =>
            {
                let reason = ProviderExecError::failed(format_rpc_error(method.as_deref(), &err));
                if let Some(state) = state {
                    state.record_failure(&json!(err), reason.as_reason().unwrap_or_default());
                }
                return Err(reason);
            }
            Some(frame) => return Ok(frame),
            None => continue,
        }
    }
}

async fn handshake(
    rpc: &JsonRpcRouter,
    job: &Job,
    state: &mut Turn<'_>,
    w: &mut (impl AsyncWrite + Unpin),
    r: &mut BufReader<impl AsyncRead + Unpin>,
    early: &mut Vec<(String, Value)>,
    tools: Option<&TurnTools>,
) -> Result<(String, String, Vec<String>, TokenBreakdown)> {
    let version = env!("CARGO_PKG_VERSION");
    let init =
        InitializeGate::build_initialize_params(CODEX_CLIENT_INFO_NAME, "Co-op Code", version);
    request(rpc, w, "initialize", init).await?;
    let mut thread = String::new();
    let mut trusted_mcp_servers = Vec::new();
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
    let mut baseline = TokenBreakdown::default();
    for stage in ["initialize", open, start] {
        let mut accepted = false;
        let response = loop {
            match read_frame(rpc, r, &mut Vec::new(), Some(state)).await? {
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
                    params: Some(v), ..
                } if v["isReplay"] == true => continue,
                InboundFrame::Notification {
                    method,
                    params: Some(v),
                    ..
                } if (stage == "thread/resume"
                    || (stage == start && job.resume.is_some() && v["turnId"].is_null()))
                    && method == "thread/tokenUsage/updated"
                    && v["threadId"].as_str() == job.resume.as_deref() =>
                {
                    baseline.merge(TokenBreakdown::parse(&v["tokenUsage"]["total"]));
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
                    && updates::buffer_early(&method) =>
                {
                    // Correlate early notifications only after the turn/start reply.
                    bytes = bytes.saturating_add(v.to_string().len());
                    if bytes > MAX_OUTPUT || early.len() >= 1024 {
                        return Err("Codex early output limit exceeded".into());
                    }
                    early.push((method, v));
                }
                InboundFrame::Request {
                    id, method, params, ..
                } => {
                    // The handshake has no active turn to authorize a reverse request.
                    let reply = support::reject_unmatched_request(
                        rpc,
                        &id,
                        &method,
                        params.as_ref().unwrap_or(&Value::Null),
                    )?;
                    send(w, reply).await?;
                }
                InboundFrame::Notification { .. } => {}
                _ => return Err("unexpected Codex response".into()),
            }
        };
        match stage {
            "initialize" => {
                let initialized = rpc
                    .encode_notification("initialized", None)
                    .map_err(|_| "Codex handshake failed")?;
                send(w, initialized).await?;
                let (params, trusted) = support::thread_params(job, tools);
                trusted_mcp_servers = trusted;
                request(rpc, w, open, params).await?;
            }
            "thread/start" | "thread/resume" => {
                baseline.merge(TokenBreakdown::parse(
                    &response["thread"]["tokenUsage"]["total"],
                ));
                baseline.merge(TokenBreakdown::parse(&response["tokenUsage"]["total"]));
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
                    return Err("Codex resumed a different thread".into());
                }
                let body = if job.compact() {
                    json!({"threadId":thread})
                } else {
                    turn_params(job, thread.clone(), state.sink)
                };
                request(rpc, w, start, body).await?;
                state.mark_prompt_dispatched();
            }
            _ => {
                let id = response["turn"]["id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or("missing Codex turn id")?
                    .to_owned();
                return Ok((thread, id, trusted_mcp_servers, baseline));
            }
        }
    }
    Err("incomplete Codex handshake".into())
}

#[cfg(test)]
pub(super) async fn session(
    rpc: &JsonRpcRouter,
    job: &Job,
    state: &mut Turn<'_>,
    w: &mut (impl AsyncWrite + Unpin),
    output: impl AsyncRead + Unpin,
) -> Result<()> {
    drive(
        rpc,
        job,
        state,
        w,
        &mut BufReader::new(output),
        &mut Vec::new(),
        &mut updates::Updates::default(),
    )
    .await
}

async fn drive(
    rpc: &JsonRpcRouter,
    job: &Job,
    state: &mut Turn<'_>,
    w: &mut (impl AsyncWrite + Unpin),
    r: &mut BufReader<impl AsyncRead + Unpin>,
    partial: &mut Vec<u8>,
    updates: &mut updates::Updates,
) -> Result<()> {
    let mut early = Vec::new();
    let tools = TurnTools::open(job).await?;
    let (thread, id, trusted, baseline) = timeout(
        CODEX_INITIALIZE_TIMEOUT,
        handshake(rpc, job, state, w, r, &mut early, tools.as_ref()),
    )
    .await
    .map_err(|_| "Codex startup timed out")??;
    let policy = approval::policy(job, trusted);
    updates
        .meter
        .open(job.resume.is_some(), job.requested_compaction(), baseline);
    state.thread_id = Some(thread.clone());
    state.turn_id = Some(id.clone());
    let mut apps = mcp_apps::Pending::open(job, &thread)?;
    state
        .publish("running", None)
        .await
        .map_err(|_| "Codex start event commit failed")?;
    let mut pending = early.into_iter();
    let mut steering = None;
    loop {
        let (method, v) = if let Some(pair) = pending.next() {
            pair
        } else {
            // A steer wake must not cancel a partially read JSON line.
            let frame = {
                let mut frame = std::pin::pin!(read_frame(rpc, r, partial, Some(state)));
                loop {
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
                        return Err("Codex steer response mismatch".into());
                    }
                    job.steering.ack(
                        effect_id,
                        error.is_none() && result.is_some_and(|v| v["turnId"] == id),
                    )?;
                    state.evaluate_budget(None)?;
                    continue;
                }
                InboundFrame::Request {
                    id: request_id,
                    method,
                    params,
                    ..
                } => {
                    let mut params = params.unwrap_or(Value::Null);
                    if params["isReplay"] == true
                        || !support::belongs_to_turn(&method, &params, &thread, &id)
                    {
                        let reply =
                            support::reject_unmatched_request(rpc, &request_id, &method, &params)?;
                        send(w, reply).await?;
                        continue;
                    }
                    state.mark_meaningful_progress();
                    state.retry_finished();
                    if method != "item/tool/call" {
                        if params["turn"]["id"] == id {
                            params["turnId"] = json!(id);
                        }
                        let key = format!("codex:{}", request_id.key());
                        state.approval_started(&key);
                        let response = approval::respond(
                            state,
                            job,
                            rpc,
                            w,
                            &policy,
                            &request_id,
                            (&method, &params),
                        )
                        .await;
                        state.approval_finished(&key);
                        response?;
                        continue;
                    }
                    let tools = tools.as_ref().ok_or("Codex tools unavailable")?;
                    let key = params["callId"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map_or_else(|| format!("request:{}", request_id.key()), str::to_owned);
                    state
                        .upsert_tool_item(&key, items::callback(&params, None))
                        .await?;
                    let result = tools.invoke(&params).await;
                    let completed = items::callback(&params, Some(&result));
                    let reply = rpc
                        .encode_response(&request_id, result)
                        .map_err(|_| "Codex tool response encoding failed")?;
                    send(w, reply).await?;
                    // A later dynamicToolCall completion shares this key and is idempotent.
                    state.upsert_tool_item(&key, completed).await?;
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
        if v["threadId"] != thread || v["isReplay"] == true {
            continue;
        }
        match method.as_str() {
            "turn/completed" if v["turn"]["id"] == id => {
                state.end_output();
                state
                    .compaction
                    .record_cost(None, v["turn"]["durationMs"].as_u64());
                if v["turn"]["tokenUsage"].is_object() {
                    updates
                        .meter
                        .record(&mut state.compaction, &v["turn"]["tokenUsage"]);
                }
                updates.flush(state).await?;
                return match v["turn"]["status"].as_str() {
                    Some("completed") if v["turn"]["error"].is_null() => Ok(()),
                    Some("interrupted") => Err(ProviderExecError::Interrupted),
                    Some("failed") => {
                        let failure = terminal_failure(&v["turn"]["error"]);
                        let err = ProviderExecError::failed(&failure.message);
                        state.failure = Some(failure);
                        Err(err)
                    }
                    _ => Err("Codex turn failed or returned an unknown terminal status".into()),
                };
            }
            _ if v["turnId"] == id => updates.apply(job, state, &method, &v).await?,
            _ => {}
        }
    }
}
