use std::collections::{HashMap, VecDeque};
use std::io;
use std::path::Path;
use std::process::ExitStatus;

use crate::tasks::{ClaudeTaskControl, Request};
use coop_primitives::{InteractionMode, RuntimeMode};
use coop_process_guard::{GuardedChild, SpawnSpec};
use coop_provider_core::{ProviderAdapterEvent, ProviderDriver, ProviderTurnRequest};
use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt, BufReader};
#[path = "session/io.rs"]
mod pipes;
use tokio::process::{ChildStdin, ChildStdout};
use tokio::sync::{mpsc, oneshot};

use crate::control::{self, malformed, required};
use crate::model::compile_claude_model_selection;
use crate::stream_json::encode_frame;
use crate::win_args::{self, PreparedArgs};
use crate::{ClaudeDriver, ClaudeProviderError as Error, TempArgFileGuard};

fn option<'a>(req: &'a ProviderTurnRequest, key: &str) -> Option<&'a str> {
    req.options.get(key)?.as_str()
}

pub fn launch_args(
    program: &str,
    req: &ProviderTurnRequest,
    dir: &Path,
) -> Result<PreparedArgs, Error> {
    let selection = compile_claude_model_selection(&req.model, &req.options);
    let mode = if req.read_only || req.interaction_mode == InteractionMode::Plan {
        "plan"
    } else {
        match req.runtime_mode {
            RuntimeMode::ApprovalRequired => "default",
            RuntimeMode::AutoAcceptEdits => "acceptEdits",
            RuntimeMode::Auto => "auto",
            RuntimeMode::FullAccess => "bypassPermissions",
        }
    };
    let mut args = [
        "--print",
        "--output-format",
        "stream-json",
        "--input-format",
        "stream-json",
        "--verbose",
        "--permission-prompt-tool",
        "stdio",
        "--include-partial-messages",
        "--permission-mode",
        mode,
        "--model",
        &selection.api_model_id,
    ]
    .map(str::to_owned)
    .to_vec();
    if req.read_only || req.interaction_mode == InteractionMode::Plan {
        args.extend([
            "--tools".into(),
            format!(
                "{},AskUserQuestion,ExitPlanMode",
                control::CLAUDE_READ_ONLY_ALLOWED_TOOLS.join(",")
            ),
        ]);
    }
    for (flag, value) in [
        ("--effort", selection.effort.as_deref()),
        ("--system-prompt", option(req, "systemPrompt")),
        ("--append-system-prompt", option(req, "appendSystemPrompt")),
        ("--resume", option(req, "resume")),
        ("--resume-session-at", option(req, "resumeSessionAt")),
    ] {
        if let Some(value) = value {
            args.extend([flag.into(), value.into()]);
        }
    }
    if option(req, "resume").is_none()
        && let Some(id) = option(req, "sessionId")
    {
        args.extend(["--session-id".into(), id.into()]);
    }
    if !selection.settings.is_empty() {
        if selection.settings.contains_key("mcpServers") {
            return Err(malformed("MCP configuration must use mcp_set_servers").into());
        }
        args.extend([
            "--settings".into(),
            serde_json::to_string(&selection.settings)?,
        ]);
    }
    if let Some(token) = req.mcp_auth_token.as_deref().filter(|t| !t.is_empty())
        && args.iter().any(|arg| arg.contains(token))
    {
        return Err(malformed("MCP token in command arguments").into());
    }
    Ok(win_args::prepare_windows_args(program, args, dir)?)
}

/// The child drops before its argument files on cancellation or early return.
pub struct ClaudeSession {
    child: GuardedChild,
    files: Vec<TempArgFileGuard>,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    frames: coop_provider_core::frames::Frames,
    stderr: Option<pipes::Stderr>,
    driver: ClaudeDriver,
    startup: VecDeque<Value>,
    approvals: HashMap<String, Value>,
    read_only: bool,
    initialized: bool,
    received_result: bool,
    suggestion: Option<(String, String)>,
    tasks: ClaudeTaskControl,
    commands: mpsc::Receiver<Request>,
    stop_seq: u64,
    stops: HashMap<String, oneshot::Sender<bool>>,
}

impl ClaudeSession {
    pub async fn spawn(program: &str, req: &ProviderTurnRequest) -> Result<Self, Error> {
        Self::spawn_with_env(program, req, &[]).await
    }
    pub async fn spawn_with_env(
        program: &str,
        req: &ProviderTurnRequest,
        variables: &[(String, String)],
    ) -> Result<Self, Error> {
        let mut resumed;
        let mut req = req;
        let interrupted = req
            .options
            .get("resumeInterrupted")
            .and_then(Value::as_bool)
            == Some(true);
        if interrupted {
            let session = option(req, "resume")
                .ok_or_else(|| malformed("resume requires a session"))?
                .to_owned();
            let boundary = option(req, "resumeSessionAt").map(str::to_owned);
            let cwd = req.cwd.clone().map_or_else(std::env::current_dir, Ok)?;
            let config = variables
                .iter()
                .rev()
                .find(|(k, _)| k.eq_ignore_ascii_case("CLAUDE_CONFIG_DIR"))
                .map(|(_, v)| std::path::PathBuf::from(v));
            let cursor = tokio::task::spawn_blocking(move || {
                crate::ClaudeHistory::from_config_or_env(config.as_deref(), &cwd)?
                    .rollback(&session, boundary.as_deref())
            })
            .await
            .map_err(io::Error::other)??;
            resumed = req.clone();
            resumed
                .options
                .insert("resumeSessionAt".into(), cursor.into());
            req = &resumed;
        }
        let PreparedArgs { args, files } = launch_args(program, req, &std::env::temp_dir())?;
        let mut envs = pipes::environment(variables);
        if let Some(alias) = compile_claude_model_selection(&req.model, &req.options).pinned_alias {
            envs.push((
                format!("ANTHROPIC_DEFAULT_{}_MODEL", alias.to_ascii_uppercase()).into(),
                alias.into(),
            ));
        }
        if interrupted {
            envs.extend(crate::history::RESUME_ENV.map(|(k, v)| (k.into(), v.into())));
        }
        let mut child = GuardedChild::spawn(SpawnSpec {
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
            cwd: req.cwd.clone(),
            env_clear: true,
            envs,
            kill_on_parent_death: true,
            hide_window: true,
            extra_pipes: 0,
        })?;
        let input = child
            .take_stdin()
            .ok_or_else(|| io::Error::from(io::ErrorKind::BrokenPipe))?;
        let output = child
            .take_stdout()
            .ok_or_else(|| io::Error::from(io::ErrorKind::BrokenPipe))?;
        let stderr = child
            .take_stderr()
            .map(|reader| pipes::Stderr::start(reader, variables, req.mcp_auth_token.as_deref()));
        let mut startup = VecDeque::from([control::initialize("init", option(req, "title"))]);
        if let Some(endpoint) = &req.mcp_endpoint {
            let mut server = json!({"type":"http","url":endpoint});
            if let Some(token) = &req.mcp_auth_token {
                server["headers"] = json!({"Authorization":format!("Bearer {token}")});
            }
            startup.push_back(control::mcp_set_servers("mcp", json!({"coop-code":server})));
        }
        startup.push_back(control::user_frame_for_request(req, option(req, "uuid"))?);
        let (sender, commands) = mpsc::channel(32);
        let mut session = Self {
            child,
            files,
            input: Some(input),
            output: BufReader::new(output),
            frames: Default::default(),
            stderr,
            driver: ClaudeDriver::for_turn(req),
            startup,
            read_only: req.read_only || req.interaction_mode == InteractionMode::Plan,
            approvals: HashMap::new(),
            initialized: false,
            received_result: false,
            suggestion: None,
            tasks: ClaudeTaskControl(sender),
            commands,
            stop_seq: 0,
            stops: HashMap::new(),
        };
        if let Err(err) = session.send_next().await {
            return Err(session.diagnostic(err).await);
        }
        Ok(session)
    }

    async fn diagnostic(&mut self, err: Error) -> Error {
        if let Some(mut stderr) = self.stderr.take() {
            let tail = stderr.finish().await;
            if !tail.is_empty() {
                return Error::WithStderr {
                    source: Box::new(err),
                    stderr: tail,
                };
            }
        }
        err
    }

    async fn send_next(&mut self) -> Result<(), Error> {
        let frame = self
            .startup
            .front()
            .ok_or_else(|| malformed("empty startup queue"))?;
        let encoded = encode_frame(frame)?;
        self.input
            .as_mut()
            .ok_or_else(|| io::Error::from(io::ErrorKind::BrokenPipe))?
            .write_all(&encoded)
            .await?;
        if frame["type"] == "user" {
            self.startup.pop_front();
        }
        Ok(())
    }

    async fn write(&mut self, frame: &Value) -> Result<(), Error> {
        let bytes = encode_frame(frame)?;
        self.input
            .as_mut()
            .ok_or_else(|| io::Error::from(io::ErrorKind::BrokenPipe))?
            .write_all(&bytes)
            .await?;
        Ok(())
    }

    pub async fn send_control(&mut self, frame: &Value) -> Result<(), Error> {
        if frame["type"] != "control_request" || !self.startup.is_empty() {
            return Err(malformed("expected control_request after startup").into());
        }
        required(frame, "request_id")?;
        match required(&frame["request"], "subtype")? {
            "get_usage" | "stop_task" | "interrupt" | "set_model" => {}
            "set_permission_mode" | "mcp_set_servers" if !self.read_only => {}
            _ => return Err(malformed("unsupported control request").into()),
        }
        self.write(frame).await
    }

    /// Sends a live steering `user` message (`priority: "next"`) over stdin once startup completes.
    pub async fn send_steer(
        &mut self,
        content: impl Into<Value>,
        uuid: Option<&str>,
    ) -> Result<(), Error> {
        if !self.startup.is_empty() {
            return Err(malformed("cannot steer before startup completes").into());
        }
        let frame = control::steer_user_frame(content, uuid);
        self.write(&frame).await
    }

    pub async fn answer_questions(&mut self, id: &str, answers: Value) -> Result<(), Error> {
        let pending = self
            .approvals
            .get(id)
            .ok_or_else(|| malformed("unknown question"))?;
        let response = control::question_response(pending, answers)?;
        self.write(&response).await?;
        self.approvals.remove(id);
        Ok(())
    }

    pub async fn approve_for_session(&mut self, id: &str) -> Result<(), Error> {
        if self.read_only {
            return Err(malformed("read-only session grant").into());
        }
        let pending = self
            .approvals
            .get(id)
            .ok_or_else(|| malformed("unknown approval"))?;
        let response = control::session_response(pending)?;
        self.write(&response).await?;
        self.approvals.remove(id);
        Ok(())
    }

    pub async fn approve(&mut self, id: &str, allow: bool) -> Result<(), Error> {
        let pending = self
            .approvals
            .get(id)
            .ok_or_else(|| malformed("unknown approval"))?;
        let response = control::can_use_tool_response(pending, self.read_only, allow)?;
        self.write(&response).await?;
        self.approvals.remove(id);
        Ok(())
    }

    async fn handle_control(&mut self, raw: &Value) -> Result<bool, Error> {
        match required(raw, "type")? {
            "control_response" if !self.startup.is_empty() => {
                let body = &raw["response"];
                let id = required(body, "request_id")?;
                if self.startup[0]["request_id"] != id {
                    return Err(malformed("unexpected startup response id").into());
                }
                let degraded = startup_degraded(&self.startup[0], body)?;
                self.startup.pop_front();
                self.send_next().await?;
                return Ok(degraded);
            }
            "control_response" => {
                let body = &raw["response"];
                if let Some(reply) = self.stops.remove(required(body, "request_id")?) {
                    let _ = reply.send(body["subtype"] == "success");
                }
            }
            "control_request" if raw["request"]["subtype"] == "can_use_tool" => {
                let id = required(raw, "request_id")?;
                if let Some(response) = control::automatic_response(raw, self.read_only)? {
                    self.write(&response).await?;
                } else {
                    self.approvals.insert(id.into(), raw.clone());
                }
            }
            "control_cancel_request" => {
                self.approvals.remove(required(raw, "request_id")?);
            }
            _ => {}
        }
        Ok(false)
    }

    /// The final startup frame is the user prompt. Only a successful write removes it.
    pub fn prompt_dispatched(&self) -> bool {
        self.startup.is_empty()
    }

    pub fn task_control(&self) -> ClaudeTaskControl {
        self.tasks.clone()
    }

    async fn task_request(
        &mut self,
        request: Request,
    ) -> Result<Option<ProviderAdapterEvent>, Error> {
        match request {
            Request::Wait {
                native,
                ids,
                waiting,
                reply,
            } => {
                if !reply.is_closed()
                    && let Some((matched, event)) =
                        self.driver.state.lock().mark(&native, ids, waiting)
                {
                    let changed = !matched.is_empty();
                    let _ = reply.send(Some(matched));
                    return Ok(changed.then_some(event));
                }
                let _ = reply.send(None);
            }
            Request::Stop {
                native,
                task,
                reply,
            } => {
                self.stops.retain(|_, reply| !reply.is_closed());
                if reply.is_closed()
                    || self.stops.len() >= 32
                    || !self.driver.state.lock().running_workflow(&native, &task)
                {
                    let _ = reply.send(false);
                    return Ok(None);
                }
                self.stop_seq += 1;
                let id = format!("workflow-stop-{}", self.stop_seq);
                self.send_control(&control::stop_task(&id, &task)).await?;
                self.stops.insert(id, reply);
            }
        }
        Ok(None)
    }

    /// Drive the handshake and subsequent messages. Keep reading after a result for late tasks.
    pub async fn next_events(&mut self) -> Result<Option<Vec<ProviderAdapterEvent>>, Error> {
        match self.read_events().await {
            Err(err) => Err(self.diagnostic(err).await),
            ok => ok,
        }
    }

    async fn read_events(&mut self) -> Result<Option<Vec<ProviderAdapterEvent>>, Error> {
        loop {
            let raw = tokio::select! {
                result=pipes::next(&mut self.output,&mut self.frames)=>match result?{Some(frame)=>frame,None=>break},
                Some(request)=self.commands.recv(),if self.startup.is_empty()=>{
                    if let Some(event)=self.task_request(request).await?{return Ok(Some(vec![event]));}
                    continue;
                }
            };
            if crate::stream_json::is_replay(&raw) {
                continue;
            }
            if raw["type"] == "prompt_suggestion" {
                if self.received_result
                    && let (Some(native), Some(text)) = (
                        raw["session_id"].as_str(),
                        raw["suggestion"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty() && s.len() <= 120000),
                    )
                {
                    self.suggestion = Some((native.to_owned(), text.to_owned()));
                }
                continue;
            }
            if raw["type"] == "control_request"
                && raw["request"]["subtype"] == "can_use_tool"
                && (!self.startup.is_empty() || !self.initialized || self.received_result)
            {
                self.write(&control::can_use_tool_response(&raw, true, false)?)
                    .await?;
                continue;
            }
            if self.handle_control(&raw).await? {
                return Ok(Some(vec![ProviderAdapterEvent::DiagnosticLog {
                    driver: crate::DRIVER_KIND.into(),
                    level: coop_provider_core::DiagnosticLogLevel::Warn,
                    message: "Claude rejected mcp_set_servers; continuing without Co-op tools"
                        .into(),
                    frame: None,
                    extra: Default::default(),
                }]));
            }
            let events = self.driver.normalize_raw_frame(&raw)?;
            if raw["type"] == "system" && raw["subtype"] == "init" {
                self.initialized = true;
            }
            if raw["type"] == "result" {
                self.received_result = true;
            }
            if !events.is_empty() {
                return Ok(Some(events));
            }
        }
        self.commands.close();
        self.stops.clear();
        self.input.take();
        let status = self.child.wait().await?;
        self.files.clear();
        if !status.success() || !self.startup.is_empty() || !self.received_result {
            return Err(io::Error::other(format!("unexpected Claude CLI exit: {status}")).into());
        }
        Ok(None)
    }

    pub async fn take_suggestion(&mut self, native: &str) -> Option<String> {
        if let Some((id, text)) = self.suggestion.take()
            && id == native
        {
            return Some(text);
        }
        if !self.received_result {
            return None;
        }
        while let Some(raw) = pipes::next(&mut self.output, &mut self.frames).await.ok()? {
            if raw["type"] == "prompt_suggestion" && raw["session_id"] == native {
                return raw["suggestion"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && s.len() <= 120000)
                    .map(str::to_owned);
            }
        }
        None
    }

    pub async fn cancel(mut self) -> Result<ExitStatus, Error> {
        self.input.take();
        // Unix termination can wait for a grace period. Keep that and any
        // fallback Drop cleanup off the async worker even if the caller times out.
        let reap = tokio::task::spawn_blocking(move || {
            self.child
                .kill_tree_and_wait(std::time::Duration::from_millis(80))?;
            Ok::<_, Error>(self.child)
        });
        tokio::time::timeout(std::time::Duration::from_millis(100), async {
            let mut child = reap.await.map_err(io::Error::other)??;
            Ok(child.wait().await?)
        })
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
    }
}

fn startup_degraded(request: &Value, body: &Value) -> Result<bool, Error> {
    let errors = &body["response"]["errors"];
    if body["subtype"] == "success"
        && (errors.is_null()
            || errors.as_object().is_some_and(|e| e.is_empty())
            || errors.as_array().is_some_and(|e| e.is_empty()))
    {
        return Ok(false);
    }
    if request["request"]["subtype"] == "mcp_set_servers" {
        return Ok(true);
    }
    Err(Error::Control {
        request: required(body, "request_id")?.into(),
        reason: "Claude startup rejected".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_mcp_rejection_is_optional() -> Result<(), Error> {
        let mcp = control::mcp_set_servers("mcp", json!({}));
        for response in [
            json!({"request_id":"mcp","subtype":"error"}),
            json!({"request_id":"mcp","subtype":"success","response":{"errors":{"coop-code":"disabled"}}}),
        ] {
            assert!(startup_degraded(&mcp, &response)?);
            assert!(startup_degraded(&control::initialize("init", None), &response).is_err());
        }
        assert!(!startup_degraded(&mcp, &json!({"subtype":"success"}))?);
        Ok(())
    }
}
