//! Shared harness for the 11-driver simulation matrix and Effect Schema golden wire export.
#![allow(dead_code)]

pub mod golden_export;
mod mock_bin_core;
mod mock_bin_native;
mod mock_bin_opencode;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use coop_contracts::OrchestrationCommand;
use coop_orchestrator::CommandEnvelope;
use coop_server_runtime::provider_execution::programs::{Program, Programs};
use coop_server_runtime::{CommitCommandResult, EventSink, ProviderExecution, SequencedEvent};
use coop_sqlite::SqliteKernel;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast;

pub type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

#[derive(Clone, Copy, Debug)]
pub struct DriverEntry {
    pub instance: &'static str,
    pub driver: &'static str,
    pub mock_mode: &'static str,
    pub model: &'static str,
}

/// All 11 built-in provider drivers plus an explicit OpenCode v1 instance (`opencode-v1`).
pub const MATRIX_DRIVERS: &[DriverEntry] = &[
    DriverEntry { instance: "codex", driver: "codex", mock_mode: "codex", model: "gpt-5.4" },
    DriverEntry { instance: "claudeAgent", driver: "claudeAgent", mock_mode: "claudeAgent", model: "claude-sonnet-4-6" },
    DriverEntry { instance: "opencode", driver: "opencode", mock_mode: "opencode_v2", model: "openai/gpt-5.4" },
    DriverEntry { instance: "opencode-v1", driver: "opencode", mock_mode: "opencode_v1", model: "openai/gpt-5.4" },
    DriverEntry { instance: "cursor", driver: "cursor", mock_mode: "cursor", model: "sonnet-4.5" },
    DriverEntry { instance: "pi", driver: "pi", mock_mode: "pi", model: "claude-sonnet-4" },
    DriverEntry { instance: "muse", driver: "muse", mock_mode: "muse", model: "muse-1" },
    DriverEntry { instance: "antigravity", driver: "antigravity", mock_mode: "antigravity", model: "gemini-2.5-pro" },
    DriverEntry { instance: "kiro", driver: "kiro", mock_mode: "kiro", model: "claude-sonnet-4" },
    DriverEntry { instance: "grok", driver: "grok", mock_mode: "grok", model: "grok-3" },
    DriverEntry { instance: "fx", driver: "fx", mock_mode: "fx", model: "fx-1" },
    DriverEntry { instance: "acpRegistry", driver: "acpRegistry", mock_mode: "acpRegistry", model: "gemini-2.5-pro" },
];

pub fn sandbox_root() -> PathBuf {
    std::env::temp_dir().join("coop-matrix-qa")
}

pub struct Sandbox(pub PathBuf);
impl Sandbox {
    pub fn new(name: &str) -> TestResult<Self> {
        let dir = sandbox_root().join(format!("{name}-{:016x}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}
impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub struct MockBins {
    pub codex: PathBuf,
    pub claude: PathBuf,
    pub generic: PathBuf,
}

pub fn mock_bins() -> TestResult<&'static MockBins> {
    static BINS: OnceLock<Result<MockBins, String>> = OnceLock::new();
    let res = BINS.get_or_init(|| {
        let source = format!(
            "{}{}{}{}{}",
            mock_bin_core::MOCK_CORE_SRC,
            mock_bin_opencode::MOCK_OPENCODE_V2_SRC,
            mock_bin_opencode::MOCK_OPENCODE_V1_SRC,
            mock_bin_native::MOCK_CURSOR_PI_SRC,
            mock_bin_native::MOCK_MUSE_ACP_SRC,
        ) + mock_bin_core::MOCK_CODEX_CLAUDE_MAIN_SRC;
        let digest = Sha256::digest(source.as_bytes());
        let hash: String = digest[..6].iter().map(|b| format!("{b:02x}")).collect();
        let dir = sandbox_root().join(format!("bin-{hash}"));
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let sfx = std::env::consts::EXE_SUFFIX;
        let codex = dir.join(format!("codex{sfx}"));
        let claude = dir.join(format!("claude{sfx}"));
        let generic = dir.join(format!("mock_driver{sfx}"));
        if !generic.is_file() || !codex.is_file() || !claude.is_file() {
            let src = dir.join("fake_11_drivers.rs");
            std::fs::write(&src, &source).map_err(|e| e.to_string())?;
            let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
            let st = Command::new(rustc)
                .current_dir(&dir)
                .args(["--edition", "2024"])
                .arg(&src)
                .arg("-o")
                .arg(&generic)
                .status()
                .map_err(|e| e.to_string())?;
            if !st.success() {
                return Err(format!("rustc failed building mock binary: {st}"));
            }
            std::fs::copy(&generic, &codex).map_err(|e| e.to_string())?;
            std::fs::copy(&generic, &claude).map_err(|e| e.to_string())?;
        }
        Ok(MockBins { codex, claude, generic })
    });
    res.as_ref().map_err(|msg| msg.clone().into())
}

pub fn start_matrix_service(
    sink: &EventSink,
    sandbox_dir: &Path,
    log: &Path,
    extra: &[(&str, &str)],
) -> TestResult<ProviderExecution> {
    let bins = mock_bins()?;
    let mut programs = Programs::new();
    for entry in MATRIX_DRIVERS {
        let path = match entry.driver {
            "codex" => bins.codex.clone(),
            "claudeAgent" => bins.claude.clone(),
            _ => bins.generic.clone(),
        };
        let mut environment = vec![
            ("COOP_FAKE_DRIVER".into(), entry.mock_mode.into()),
            ("COOP_FAKE_LOG".into(), log.to_string_lossy().into_owned()),
            ("COOP_FAKE_SANDBOX_DIR".into(), sandbox_dir.to_string_lossy().into_owned()),
        ];
        environment.extend(extra.iter().map(|(k, v)| ((*k).into(), (*v).into())));
        let args = if entry.driver == "acpRegistry" { vec!["--acp".into()] } else { vec![] };
        programs.insert(
            entry.instance.into(),
            Program { driver: entry.driver, path, args, auth_method: None, environment },
        );
    }
    Ok(ProviderExecution::start_configured(
        sink.clone(),
        Some(bins.codex.clone()),
        Some(bins.claude.clone()),
        Default::default(),
        None,
        programs,
    )?)
}

pub fn env_cmd(id: &str, tid: &str, ty: &str, fields: Value, sec: u32) -> CommandEnvelope {
    CommandEnvelope {
        command_id: id.into(),
        thread_id: tid.into(),
        command: OrchestrationCommand {
            command_type: ty.into(),
            fields: fields.as_object().cloned().unwrap_or_default(),
        },
        occurred_at: format!("2026-06-01T00:{:02}:{:02}.000Z", sec / 60, sec % 60),
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    }
}

pub fn create_thread(
    sink: &EventSink,
    cid: &str,
    tid: &str,
    inst: &str,
    mode: &str,
    sec: &mut u32,
) -> TestResult<CommitCommandResult> {
    *sec += 1;
    let model = MATRIX_DRIVERS
        .iter()
        .find(|d| d.instance == inst)
        .map_or("gpt-5.4", |d| d.model);
    Ok(sink.decide_and_commit(env_cmd(
        cid,
        tid,
        "thread.create",
        json!({
            "projectId": "p1",
            "title": tid,
            "createdBy": "user",
            "creationSource": "web",
            "providerInstanceId": inst,
            "modelSelection": {"instanceId": inst, "model": model, "options": []},
            "runtimeMode": mode,
            "interactionMode": "default",
            "branch": null,
            "worktreePath": null,
            "activeProviderThreadId": null,
            "lineage": {"parentThreadId": null, "relationshipToParent": null, "rootThreadId": tid},
            "forkedFrom": null,
            "archivedAt": null,
            "settledOverride": null,
            "settledAt": null,
            "lastVisitedAt": null,
            "deletedAt": null
        }),
        *sec,
    ))?)
}

pub fn dispatch_msg(
    sink: &EventSink,
    ids: (&str, &str, &str),
    text: &str,
    sel: (&str, &str),
    attachments: Value,
    sec: &mut u32,
) -> TestResult<CommitCommandResult> {
    *sec += 1;
    Ok(sink.decide_and_commit(env_cmd(
        ids.0,
        ids.1,
        "message.dispatch",
        json!({"messageId":ids.2,"text":text,"attachments":attachments,"modelSelection":{"instanceId":sel.0,"model":sel.1},"dispatchMode":{"type":"start_immediately"}}),
        *sec,
    ))?)
}

pub async fn run_turn(
    rt: (&EventSink, &ProviderExecution, &Path),
    ids: (&str, &str, &str),
    text: &str,
    sel: (&str, &str),
    sec: &mut u32,
) -> TestResult<CommitCommandResult> {
    let commit = dispatch_msg(rt.0, ids, text, sel, json!([]), sec)?;
    rt.1.submit(&commit, rt.2)?;
    rt.1.drain().await?;
    Ok(commit)
}

pub fn run_status(kernel: &SqliteKernel, tid: &str, run_id: &str) -> TestResult<String> {
    Ok(kernel.read(|db| {
        Ok(db.query_row(
            "SELECT status FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2",
            (tid, run_id),
            |r| r.get(0),
        )?)
    })?)
}

pub async fn wait_streaming(rx: &mut broadcast::Receiver<Arc<SequencedEvent>>, tid: &str) -> TestResult {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match rx.recv().await {
                Ok(ev)
                    if ev.event.event_type == "message.updated"
                        && ev.event.base.thread_id == tid
                        && ev.event.payload["streaming"] == true =>
                {
                    return Ok(());
                }
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(e) => return Err(Box::<dyn std::error::Error>::from(e)),
            }
        }
    })
    .await?
}

pub async fn accept_ready_conn(listener: &TcpListener) -> TestResult<(u32, TcpStream)> {
    let (stream, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept()).await??;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line)).await??;
    let pid: u32 = line.trim().parse()?;
    Ok((pid, reader.into_inner()))
}

pub async fn assert_conn_closed_on_reap(mut stream: TcpStream) -> TestResult {
    let mut buf = [0u8; 8];
    match tokio::time::timeout(Duration::from_millis(500), stream.read(&mut buf)).await? {
        Ok(0) => Ok(()),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::BrokenPipe
            ) =>
        {
            Ok(())
        }
        other => Err(format!("expected child keepalive socket closed/reset after reap, got {other:?}").into()),
    }
}
