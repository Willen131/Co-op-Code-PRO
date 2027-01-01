//! Native line protocols share a bounded, guarded child and a turn-scoped MCP grant.
use super::{
    EffectExecutionContext, Job,
    events::Turn,
    exec_error::{
        AUTH_REQUIRED, ExecResult, ProviderExecError, cancellable, extract_json_error,
        wait_cancelled,
    },
    programs::Program,
    tools::TurnTools,
};
use coop_primitives::RuntimeMode;
use coop_process_guard::{GuardedChild, SpawnSpec};
use coop_provider_acp as acp;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout},
    time::timeout,
};

mod cursor;
pub(crate) mod elicitation;
mod env;
mod opencode;
pub(crate) mod permission;
mod pi;
pub(crate) mod questions;
#[path = "native/acp/requests.rs"]
mod requests;
#[path = "native/acp/snapshot.rs"]
mod snapshot;
#[path = "native/acp/stream.rs"]
mod stream;
#[path = "native/acp/usage.rs"]
mod usage;
pub(super) use env::supports_options;
use env::{arguments, full, model, option_by_id, option_pairs};
pub(crate) use env::{sanitized_process_env, spawn_stderr_tail};
use snapshot::ConfigUpdates;

type Result<T = ()> = ExecResult<T>;
use coop_provider_core::frames::{Frames, MAX_FRAME as LIMIT};

struct Pipe {
    partial_frame: Frames,
    opening_usage: usage::Opening,
    stream: stream::Stream,
    cancel_session: Option<String>,
    prompt_sent: bool,
    compact_session: Option<(String, bool)>,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}
async fn write_frame(input: &mut ChildStdin, value: Value) -> Result {
    let mut data = value.to_string();
    if data.len() > LIMIT {
        return Err("provider input too large".into());
    }
    data.push('\n');
    input
        .write_all(data.as_bytes())
        .await
        .map_err(|_| ProviderExecError::from("provider pipe closed"))
}

impl Pipe {
    async fn send(&mut self, value: Value) -> Result {
        write_frame(&mut self.input, value).await
    }
    async fn next(&mut self) -> Result<Value> {
        required_frame(&mut self.output, &mut self.partial_frame)
            .await
            .map(|(frame, _)| frame)
    }
}
async fn required_frame(
    output: &mut BufReader<ChildStdout>,
    frames: &mut Frames,
) -> Result<(Value, usize)> {
    read_frame(output, frames)
        .await?
        .ok_or_else(|| "invalid or truncated provider frame".into())
}

async fn read_frame(
    output: &mut (impl tokio::io::AsyncBufRead + Unpin),
    frames: &mut Frames,
) -> Result<Option<(Value, usize)>> {
    loop {
        let buf = output
            .fill_buf()
            .await
            .map_err(|_| "provider read failed")?;
        let (used, frame) = frames.feed(buf)?;
        output.consume(used);
        if frame.is_some() || used == 0 {
            return Ok(frame);
        }
    }
}
struct Prompt<'a, 'b> {
    job: &'a Job,
    state: &'a mut Turn<'b>,
    driver: &'static str,
    generation: acp::AcpProtocolGeneration,
    prompt_steer: bool,
}
fn advertised_compact(params: &Value) -> Option<(String, bool)> {
    let update = &params["update"];
    if update["sessionUpdate"] != "available_commands_update" {
        return None;
    }
    let commands = update["availableCommands"].as_array()?;
    if commands.is_empty() {
        return None;
    }
    Some((
        params["sessionId"].as_str()?.to_owned(),
        commands.iter().any(|cmd| cmd["name"] == "compact"),
    ))
}
impl Pipe {
    async fn require_compact(&mut self, session: &str, state: &mut Turn<'_>) -> Result {
        timeout(Duration::from_secs(3), async {
            loop {
                if let Some((id, supported)) = &self.compact_session
                    && id == session
                {
                    return if *supported {
                        Ok(())
                    } else {
                        Err("ACP session did not advertise /compact".into())
                    };
                }
                let (frame, _) = required_frame(&mut self.output, &mut self.partial_frame).await?;
                if !frame["id"].is_null() {
                    return Err("Unexpected ACP request during command discovery".into());
                }
                if let Some(update) = usage::own_update(&frame, session) {
                    if update["sessionUpdate"] == "usage_update" {
                        usage::update_opening(state, update).await?;
                    } else if let Some(commands) = advertised_compact(&frame["params"]) {
                        self.compact_session = Some(commands);
                    }
                }
            }
        })
        .await
        .map_err(|_| "ACP command discovery timed out")?
    }
    async fn call(
        &mut self,
        id: u32,
        request: (&str, Value),
        prompt: Option<Prompt<'_, '_>>,
    ) -> Result<Value> {
        self.call_with_updates(id, request, prompt, &mut ConfigUpdates::default())
            .await
    }
    async fn call_with_updates(
        &mut self,
        id: u32,
        request: (&str, Value),
        mut prompt: Option<Prompt<'_, '_>>,
        config_updates: &mut ConfigUpdates,
    ) -> Result<Value> {
        let session = request.1["sessionId"].as_str().map(str::to_owned);
        self.send(json!({"jsonrpc":"2.0","id":id,"method":request.0,"params":request.1}))
            .await?;
        if let Some(ctx) = prompt.as_mut() {
            self.prompt_sent = true;
            ctx.state.mark_prompt_dispatched();
        }
        let mut seen_requests = std::collections::HashSet::new();
        let mut steer_id: u32 = 100;
        let mut pending_steer: Option<(u32, String)> = None;
        loop {
            let can_live_steer = prompt
                .as_ref()
                .is_some_and(|ctx| ctx.prompt_steer || matches!(ctx.driver, "grok" | "kiro"))
                && pending_steer.is_none();
            let (mut frame, bytes) = if let Some(ctx) = prompt.as_ref()
                && can_live_steer
            {
                let next_f = required_frame(&mut self.output, &mut self.partial_frame);
                tokio::pin!(next_f);
                loop {
                    tokio::select! {
                        biased;
                        _ = ctx.job.steering.notified(), if pending_steer.is_none() => {
                            if let Some(claimed) = ctx.job.steering.claim()?
                                && let Some(sid) = ctx.state.thread_id.as_deref()
                            {
                                let req = if ctx.prompt_steer {
                                    Ok(acp::build_session_prompt_request(sid,
                                        vec![json!({"type":"text","text":claimed.prompt})],None))
                                } else if ctx.driver == "grok" {
                                    let imgs = acp::build_acp_image_blocks(&claimed.resolved_attachments).unwrap_or_default();
                                    Ok(acp::build_xai_interject_request(sid, &claimed.prompt, &imgs))
                                } else {
                                    acp::build_kiro_steer_request(sid, &claimed.prompt, !claimed.images.is_empty())
                                        .map_err(|_| "Kiro steer unsupported")
                                };
                                match req {
                                    Ok((m, params)) => {
                                        steer_id = steer_id.saturating_add(1);
                                        write_frame(&mut self.input, json!({"jsonrpc":"2.0","id":steer_id,"method":m,"params":params})).await?;
                                        pending_steer = Some((steer_id, claimed.effect_id));
                                    }
                                    Err(_) => {
                                        let _ = ctx.job.steering.ack(claimed.effect_id, false);
                                    }
                                }
                            }
                        }
                        res = &mut next_f => break res?,
                    }
                }
            } else {
                required_frame(&mut self.output, &mut self.partial_frame).await?
            };
            if let Some((expected_id, _)) = &pending_steer
                && frame["id"] == *expected_id
                && frame["method"].is_null()
            {
                if let Some((_, effect_id)) = pending_steer.take()
                    && let Some(ctx) = prompt.as_ref()
                {
                    let _ = ctx.job.steering.ack(effect_id, frame["error"].is_null());
                }
                continue;
            }
            let p = &frame["params"];
            if let Some(method) = frame["method"].as_str() {
                if !frame["id"].is_null() {
                    let reply =
                        requests::respond(prompt.as_mut(), &mut seen_requests, method, &frame)
                            .await?;
                    let sent = self.send(reply).await;
                    if let Some(ctx) = prompt.as_ref() {
                        ctx.state.check_policy_denials()?;
                    }
                    sent?;
                } else if !acp::is_root_frame(&frame)
                    || (prompt.is_some() && stream::is_replay(&frame))
                {
                    continue;
                } else if method == "_session/retrying"
                    && let Some(ctx) = prompt.as_mut()
                {
                    self.stream.retrying(ctx, &frame);
                } else if method == "session/update"
                    && prompt.is_none()
                    && p["update"]["sessionUpdate"] == "usage_update"
                    && let Some(sid) = p["sessionId"].as_str()
                    && (session.as_deref() == Some(sid) || request.0 == acp::methods::SESSION_NEW)
                {
                    self.opening_usage.push(sid, &p["update"], bytes)?;
                } else if method == "session/update"
                    && prompt.is_none()
                    && p["update"]["sessionUpdate"] == "config_option_update"
                    && let Some(sid) = p["sessionId"].as_str()
                    && session.as_deref().is_none_or(|expected| expected == sid)
                {
                    let session_id = sid.to_owned();
                    let options = frame
                        .pointer_mut("/params/update/configOptions")
                        .map(Value::take)
                        .unwrap_or_default();
                    config_updates.push(session_id, options, bytes)?;
                } else if method == "session/update"
                    && p["update"]["sessionUpdate"] == "available_commands_update"
                    && session
                        .as_deref()
                        .is_none_or(|expected| p["sessionId"] == expected)
                {
                    self.compact_session = advertised_compact(p);
                } else if method == "session/update"
                    && let Some(ctx) = prompt.as_mut()
                    && let Some(sid) = ctx.state.thread_id.as_deref()
                    && p["sessionId"] == sid
                {
                    let u = &p["update"];
                    self.stream.handle(ctx, u).await?;
                    if ctx.generation == acp::AcpProtocolGeneration::V2
                        && u["sessionUpdate"] == "state_update"
                        && u["state"] == "idle"
                    {
                        return self
                            .finish_idle(ctx, id, frame["params"]["update"].take())
                            .await;
                    }
                }
            } else if frame["id"] == id {
                config_updates.error_code = frame["error"]["code"].as_i64();
                if !frame["error"].is_null() {
                    if let Some(ctx) = prompt.as_mut() {
                        acp_session::failure(ctx.state, &frame["error"], "ACP request rejected");
                    } else {
                        self.opening_usage.rejection = Some(frame["error"].clone());
                    }
                }
                if frame["error"]["code"] == -32000 {
                    let detail = extract_json_error(&frame["error"]).unwrap_or_default();
                    let lower = detail.to_ascii_lowercase();
                    if lower.is_empty()
                        || lower.contains("auth")
                        || lower.contains("login")
                        || lower.contains("sign in")
                        || lower.contains("credential")
                        || lower.contains("unauthorized")
                        || lower.contains("unauthenticated")
                    {
                        return Err(ProviderExecError::failed(if detail.is_empty() {
                            AUTH_REQUIRED.to_owned()
                        } else {
                            format!("{AUTH_REQUIRED}: {detail}")
                        }));
                    }
                    return Err(ProviderExecError::failed(format!(
                        "ACP request rejected: {detail}"
                    )));
                }
                if !frame["error"].is_null() {
                    let detail = extract_json_error(&frame["error"]).unwrap_or_default();
                    let msg = if detail.is_empty() {
                        "ACP request rejected. Check login, model and CLI version.".to_owned()
                    } else {
                        format!("ACP request rejected: {detail}")
                    };
                    return Err(ProviderExecError::failed(msg));
                }
                let result = frame.get_mut("result").ok_or("missing ACP result")?.take();
                if let Some(ctx) = prompt.as_mut()
                    && self.stream.record_reply(&mut ctx.state.compaction, &result)
                {
                    usage::publish(ctx.state).await?;
                }
                if prompt.is_none()
                    || result["stopReason"].is_string()
                    || !result["error"].is_null()
                {
                    return std::mem::take(config_updates).finish_call(
                        result,
                        session.as_deref(),
                        &request,
                    );
                }
                if prompt
                    .as_ref()
                    .is_some_and(|p| p.generation == acp::AcpProtocolGeneration::V1)
                {
                    return Err("missing ACP completion reason".into());
                }
            }
        }
    }
}
fn append(text: &mut String, part: &str) -> Result {
    if text.len().saturating_add(part.len()) > LIMIT {
        return Err("provider output too large".into());
    }
    text.push_str(part);
    Ok(())
}

async fn running(job: &Job, state: &mut Turn<'_>, id: String) -> Result {
    state.thread_id = Some(id);
    state.turn_id = job.attempt["id"].as_str().map(str::to_owned);
    state
        .publish("running", None)
        .await
        .map_err(|_| ProviderExecError::from("cannot commit provider session"))
}
#[path = "native/acp.rs"]
mod acp_session;
#[path = "native/muse.rs"]
mod muse_session;

pub(super) async fn execute(
    program: &Program,
    meta: Option<&super::programs::ProgramMeta>,
    job: &Job,
    ctx: &EffectExecutionContext,
    state: &mut Turn<'_>,
) -> Result {
    if *job.cancel.borrow() || ctx.is_cancelled() {
        return Err(ProviderExecError::Interrupted);
    }
    if program.driver == "opencode"
        && let Some(external_url) = meta.and_then(|m| m.server_url.as_deref())
    {
        let mut user = job.cancel.subscribe();
        let mut worker = ctx.cancel_rx.clone();
        let mut interrupt = None;
        let outcome = tokio::select! {
            biased;
            _ = wait_cancelled(&mut user) => Err(ProviderExecError::Interrupted),
            _ = wait_cancelled(&mut worker) => Err(ProviderExecError::Interrupted),
            res = super::compaction::bounded(
                job,
                opencode::run_external(external_url, &program.environment, &mut interrupt, job, state),
            ) => res,
        };
        if outcome.is_err()
            && let Some(req) = interrupt
            && timeout(state.cancel_grace(), opencode::cancel(req, state))
                .await
                .is_err()
        {
            tracing::warn!("external OpenCode cancellation grace elapsed");
        }
        return outcome;
    }
    let pi_tools = if program.driver == "pi" && !job.access.read_only {
        cancellable(job, ctx, TurnTools::open(job)).await?
    } else {
        None
    };
    let server = (program.driver == "opencode")
        .then(opencode::launch)
        .transpose()?;
    let args = match &server {
        Some(spec) => spec.args.clone(),
        None => arguments(program, job)?,
    };
    let mut extra_env: Vec<(String, String)> = server
        .iter()
        .flat_map(|spec| spec.env.iter().map(|(k, v)| (k.clone(), v.clone())))
        .collect();
    if program.driver == "pi" {
        extra_env.extend(pi::mcp_env(pi_tools.as_ref(), job));
    }
    if program.driver == "muse" {
        extra_env.push(("MUSE_NO_AUTO_UPDATE".into(), "1".into()));
    }
    let mut child = GuardedChild::spawn(SpawnSpec {
        program: program.path.clone(),
        args: args.into_iter().map(Into::into).collect(),
        cwd: Some(job.cwd.clone().into()),
        env_clear: true,
        envs: sanitized_process_env(&program.environment, &extra_env),
        kill_on_parent_death: true,
        hide_window: true,
        extra_pipes: 0,
    })
    .map_err(|err| ProviderExecError::failed(format!("{} launch failed: {err}", program.driver)))?;
    let mut pipe = Pipe {
        compact_session: None,
        partial_frame: Frames::default(),
        opening_usage: usage::Opening::default(),
        stream: stream::Stream::default(),
        cancel_session: None,
        prompt_sent: false,
        input: child.take_stdin().ok_or("missing provider stdin")?,
        output: BufReader::new(child.take_stdout().ok_or("missing provider stdout")?),
    };
    let mut drain = spawn_stderr_tail(child.take_stderr().ok_or("missing provider stderr")?);
    let mut interrupt = None;
    let mut outcome = if program.driver == "muse" {
        muse_session::execute(&mut pipe, job, ctx, state).await
    } else if program.driver == "pi" {
        let mut meter = pi::Meter::default();
        let session = pi::run(&mut pipe, job, state, &mut meter);
        let result = cancellable(job, ctx, super::compaction::bounded(job, session)).await;
        if result
            .as_ref()
            .is_err_and(|e| e.is_interrupted() || e.is_timeout())
        {
            pi::cancel(&mut pipe, state, &mut meter).await;
        }
        result
    } else if matches!(program.driver, "cursor" | "opencode") {
        let session = async {
            match program.driver {
                "cursor" => cursor::run(pipe, job, state).await,
                "opencode" => {
                    opencode::run(
                        pipe,
                        server.as_ref().ok_or("missing OpenCode launch")?,
                        &mut interrupt,
                        job,
                        state,
                    )
                    .await
                }
                _ => Err("unsupported line protocol".into()),
            }
        };
        cancellable(job, ctx, super::compaction::bounded(job, session)).await
    } else {
        let session = acp_session::run_acp(&mut pipe, program, job, state, meta);
        let result = cancellable(job, ctx, super::compaction::bounded(job, session)).await;
        if let Err(ProviderExecError::Failed(reason)) = &result
            && let Some(error) = &pipe.opening_usage.rejection
        {
            state.record_failure(error, reason);
        }
        if result
            .as_ref()
            .is_err_and(|e| e.is_interrupted() || e.is_timeout())
        {
            pipe.cancel_acp(state, program.driver).await;
        }
        result
    };
    drop(pi_tools);
    let interrupted = outcome
        .as_ref()
        .is_err_and(ProviderExecError::is_interrupted);
    if outcome.is_err()
        && let Some(request) = interrupt
        && timeout(state.cancel_grace(), opencode::cancel(request, state))
            .await
            .is_err()
    {
        tracing::warn!("OpenCode cancellation grace elapsed");
    }
    let reaped =
        tokio::task::spawn_blocking(move || child.kill_tree_and_wait(Duration::from_secs(5))).await;
    let stderr_tail = if interrupted || state.check_policy_denials().is_err() {
        drain.abort();
        String::new()
    } else {
        match timeout(Duration::from_millis(250), &mut drain).await {
            Ok(Ok(tail)) => tail,
            _ => {
                drain.abort();
                String::new()
            }
        }
    };
    if let Err(err) = outcome {
        if !stderr_tail.is_empty() {
            tracing::warn!(
                driver = program.driver,
                stderr_bytes = stderr_tail.len(),
                "native provider turn failed"
            );
        }
        outcome = Err(if err.is_timeout() {
            err
        } else {
            err.with_stderr(&stderr_tail)
        });
    }
    reaped
        .map_err(|_| "provider cleanup join failed")?
        .map_err(|_| "provider cleanup failed")?;
    outcome
}

#[cfg(test)]
mod tests;
