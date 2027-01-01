//! Run guarded workspace commands for an active Direct session.
//! Approval precedes launch. Only the session owns commands across RPC timeouts.

use super::*;
use coop_primitives::ThreadId;
use coop_process_guard::{GuardedChild, SpawnSpec};
use coop_server_runtime::provider_execution::{ExpandCallerScope, OutputDietStore};
use parking_lot::Mutex;
use regex::Regex;
use serde::Deserialize;
use std::{ffi::OsStr, sync::Weak, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    sync::Notify,
    time::{Instant, sleep_until, timeout, timeout_at},
};
use tokio_util::sync::CancellationToken;

#[path = "direct_tail.rs"]
mod direct_tail;
use direct_tail::Tail;

const MAX_RUNNING: usize = 8;
const MAX_RETAINED: usize = 32;
const PREVIEW: usize = 3 * 1024;
const POLL_COALESCE: Duration = Duration::from_millis(120);
const UPDATE_INTERVAL: Duration = Duration::from_millis(250);

pub(super) fn tools() -> Vec<Tool> {
    let string = json!({"type":"string"});
    let number = json!({"type":"integer"});
    vec![Tool {
        name: "coop_direct_exec",
        description: "Run shell command or executable with args in relative cwd. Retry approval_pending with requestId. Poll/kill by commandId. Expand dietRef by lines or byte offset. waitMs 15000, max 25000.",
        schema: json!({
            "type":"object","additionalProperties":false,"required":["threadId","mode"],
            "properties":{
                "threadId":string,"mode":{"enum":["run","poll","kill","expand"],"type":"string"},
                "command":{"type":"string","minLength":1,"maxLength":8192},"args":{"type":"array","items":string},"cwd":string,
                "commandId":string,"waitMs":{"type":"integer","minimum":0},"requestId":string,
                "dietRef":string,"grep":string,"startLine":number,"endLine":number,
                "offset":number,"maxBytes":number
            }
        }),
        write: true,
        call: |ctx, scope, args| Box::pin(execute(ctx, scope, args, None)),
    }]
}

pub(super) struct CommandState {
    id: String,
    input: String,
    started: String,
    created: Instant,
    cancel: CancellationToken,
    activity_changed: Notify,
    poll_changed: Notify,
    exited: CancellationToken,
    done: CancellationToken,
    output: Mutex<Output>,
}

#[derive(Default)]
struct Output {
    streams: [Tail; 2],
    outcome: Option<Outcome>,
    snapshot: Option<(String, bool, usize)>,
}

#[derive(Clone, Copy)]
struct Outcome {
    status: &'static str,
    code: Option<i32>,
}

const RUNNING: Outcome = Outcome {
    status: "running",
    code: None,
};
const FAILED: Outcome = Outcome {
    status: "failed",
    code: None,
};

fn preview(raw: &str) -> String {
    static ANSI: std::sync::OnceLock<Option<Regex>> = std::sync::OnceLock::new();
    let ansi = ANSI.get_or_init(|| {
        Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)").ok()
    });
    let re = ansi.as_ref();
    let clean = re.map_or(raw.into(), |r| r.replace_all(raw, ""));
    let mut body = String::new();
    let mut errors = String::new();
    let mut compiling = false;
    let signals = ["error", "failed", "panicked", "assert", "left:", "right:"];
    for line in clean.replace("\r\n", "\n").split_inclusive(['\n', '\r']) {
        let lower = line.to_ascii_lowercase();
        let signal = signals.iter().any(|&k| lower.contains(k));
        let build = lower.trim_start().starts_with("compiling ");
        if signal && errors.len() < PREVIEW {
            errors.push_str(line);
        }
        if signal || !(line.ends_with('\r') || build && compiling) {
            body.push_str(line);
        }
        compiling = build && !line.ends_with('\r');
    }
    body.retain(|c| !c.is_control() || matches!(c, '\n' | '\t'));
    if body.len() <= PREVIEW {
        return body;
    }
    errors.retain(|c| !c.is_control() || matches!(c, '\n' | '\t'));
    errors.truncate(errors.floor_char_boundary(PREVIEW / 2));
    let side = (PREVIEW - errors.len() - 12) / 2;
    let head = &body[..body.floor_char_boundary(side)];
    let tail = &body[body.ceil_char_boundary(body.len() - side)..];
    format!("{head}\n...\n{errors}...\n{tail}")
}

impl CommandState {
    fn new(input: String, cancel: CancellationToken) -> Self {
        Self {
            id: format!("direct-command:{}", crate::auth::random_hex(16)),
            input,
            started: direct::now(),
            created: Instant::now(),
            cancel,
            activity_changed: Notify::new(),
            poll_changed: Notify::new(),
            exited: CancellationToken::new(),
            done: CancellationToken::new(),
            output: Mutex::default(),
        }
    }

    async fn wait_for_poll(&self, deadline: Instant) {
        // Register before inspecting output. Publishing activity has its own
        // notification so it cannot consume a poll wakeup (or vice versa).
        let changed = self.poll_changed.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        if !self.output.lock().streams.iter_mut().any(Tail::has_unread) {
            tokio::select! {
                () = self.done.cancelled() => return,
                () = sleep_until(deadline) => return,
                () = &mut changed => {}
            }
        }
        let until = deadline.min(Instant::now() + POLL_COALESCE);
        let _ = timeout_at(until, self.done.cancelled()).await;
    }

    fn response(&self, diet: &OutputDietStore, owner: &ThreadId) -> Value {
        let mut output = self.output.lock();
        let done = self.done.is_cancelled();
        let outcome = output.outcome.filter(|_| done).unwrap_or(RUNNING);
        // Poll previews are incremental. The reference covers both complete streams.
        let mut raw = String::new();
        let out = output.streams[0].take(done, &mut raw);
        let split = raw.len();
        let err = output.streams[1].take(done, &mut raw);
        if !out.is_empty() || !err.is_empty() {
            let (id, clamped) = diet.store_snapshot(owner, &raw);
            output.snapshot = Some((id, clamped, split));
        }
        let snapshot = output.snapshot.clone();
        drop(output);
        let stdout = preview(&out);
        let stderr = preview(&err);
        json!({
            "commandId":self.id, "status":outcome.status, "exitCode":outcome.code,
            "stdout":stdout, "stderr":stderr, "truncated":out != stdout || err != stderr,
            "stdoutBytes":snapshot.as_ref().filter(|s| !s.1).map(|s| s.2),
            "dietRef":snapshot.as_ref().map(|s| &s.0), "clamped":snapshot.is_some_and(|s| s.1)
        })
    }

    fn card(&self, finished: bool) -> Value {
        let mut output = self.output.lock();
        let outcome = output.outcome.filter(|_| finished).unwrap_or(RUNNING);
        let mut text = output.streams[0].display(finished);
        let stderr = output.streams[1].display(finished);
        if !text.is_empty() && !text.ends_with('\n') && !stderr.is_empty() {
            text.push('\n');
        }
        text.push_str(&stderr);
        let mut card = json!({
            "id":self.id, "type":"command_execution", "input":self.input,
            "output":text, "status":outcome.status, "startedAt":self.started,
            "completedAt":finished.then(direct::now)
        });
        if let Some(code) = outcome.code {
            card["exitCode"] = json!(code);
        }
        card
    }

    async fn publish(&self, ctx: Weak<ExternalMcpContext>, s: &direct::Session) {
        let mut finished = false;
        loop {
            let Some(context) = ctx.upgrade() else { return };
            if let Err(err) = direct::activity(&context, s, self.card(finished)).await
                && !s.cancel.is_cancelled()
            {
                tracing::warn!(%err, command_id = %self.id, "Direct command activity failed");
            }
            drop(context);
            if finished || s.cancel.is_cancelled() {
                return;
            }
            let next = Instant::now() + UPDATE_INTERVAL;
            tokio::select! {
                biased;
                () = self.exited.cancelled() => finished = true,
                () = async {
                    self.activity_changed.notified().await;
                    sleep_until(next).await;
                } => {}
            }
        }
    }

    async fn capture(&self, mut pipe: impl AsyncRead + Unpin, stderr: bool) -> std::io::Result<()> {
        let mut buf = [0u8; 8192];
        loop {
            let n = pipe.read(&mut buf).await?;
            if n == 0 {
                return Ok(());
            }
            self.output.lock().streams[usize::from(stderr)].append(&buf[..n]);
            self.activity_changed.notify_one();
            self.poll_changed.notify_waiters();
        }
    }

    async fn supervise(&self, mut child: GuardedChild) {
        let (Some(stdout), Some(stderr)) = (child.take_stdout(), child.take_stderr()) else {
            drop(child);
            self.finish(FAILED);
            return;
        };
        let pipes =
            async { tokio::try_join!(self.capture(stdout, false), self.capture(stderr, true)) };
        let wait = wait_child(child, &self.cancel);
        tokio::pin!(pipes, wait);
        let outcome = tokio::select! {
            read = &mut pipes => {
                if read.is_err() {
                    self.cancel.cancel();
                    wait.await;
                    FAILED
                } else {
                    wait.await
                }
            }
            result = &mut wait => {
                // An inherited pipe handle must never prevent shutdown after tree exit.
                match timeout(Duration::from_secs(2), pipes).await {
                    Ok(Ok(_)) => result,
                    _ => FAILED,
                }
            }
        };
        self.finish(outcome);
    }

    fn finish(&self, outcome: Outcome) {
        self.output.lock().outcome = Some(outcome);
        self.exited.cancel();
    }
}

async fn wait_child(mut child: GuardedChild, cancel: &CancellationToken) -> Outcome {
    tokio::select! {
        biased;
        () = cancel.cancelled() => {
            let cleanup = tokio::task::spawn_blocking(move || {
                child.kill_tree_and_wait(Duration::from_secs(3))
            }).await;
            match cleanup {
                Ok(Ok(())) => Outcome { status: "cancelled", code: None },
                _ => FAILED,
            }
        }
        result = child.wait() => match result {
            Ok(status) => Outcome {
                status: if status.success() { "completed" } else { "failed" },
                code: status.code(),
            },
            Err(_) => FAILED,
        }
    }
}

// These are needed by local toolchains but are outside the provider environment.
const SYSTEM_TOOLS: &[&str] = &[
    "SYSTEMDRIVE",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "COMMONPROGRAMFILES",
    "PROGRAMDATA",
    "OS",
    "PROCESSOR_ARCHITECTURE",
    "NUMBER_OF_PROCESSORS",
    "GOPATH",
];

fn inherit(key: &OsStr) -> bool {
    const BASIC: &str = "PATH PATHEXT SYSTEMROOT WINDIR COMSPEC TEMP TMP TMPDIR HOME \
        USERPROFILE HOMEDRIVE HOMEPATH APPDATA LOCALAPPDATA LANG LC_ALL LC_CTYPE TZ \
        SHELL USER USERNAME TERM XDG_CONFIG_HOME XDG_DATA_HOME XDG_CACHE_HOME \
        CARGO_HOME RUSTUP_HOME CARGO_BUILD_JOBS SCCACHE_DIR SCCACHE_CACHE_SIZE RUSTC_WRAPPER";
    let key = key.to_string_lossy().to_ascii_uppercase();
    SYSTEM_TOOLS.contains(&key.as_str()) || BASIC.split_whitespace().any(|k| k == key)
}

fn directory(s: &direct::Session, args: &Value) -> Result<PathBuf, McpError> {
    let path = match args.get("cwd") {
        None => s.root.clone(),
        Some(v) if v == "." || v == "./" => s.root.clone(),
        Some(v) => tools_workspace::workspace_access::edit_path(
            &s.root,
            v.as_str().ok_or_else(|| error("Invalid cwd"))?,
        )?,
    };
    if !path.is_dir() {
        return Err(error("Expected an existing workspace directory"));
    }
    Ok(crate::workspace_roots::strip_verbatim(&path))
}

type Invocation = (PathBuf, Vec<std::ffi::OsString>);

pub(super) fn invocation(command: &str, argv: Option<&Value>) -> Result<Invocation, McpError> {
    if let Some(argv) = argv {
        // Windows launches batch files through cmd.exe even with a separate argv.
        let name = command.trim_end_matches([' ', '.']).to_ascii_lowercase();
        if cfg!(windows) && (name.ends_with(".bat") || name.ends_with(".cmd")) {
            return Err(error("args requires a native executable"));
        }
        let values = Vec::<String>::deserialize(argv)?;
        if values.iter().any(|a| a.contains('\0')) {
            return Err(error("Invalid argument"));
        }
        return Ok((command.into(), values.into_iter().map(Into::into).collect()));
    }
    #[cfg(windows)]
    let shell = (
        PathBuf::from(std::env::var_os("SystemRoot").ok_or_else(direct::denied)?)
            .join("System32")
            .join("cmd.exe"),
        vec!["/d".into(), "/s".into(), "/c".into(), command.into()],
    );
    #[cfg(unix)]
    let shell = (PathBuf::from("/bin/sh"), vec!["-c".into(), command.into()]);
    Ok(shell)
}

fn spawn((program, args): Invocation, cwd: PathBuf) -> Result<GuardedChild, McpError> {
    GuardedChild::spawn(SpawnSpec {
        program,
        args,
        cwd: Some(cwd),
        env_clear: true,
        envs: coop_server_runtime::provider_execution::base_process_environment()
            .into_iter()
            .filter(|(key, _)| inherit(key))
            .chain(
                SYSTEM_TOOLS
                    .iter()
                    .filter_map(|&key| std::env::var_os(key).map(|value| (key.into(), value))),
            )
            .collect(),
        kill_on_parent_death: true,
        hide_window: true,
        extra_pipes: 0,
    })
    .map_err(error)
}

fn start(
    ctx: &Arc<ExternalMcpContext>,
    s: &Arc<direct::Session>,
    invocation: Invocation,
    cwd: PathBuf,
    input: String,
) -> Result<Arc<CommandState>, McpError> {
    {
        let mut commands = s.commands.lock();
        if commands.values().filter(|c| !c.done.is_cancelled()).count() >= MAX_RUNNING {
            return Err(error("Too many running commands"));
        }
        if commands.len() >= MAX_RETAINED {
            let oldest = commands
                .values()
                .filter(|c| c.done.is_cancelled())
                .min_by_key(|c| c.created)
                .ok_or_else(|| error("Command limit reached"))?
                .id
                .clone();
            commands.remove(&oldest);
        }
    }
    let state = Arc::new(CommandState::new(input, s.cancel.child_token()));
    if state.cancel.is_cancelled() {
        return Err(direct::denied());
    }
    let guard = direct::CommandGuard::acquire(&ctx.shell, s)?;
    let mut child = spawn(invocation, cwd)?;
    drop(child.take_stdin());
    s.commands.lock().insert(state.id.clone(), state.clone());
    let job = state.clone();
    let ctx = Arc::downgrade(ctx);
    let s = s.clone();
    tokio::spawn(async move {
        tokio::join!(job.supervise(child), job.publish(ctx, &s));
        drop(guard);
        job.done.cancel();
    });
    Ok(state)
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    diet_ref: String,
    grep: Option<String>,
    start_line: Option<usize>,
    end_line: Option<usize>,
    offset: Option<usize>,
    max_bytes: Option<usize>,
}

fn expand(diet: &OutputDietStore, owner: ThreadId, args: Value) -> ResultValue {
    let p: Page = serde_json::from_value(args)?;
    let caller = ExpandCallerScope::Thread(owner);
    let offset = p.offset.unwrap_or_default();
    let limit = p.max_bytes.unwrap_or(8192).min(24 * 1024);
    let filtered = p.grep.is_some() || p.start_line.is_some() || p.end_line.is_some();
    let read = |pos, bytes| {
        diet.expand_bytes(&p.diet_ref, &caller, pos, bytes, |_| None)
            .map_err(|_| error("Invalid dietRef, offset or maxBytes"))
    };
    let pos = if filtered { 0 } else { offset };
    let mut page = read(pos, if filtered { 32_000 } else { limit })?;
    let mut total = page.total_bytes;
    let mut text = page.text;
    if filtered {
        if p.grep.as_ref().is_some_and(|q| q.len() > 256) {
            return Err(error("grep must be at most 256 bytes"));
        }
        let start = p.start_line.unwrap_or(1);
        let end = p.end_line.unwrap_or(usize::MAX);
        if start == 0 || end < start {
            return Err(error("Invalid line range"));
        }
        while let Some(pos) = page.next_byte_offset {
            page = read(pos, 32_000)?;
            text.push_str(&page.text);
        }
        let re = p
            .grep
            .map(|q| {
                regex::RegexBuilder::new(&q)
                    .case_insensitive(true)
                    .size_limit(1 << 20)
                    .build()
            })
            .transpose()
            .map_err(error)?;
        text = text
            .split_inclusive('\n')
            .take(end)
            .skip(start - 1)
            .filter(|line| {
                re.as_ref()
                    .is_none_or(|r| r.is_match(line.trim_end_matches(['\r', '\n'])))
            })
            .collect();
        total = text.len();
        let end = text.floor_char_boundary(offset.saturating_add(limit));
        text = text
            .get(offset..end)
            .ok_or_else(|| error("Invalid offset"))?
            .to_owned();
    }
    while serde_json::to_vec(&text)?.len() > 28 * 1024 {
        text.truncate(text.floor_char_boundary(text.len() / 2));
    }
    let next = offset + text.len();
    if text.is_empty() && next < total {
        return Err(error("Page too small for next character"));
    }
    Ok(
        json!({"dietRef":page.ref_id,"text":text,"offset":offset,"totalBytes":total,
        "nextOffset":(next < total).then_some(next),"truncated":next < total,"clamped":page.clamped}),
    )
}

pub(super) async fn execute(
    ctx: &Arc<ExternalMcpContext>,
    scope: &McpInvocationScope,
    args: Value,
    expected: Option<&Arc<direct::Session>>,
) -> ResultValue {
    let deadline = Instant::now() + direct::wait_ms(&args);
    let id = args["threadId"].as_str().ok_or_else(direct::denied)?;
    let active = || {
        let current = direct::active(ctx, scope, id)?;
        if expected.is_some_and(|original| !Arc::ptr_eq(original, &current)) {
            return Err(error("Direct session changed, verification not started"));
        }
        Ok(current)
    };
    let s = active()?;
    let owner = ThreadId::new(&s.thread).map_err(|_| direct::denied())?;
    let job = match args["mode"].as_str() {
        Some("run") => {
            let command = args["command"]
                .as_str()
                .filter(|v| !v.trim().is_empty() && v.len() <= 8192 && !v.contains('\0'))
                .ok_or_else(|| error("Invalid command"))?;
            let invocation = invocation(command, args.get("args"))?;
            let cwd = directory(&s, &args)?;
            let input = json!({"command":command,"args":args["args"],"cwd":cwd}).to_string();
            if let Some(pending) = direct::approve(ctx, &s, &args, "command", &input).await? {
                return Ok(pending);
            }
            let _gate = timeout_at(deadline, s.gate.lock())
                .await
                .map_err(|_| error("Direct session busy, command not started"))?;
            if !Arc::ptr_eq(&s, &active()?) {
                return Err(direct::denied());
            }
            start(ctx, &s, invocation, directory(&s, &args)?, input)?
        }
        Some(mode @ ("poll" | "kill")) => {
            let id = args["commandId"]
                .as_str()
                .ok_or_else(|| error("Missing commandId"))?;
            let job = s
                .commands
                .lock()
                .get(id)
                .cloned()
                .ok_or_else(|| error("Unknown commandId"))?;
            if mode == "kill" {
                job.cancel.cancel();
            }
            job
        }
        Some("expand") => {
            let ctx = ctx.clone();
            return tokio::task::spawn_blocking(move || expand(&ctx.diet, owner, args))
                .await
                .map_err(error)?;
        }
        _ => return Err(error("Invalid exec mode")),
    };
    if Instant::now() < deadline && !job.done.is_cancelled() {
        if args["mode"] == "poll" {
            job.wait_for_poll(deadline).await;
        } else {
            let _ = timeout_at(deadline, job.done.cancelled()).await;
        }
    }
    Ok(job.response(&ctx.diet, &owner))
}

// The caller holds the session gate through shutdown and the terminal run commit.
pub(super) async fn shutdown(s: &direct::Session) {
    let jobs: Vec<_> = s.commands.lock().values().cloned().collect();
    for job in &jobs {
        job.cancel.cancel();
    }
    for job in jobs {
        job.done.cancelled().await;
    }
    s.commands.lock().clear();
}

#[cfg(test)]
#[path = "direct_exec_tests.rs"]
mod tests;
