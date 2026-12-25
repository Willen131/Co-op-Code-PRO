//! Native line protocols share a bounded, guarded child and a turn-scoped MCP grant.
use super::{EffectExecutionContext, Job, events::Turn, programs::Program, tools::TurnTools};
use coop_primitives::RuntimeMode;
use coop_process_guard::{GuardedChild, SpawnSpec};
use coop_provider_acp as acp;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout},
    time::timeout,
};

mod cursor;
mod env;
mod opencode;
pub(crate) mod permission;
mod pi;
pub(crate) use env::{sanitized_process_env, spawn_stderr_tail};
pub(super) use env::supports_options;
use env::{arguments, full, model, option, option_pair};

type Result<T = ()> = std::result::Result<T, &'static str>;
const LIMIT: usize = 8 * 1024 * 1024;

struct Pipe {
    compact_session: Option<(String, bool)>,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}
async fn write_frame(input: &mut ChildStdin, value: Value) -> Result {
    let mut data = value.to_string();
    if data.len() > LIMIT {
        return Err("provider input too large");
    }
    data.push('\n');
    input
        .write_all(data.as_bytes())
        .await
        .map_err(|_| "provider pipe closed")
}

impl Pipe {
    async fn send(&mut self, value: Value) -> Result {
        write_frame(&mut self.input, value).await
    }
    async fn next(&mut self) -> Result<Value> {
        next_frame(&mut self.output).await
    }
}
async fn next_frame(output: &mut BufReader<ChildStdout>) -> Result<Value> {
    let mut bytes = Vec::new();
    let n = output
        .take((LIMIT + 1) as u64)
        .read_until(b'\n', &mut bytes)
        .await
        .map_err(|_| "provider read failed")?;
    if n == 0 || n > LIMIT || !bytes.ends_with(b"\n") {
        return Err("invalid or truncated provider frame");
    }
    serde_json::from_slice(&bytes).map_err(|_| "invalid provider JSON")
}
struct Prompt<'a, 'b> {
    job: &'a Job,
    state: &'a mut Turn<'b>,
    driver: &'static str,
    generation: acp::AcpProtocolGeneration,
    last_flush: Option<std::time::Instant>,
}
const AUTH_REQUIRED: &str = "ACP authentication required";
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
    async fn require_compact(&mut self, session: &str) -> Result {
        timeout(Duration::from_secs(3), async {
            loop {
                if let Some((id, supported)) = &self.compact_session
                    && id == session
                {
                    return if *supported {
                        Ok(())
                    } else {
                        Err("ACP session did not advertise /compact")
                    };
                }
                let frame = self.next().await?;
                if !frame["id"].is_null() {
                    return Err("Unexpected ACP request during command discovery");
                }
                if frame["method"] == "session/update" {
                    self.compact_session = advertised_compact(&frame["params"]);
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
        mut prompt: Option<Prompt<'_, '_>>,
        text: &mut String,
    ) -> Result<Value> {
        self.send(json!({"jsonrpc":"2.0","id":id,"method":request.0,"params":request.1}))
            .await?;
        let mut accepted = false;
        let mut idle = None;
        let mut requests = std::collections::HashSet::new();
        let mut steer_id: u32 = 100;
        let mut pending_steer: Option<(u32, String)> = None;
        loop {
            let can_live_steer = prompt
                .as_ref()
                .is_some_and(|ctx| matches!(ctx.driver, "grok" | "kiro"))
                && pending_steer.is_none();
            let frame = if let Some(ctx) = prompt.as_ref()
                && can_live_steer
            {
                let next_f = next_frame(&mut self.output);
                tokio::pin!(next_f);
                loop {
                    tokio::select! {
                        biased;
                        _ = ctx.job.steering.notified(), if pending_steer.is_none() => {
                            if let Some(claimed) = ctx.job.steering.claim()?
                                && let Some(sid) = ctx.state.thread_id.as_deref()
                            {
                                let req = if ctx.driver == "grok" {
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
                self.next().await?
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
                    let answer = if method == "session/request_permission" {
                        let result = if let Some(ctx) = prompt.as_mut()
                            && (frame["id"].is_i64()
                                || frame["id"].as_str().is_some_and(|s| s.len() <= 256))
                            && requests.len() < 1024
                            && requests.insert(frame["id"].to_string())
                        {
                            permission::respond(ctx.job, ctx.state, ctx.driver, p).await?
                        } else {
                            acp::build_permission_response(None, &[])
                        };
                        json!({"result":result})
                    } else {
                        json!({"error":{"code":-32601,"message":"Unsupported client operation"}})
                    };
                    let mut reply = answer;
                    reply["id"] = frame["id"].clone();
                    reply["jsonrpc"] = json!("2.0");
                    self.send(reply).await?;
                } else if method == "session/update"
                    && p["update"]["sessionUpdate"] == "available_commands_update"
                {
                    self.compact_session = advertised_compact(p);
                } else if method == "session/update"
                    && let Some(ctx) = prompt.as_mut()
                    && p["sessionId"].as_str() == ctx.state.thread_id.as_deref()
                {
                    let u = &p["update"];
                    if !u["_meta"]["cognition.ai/subagent_context"]["parentAgentId"].is_null() {
                        continue;
                    }
                    match u["sessionUpdate"].as_str() {
                        Some("compaction_update") => match u["status"].as_str() {
                            Some("completed") => {
                                ctx.state.compact_update(ctx.driver, u, true).await?
                            }
                            Some("failed" | "cancelled") => {
                                ctx.state.compact_update(ctx.driver, u, false).await?;
                                return Err("ACP context compaction failed");
                            }
                            Some(
                                "started" | "running" | "in_progress" | "inProgress" | "pending",
                            ) => ctx.state.compact_update(ctx.driver, u, false).await?,
                            _ => {}
                        },
                        Some("compaction_summary_chunk") => {
                            if !ctx.state.compaction.active && !ctx.state.compaction.completed {
                                ctx.state.compact_update(ctx.driver, u, false).await?;
                            }
                            if ctx.state.compaction.active
                                && (u["compactionId"].is_null()
                                    || ctx.state.compaction.matches_id(u))
                                && let Some(part) = u["content"]["text"].as_str()
                            {
                                append(&mut ctx.state.compaction.summary, part)?;
                            }
                        }
                        Some("usage_update") => {
                            if let Some(used) = u["used"].as_u64() {
                                ctx.state.compaction.used = Some(used);
                                ctx.state.compaction.limit = u["size"].as_u64();
                            }
                        }
                        _ => {}
                    }
                    if u["sessionUpdate"] == "agent_message_chunk" && u["content"]["type"] == "text"
                    {
                        append(
                            text,
                            u["content"]["text"].as_str().ok_or("missing ACP text")?,
                        )?;
                        let idx = if ctx.state.messages.is_empty() {
                            ctx.state.messages.push((
                                format!("{}:{}", ctx.driver, ctx.job.attempt["id"]),
                                String::new(),
                            ));
                            0
                        } else {
                            0
                        };
                        ctx.state.messages[idx].1.clone_from(text);
                        if ctx.last_flush.is_none_or(|t| t.elapsed() >= Duration::from_millis(80)) {
                            let _ = ctx.state.partial(idx).await;
                            ctx.last_flush = Some(std::time::Instant::now());
                        }
                    } else if matches!(
                        u["sessionUpdate"].as_str(),
                        Some("agent_thought_chunk" | "tool_call" | "tool_call_update")
                    ) {
                        let is_thought = u["sessionUpdate"] == "agent_thought_chunk";
                        let act = if is_thought {
                            json!({"type":"reasoning","status":"running","streaming":true,"text":u["content"]["text"].as_str().unwrap_or_default()})
                        } else {
                            let status = match u["status"].as_str() {
                                Some("completed") => "completed",
                                Some("failed" | "error") => "failed",
                                _ => "running",
                            };
                            json!({"type":"dynamic_tool","status":status,"toolName":u["title"].as_str().or_else(|| u["kind"].as_str()),"input":u.get("rawInput"),"output":u.get("rawOutput")})
                        };
                        let _ = ctx.state.activity(if is_thought { 0 } else { 1 }, act).await;
                    }
                    if ctx.generation == acp::AcpProtocolGeneration::V2
                        && u["sessionUpdate"] == "state_update"
                        && u["state"] == "idle"
                    {
                        let reason =
                            json!({"stopReason":u["stopReason"].as_str().unwrap_or("end_turn")});
                        if accepted {
                            return Ok(reason);
                        }
                        idle = Some(reason);
                    }
                }
            } else if frame["id"] == id {
                if frame["error"]["code"] == -32000 {
                    let msg = frame["error"]["message"]
                        .as_str()
                        .unwrap_or_default()
                        .to_ascii_lowercase();
                    if msg.is_empty()
                        || msg.contains("auth")
                        || msg.contains("login")
                        || msg.contains("sign in")
                        || msg.contains("credential")
                        || msg.contains("unauthorized")
                    {
                        return Err(AUTH_REQUIRED);
                    }
                    return Err("ACP request rejected by provider");
                }
                if !frame["error"].is_null() {
                    return Err("ACP request rejected. Check login, model and CLI version.");
                }
                let result = frame.get("result").ok_or("missing ACP result")?;
                if prompt.is_none() || result["stopReason"].is_string() {
                    return Ok(result.clone());
                }
                if prompt
                    .as_ref()
                    .is_some_and(|p| p.generation == acp::AcpProtocolGeneration::V1)
                {
                    return Err("missing ACP completion reason");
                }
                if let Some(result) = idle.take() {
                    return Ok(result);
                }
                accepted = true;
            }
        }
    }
}
fn append(text: &mut String, part: &str) -> Result {
    if text.len().saturating_add(part.len()) > LIMIT {
        return Err("provider output too large");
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
        .map_err(|_| "cannot commit provider session")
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
        return Err("interrupted");
    }
    if program.driver == "opencode"
        && let Some(external_url) = meta.and_then(|m| m.server_url.as_deref())
    {
        let mut user = job.cancel.subscribe();
        let mut worker = ctx.cancel_rx.clone();
        let mut interrupt = None;
        let outcome = tokio::select! {
            biased;
            _ = user.wait_for(|v| *v) => Err("interrupted"),
            _ = worker.wait_for(|v| *v) => Err("interrupted"),
            res = super::compaction::bounded(
                job,
                opencode::run_external(external_url, &program.environment, &mut interrupt, job, state),
            ) => res,
        };
        if outcome.is_err()
            && let Some(req) = interrupt
        {
            let _ = timeout(Duration::from_secs(2), opencode::cancel(req)).await;
        }
        return outcome;
    }
    let pi_tools = if program.driver == "pi" && !job.access.read_only {
        TurnTools::open(job).await?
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
    if program.driver == "antigravity"
        && let Some(hp) = meta.and_then(|m| m.home_path.as_ref())
    {
        extra_env.push(("ANTIGRAVITY_PROFILE_DIR".into(), hp.to_string_lossy().into_owned()));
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
    .map_err(|_| "provider launch failed")?;
    let mut pipe = Pipe {
        compact_session: None,
        input: child.take_stdin().ok_or("missing provider stdin")?,
        output: BufReader::new(child.take_stdout().ok_or("missing provider stdout")?),
    };
    let drain = spawn_stderr_tail(child.take_stderr().ok_or("missing provider stderr")?);
    let mut user = job.cancel.subscribe();
    let mut worker = ctx.cancel_rx.clone();
    let mut interrupt = None;
    let session = async {
        match program.driver {
            "pi" => pi::run(&mut pipe, job, state).await,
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
            "muse" => muse_session::run_muse(&mut pipe, job, state).await,
            _ => acp_session::run_acp(&mut pipe, program, job, state).await,
        }
    };
    let outcome = tokio::select! {
        biased;
        _=user.wait_for(|v|*v)=>Err("interrupted"),
        _=worker.wait_for(|v|*v)=>Err("interrupted"),
        result=super::compaction::bounded(job,session)=>result,
    };
    if outcome.is_err()
        && let Some(request) = interrupt
    {
        let _ = timeout(Duration::from_secs(2), opencode::cancel(request)).await;
    }
    let reaped =
        tokio::task::spawn_blocking(move || child.kill_tree_and_wait(Duration::from_secs(5))).await;
    let stderr_tail = timeout(Duration::from_millis(250), drain)
        .await
        .ok()
        .and_then(std::result::Result::ok)
        .unwrap_or_default();
    if let Err(err) = outcome
        && !stderr_tail.is_empty()
    {
        tracing::warn!(driver = program.driver, error = err, stderr = %stderr_tail, "native provider turn failed");
    }
    reaped
        .map_err(|_| "provider cleanup join failed")?
        .map_err(|_| "provider cleanup failed")?;
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn acp_requires_agent_managed_login_and_compatible_modes() {
        let mut params = json!({"sessionId":"s","update":{"sessionUpdate":"available_commands_update","availableCommands":[]}});
        assert_eq!(advertised_compact(&params), None);
        params["update"]["availableCommands"] = json!([{"name":"clear"}]);
        assert_eq!(advertised_compact(&params), Some(("s".into(), false)));
        params["update"]["availableCommands"] = json!([{"name":"compact"}]);
        assert_eq!(advertised_compact(&params), Some(("s".into(), true)));
        let methods = [
            json!({"id":"terminal","type":"terminal"}),
            json!({"id":"login","type":"agent"}),
        ];
        assert_eq!(acp_session::managed_auth(&methods, None), Ok("login"));
        assert!(acp_session::managed_auth(&methods, Some("terminal")).is_err());
        assert!(acp_session::managed_auth(&methods, Some("missing")).is_err());
        let result = json!({"modes":{"availableModes":[{"id":"full-access"},{"id":"ask"}]}});
        assert_eq!(acp_session::restricted_mode(&result, false), Ok("ask"));
        assert!(acp_session::restricted_mode(&result, true).is_err());
        assert_eq!(
            acp_session::restricted_mode(
                &json!({"configOptions":[{"id":"mode","options":[{"value":"plan"}]}]}),
                true
            ),
            Ok("plan")
        );
    }
}
