//! @layer L4
//! @purpose Local coop-server supervisor: server-owner.sqlite lock, fd3..fd7 pipes, HMAC readiness, 15s/3-miss heartbeat & guarded teardown
//! @invariants Single owner per state dir; constant-time HMAC verification; Win32 Job / POSIX group teardown via coop-process-guard; zero unwrap/expect
//! @public-surface HEARTBEAT_INTERVAL_SECS, HEARTBEAT_MAX_CONSECUTIVE_MISSES, EXTRA_PIPE_COUNT, DesktopBackendBootstrap, ControlPipeMessage, ServerRuntimeRecord, ServerOwnerLock, HeartbeatConfig, HeartbeatOutcome, HeartbeatMonitor, RestartDecision, RestartPolicy, SupervisorConfig, BackendSupervisor, SupervisorError

use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use coop_process_guard::{GuardedChild, ProcessGuardError, SpawnSpec};
use coop_server_runtime::SERVER_SIGNING_KEY_BYTES;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader as AsyncBufReader};
use tokio::net::TcpStream;

#[path = "supervisor_policy.rs"]
mod supervisor_policy;
pub use supervisor_policy::*;

pub const HEARTBEAT_INTERVAL_SECS: u64 = 15;
pub const HEARTBEAT_RETRY_SECS: u64 = 5;
pub const HEARTBEAT_TIMEOUT_SECS: u64 = 5;
pub const HEARTBEAT_MAX_CONSECUTIVE_MISSES: u32 = 3;
pub const HEARTBEAT_SLEEP_WAKE_JUMP_SECS: u64 = 15;
pub const READINESS_POLL_INTERVAL_MS: u64 = 100;
pub const READINESS_PER_REQ_TIMEOUT_MS: u64 = 1_000;
pub const READINESS_TOTAL_TIMEOUT_SECS: u64 = 180;
pub const RESTART_INITIAL_BACKOFF_MS: u64 = 500;
pub const RESTART_MAX_BACKOFF_MS: u64 = 10_000;
pub const RESTART_MAX_CRASHES: u32 = 3;
pub const BOOTSTRAP_TOKEN_WINDOW_SECS: u64 = 30;
pub const BOOTSTRAP_SECRET_BYTES: usize = SERVER_SIGNING_KEY_BYTES;
pub const HOST_SCOPE_BYTES: usize = 16;
pub const SERVER_OUTPUT_RING_BYTES: usize = 4_096;

pub const SERVER_OWNER_DB_FILE: &str = "server-owner.sqlite";
pub const SERVER_RUNTIME_JSON_FILE: &str = "server-runtime.json";
pub const DESKTOP_HOST_SCOPE_FILE: &str = "desktop-host-scope";
pub const DESKTOP_HOST_SCOPE_ENV: &str = "COOP_CODE_DESKTOP_HOST_SCOPE";
pub const DESKTOP_READINESS_PROOF_PATH: &str = "/.well-known/coop-code/desktop-readiness";
pub const DESKTOP_READINESS_HMAC_PREFIX: &str = "coop-desktop-readiness:v1:";
pub const WELL_KNOWN_ENVIRONMENT_PATH: &str = "/.well-known/coop/environment";
pub const SERVER_EXIT_CODE_STATE_DIR_OWNED: i32 = 78;
pub const SERVER_EXIT_CODE_MANAGED_POLICY: i32 = 43;

/// Extra pipes `fd3..fd7` allocated via `coop-process-guard` (`COOP_PIPE_0..4`).
pub const EXTRA_PIPE_COUNT: usize = 5;
pub const PIPE_FD3_BOOTSTRAP: usize = 0;
pub const PIPE_FD4_TELEMETRY_TX: usize = 1;
pub const PIPE_FD5_CONTROL_RX: usize = 2;
pub const PIPE_FD6_BROWSER_EVENTS_TX: usize = 3;
pub const PIPE_FD7_BROWSER_COMMANDS_RX: usize = 4;

#[derive(Debug, thiserror::Error)]
pub enum SupervisorError {
    #[error("state directory is already owned by another server instance")]
    AlreadyOwned { owner: Option<ServerRuntimeRecord> },
    #[error("invalid bootstrap or HMAC key material: {reason}")]
    InvalidKey { reason: String },
    #[error("bootstrap pipe `{pipe}` is unavailable")]
    MissingPipe { pipe: &'static str },
    #[error("readiness check failed: {reason}")]
    ReadinessFailed { reason: String },
    #[error("process guard error: {0}")]
    ProcessGuard(#[from] ProcessGuardError),
    #[error("json codec error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("io error during {op}: {source}")]
    Io { op: &'static str, #[source] source: io::Error },
}

fn io_err(op: &'static str, source: io::Error) -> SupervisorError {
    SupervisorError::Io { op, source }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopBackendBootstrap {
    pub mode: String,
    pub no_browser: bool,
    pub port: u16,
    #[serde(default)]
    pub allow_port_fallback: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub static_assets_dir: Option<String>,
    pub coop_home: PathBuf,
    pub host: String,
    pub desktop_bootstrap_token: String,
    pub desktop_bootstrap_secret: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_readiness_secret: Option<String>,
    #[serde(default)]
    pub desktop_mobile_access: bool,
    #[serde(default)]
    pub tailscale_serve_enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tailscale_serve_port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource_monitor_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub otlp_traces_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub otlp_metrics_url: Option<String>,
}

impl DesktopBackendBootstrap {
    pub fn encode_ndjson(&self) -> Result<String, SupervisorError> {
        Ok(format!("{}\n", serde_json::to_string(self)?))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ControlPipeMessage {
    ServerReady {
        #[serde(default)]
        port: Option<u16>,
        #[serde(default)]
        host: Option<String>,
        #[serde(default, rename = "environmentId")]
        environment_id: Option<String>,
        #[serde(default)]
        mode: Option<String>,
    },
    Heartbeat {
        #[serde(default)]
        pid: u32,
        #[serde(default)]
        port: u16,
        #[serde(default)]
        seq: u64,
    },
    Shutdown {
        #[serde(default)]
        pid: u32,
        #[serde(default)]
        reason: String,
    },
    TelemetryControl { enabled: bool },
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerStartedInfo {
    pub pid: u32,
    pub host: String,
    pub bound_port: u16,
    pub environment_id: String,
}

#[derive(Debug, Default, Clone)]
pub struct ServerOutputRing {
    inner: Arc<Mutex<VecDeque<u8>>>,
}

impl ServerOutputRing {
    pub fn push_line(&self, line: &str) {
        let mut guard = self.inner.lock();
        for b in line.as_bytes().iter().copied().chain(std::iter::once(b'\n')) {
            if guard.len() >= SERVER_OUTPUT_RING_BYTES {
                guard.pop_front();
            }
            guard.push_back(b);
        }
    }

    pub fn snapshot(&self) -> String {
        let guard = self.inner.lock();
        let bytes: Vec<u8> = guard.iter().copied().collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

pub fn parse_fd5_control_line(line: &str) -> Result<ControlPipeMessage, SupervisorError> {
    Ok(serde_json::from_str(line.trim())?)
}

pub async fn probe_http_readiness(
    addr: SocketAddr,
    secret_hex: &str,
    challenge: &str,
    timeout: Duration,
) -> Result<bool, SupervisorError> {
    let probe = async {
        let mut stream = TcpStream::connect(addr).await.map_err(|e| io_err("connect readiness socket", e))?;
        let req = format!(
            "GET {DESKTOP_READINESS_PROOF_PATH}?challenge={challenge} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).await.map_err(|e| io_err("write readiness request", e))?;
        let mut buf = Vec::new();
        stream.take(16 * 1024).read_to_end(&mut buf).await.map_err(|e| io_err("read readiness response", e))?;
        let raw = String::from_utf8_lossy(&buf);
        let Some((head, body)) = raw.split_once("\r\n\r\n") else { return Ok(false); };
        if !head.starts_with("HTTP/1.1 200") && !head.starts_with("HTTP/1.0 200") {
            return Ok(false);
        }
        let parsed: serde_json::Value = serde_json::from_str(body.trim())?;
        let Some(proof) = parsed.get("proof").and_then(serde_json::Value::as_str) else { return Ok(false); };
        verify_readiness_hmac(secret_hex, challenge, proof)
    };
    tokio::time::timeout(timeout, probe).await.unwrap_or(Ok(false))
}

#[derive(Debug, Clone)]
pub struct SupervisorConfig {
    pub server_binary: PathBuf,
    pub state_dir: PathBuf,
    pub host: String,
    pub port: u16,
    pub allow_port_fallback: bool,
    pub static_assets_dir: Option<PathBuf>,
    pub desktop_mobile_access: bool,
    pub tailscale_serve_enabled: bool,
    pub tailscale_serve_port: Option<u16>,
    pub heartbeat: HeartbeatConfig,
}

impl SupervisorConfig {
    pub fn localhost_default(server_binary: PathBuf, state_dir: PathBuf, port: u16) -> Self {
        Self {
            server_binary,
            state_dir,
            host: String::from("127.0.0.1"),
            port,
            allow_port_fallback: true,
            static_assets_dir: None,
            desktop_mobile_access: false,
            tailscale_serve_enabled: false,
            tailscale_serve_port: None,
            heartbeat: HeartbeatConfig::default(),
        }
    }
}

pub struct BackendSupervisor {
    config: SupervisorConfig,
    owner_lock: Option<ServerOwnerLock>,
    runtime: Option<tokio::runtime::Handle>,
    child: Option<GuardedChild>,
    fd5_control: Option<BufReader<File>>,
    stdout_drainer: Option<tokio::task::JoinHandle<()>>,
    stderr_drainer: Option<tokio::task::JoinHandle<()>>,
    bootstrap_secret: String,
    session_bootstrap_token: String,
    host_scope: String,
    bound_port: Option<u16>,
    environment_id: Option<String>,
    output_ring: ServerOutputRing,
    heartbeat: HeartbeatMonitor,
}

impl BackendSupervisor {
    pub fn new(config: SupervisorConfig) -> Result<Self, SupervisorError> {
        if !config.tailscale_serve_enabled {
            let valid_loopback = config.host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
            if !valid_loopback {
                return Err(SupervisorError::ReadinessFailed {
                    reason: format!("desktop local supervisor requires loopback host, got `{}`", config.host),
                });
            }
        }
        let host_scope = load_or_create_host_scope(&config.state_dir.join("userdata"))?;
        let heartbeat = HeartbeatMonitor::new(config.heartbeat);
        let bootstrap_secret = generate_bootstrap_secret_hex();
        let session_bootstrap_token = generate_random_hex(32);
        Ok(Self {
            config,
            owner_lock: None,
            runtime: None,
            child: None,
            fd5_control: None,
            stdout_drainer: None,
            stderr_drainer: None,
            bootstrap_secret,
            session_bootstrap_token,
            host_scope,
            bound_port: None,
            environment_id: None,
            output_ring: ServerOutputRing::default(),
            heartbeat,
        })
    }

    pub fn bootstrap_secret(&self) -> &str { &self.bootstrap_secret }
    pub fn session_bootstrap_token(&self) -> &str { &self.session_bootstrap_token }
    pub fn host_scope(&self) -> &str { &self.host_scope }
    pub fn host(&self) -> &str { &self.config.host }
    pub fn bound_port(&self) -> Option<u16> { self.bound_port }
    pub fn environment_id(&self) -> Option<&str> { self.environment_id.as_deref() }
    pub fn output_tail(&self) -> String { self.output_ring.snapshot() }
    pub fn heartbeat(&self) -> &HeartbeatMonitor { &self.heartbeat }
    pub fn heartbeat_mut(&mut self) -> &mut HeartbeatMonitor { &mut self.heartbeat }
    pub fn child_pid(&self) -> Option<u32> { self.child.as_ref().map(GuardedChild::pid) }

    pub fn build_bootstrap_payload(&self, _now_secs: u64) -> Result<DesktopBackendBootstrap, SupervisorError> {
        let port = self.bound_port.unwrap_or(self.config.port);
        Ok(DesktopBackendBootstrap {
            mode: String::from("desktop"),
            no_browser: true,
            port,
            allow_port_fallback: self.config.allow_port_fallback,
            static_assets_dir: self.config.static_assets_dir.as_ref().map(|p| p.to_string_lossy().into_owned()),
            coop_home: self.config.state_dir.clone(),
            host: self.config.host.clone(),
            desktop_bootstrap_token: self.session_bootstrap_token.clone(),
            desktop_bootstrap_secret: self.bootstrap_secret.clone(),
            desktop_readiness_secret: Some(self.bootstrap_secret.clone()),
            desktop_mobile_access: self.config.desktop_mobile_access,
            tailscale_serve_enabled: self.config.tailscale_serve_enabled,
            tailscale_serve_port: self.config.tailscale_serve_port,
            resource_monitor_path: None,
            otlp_traces_url: None,
            otlp_metrics_url: None,
        })
    }

    pub fn build_spawn_spec(&self) -> SpawnSpec {
        let port = self.bound_port.unwrap_or(self.config.port);
        let mut args = vec![
            OsString::from("serve"),
            OsString::from("--mode"),
            OsString::from("desktop"),
            OsString::from("--home-dir"),
            self.config.state_dir.as_os_str().to_os_string(),
            OsString::from("--host"),
            OsString::from(&self.config.host),
            OsString::from("--port"),
            OsString::from(port.to_string()),
            OsString::from("--bootstrap-fd"),
            OsString::from("0"),
        ];
        if self.config.allow_port_fallback {
            args.push(OsString::from("--allow-port-fallback"));
        }
        SpawnSpec {
            program: self.config.server_binary.clone(),
            args,
            cwd: Some(self.config.state_dir.clone()),
            env_clear: false,
            envs: vec![(OsString::from(DESKTOP_HOST_SCOPE_ENV), OsString::from(&self.host_scope))],
            kill_on_parent_death: true,
            hide_window: true,
            extra_pipes: 0,
        }
    }

    /// Spawns `coop-server.exe --bootstrap-fd 0`, writes NDJSON bootstrap to stdin, closes stdin,
    /// awaits `ControlFrame::ServerReady` on stdout, spawns background stdout/stderr drainers,
    /// writes `server-runtime.json` with the real bound port, and verifies HMAC readiness.
    pub async fn start_and_wait_ready(
        &mut self,
        ready_timeout: Duration,
    ) -> Result<ServerStartedInfo, SupervisorError> {
        if self.child.is_some() {
            return Err(io_err("backend already started", io::ErrorKind::AlreadyExists.into()));
        }
        let stop = crate::shutdown::ShutdownCoordinator::default();
        let result = self.start_generation(ready_timeout, &stop).await;
        if result.is_err() {
            self.shutdown_async().await?;
        }
        result
    }

    pub(crate) async fn start_generation(
        &mut self,
        ready_timeout: Duration,
        shutdown: &crate::shutdown::ShutdownCoordinator,
    ) -> Result<ServerStartedInfo, SupervisorError> {
        let lock = ServerOwnerLock::acquire(&self.config.state_dir.join("userdata"))?;
        let now_secs = now_unix_secs();
        let ndjson = self.build_bootstrap_payload(now_secs)?.encode_ndjson()?;
        let spec = self.build_spawn_spec();
        let interrupted = || io_err("backend stopping", io::ErrorKind::Interrupted.into());
        let child = shutdown.while_running(|| GuardedChild::spawn(spec)).ok_or_else(interrupted)??;
        self.runtime = tokio::runtime::Handle::try_current().ok();
        self.owner_lock = Some(lock);
        let child = self.child.insert(child);
        let pid = child.pid();

        if let Some(mut stdin) = child.take_stdin() {
            stdin
                .write_all(ndjson.as_bytes())
                .await
                .map_err(|e| io_err("write bootstrap stdin", e))?;
            stdin
                .flush()
                .await
                .map_err(|e| io_err("flush bootstrap stdin", e))?;
            drop(stdin);
        } else {
            return Err(SupervisorError::MissingPipe { pipe: "stdin" });
        }

        if let Some(stderr) = child.take_stderr() {
            let ring = self.output_ring.clone();
            self.stderr_drainer = Some(tokio::spawn(async move {
                let mut reader = AsyncBufReader::new(stderr).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    ring.push_line(&line);
                    tracing::info!(target: "coop_server::stderr", "{line}");
                }
            }));
        }

        let Some(stdout) = child.take_stdout() else {
            return Err(SupervisorError::MissingPipe { pipe: "stdout" });
        };

        let mut lines = AsyncBufReader::new(stdout).lines();
        let ready_frame = tokio::time::timeout(ready_timeout, async {
            loop {
                tokio::select! {
                    line_res = lines.next_line() => {
                        match line_res {
                            Ok(Some(line)) => {
                                if let Ok(ControlPipeMessage::ServerReady { port, host, environment_id, .. }) = parse_fd5_control_line(&line) {
                                    return Ok((port, host, environment_id));
                                }
                                self.output_ring.push_line(&line);
                                tracing::debug!(target: "coop_server::stdout", "{line}");
                            }
                            Ok(None) => {
                                return Err(SupervisorError::ReadinessFailed {
                                    reason: format!("coop-server stdout closed before ServerReady. Output:\n{}", self.output_ring.snapshot()),
                                });
                            }
                            Err(e) => return Err(io_err("read server stdout", e)),
                        }
                    }
                    exit = child.wait() => {
                        let code = exit.ok().and_then(|s| s.code());
                        return Err(SupervisorError::ReadinessFailed {
                            reason: format!("coop-server exited prematurely (code {code:?}). Output:\n{}", self.output_ring.snapshot()),
                        });
                    }
                }
            }
        })
        .await
        .map_err(|_| SupervisorError::ReadinessFailed {
            reason: format!("timed out waiting for coop-server ServerReady after {ready_timeout:?}"),
        })?;

        let (port_opt, host_opt, env_opt) = ready_frame?;
        let bound_port = port_opt.unwrap_or(self.config.port);
        let bound_host = host_opt.unwrap_or_else(|| self.config.host.clone());
        let environment_id = env_opt.unwrap_or_else(|| String::from("env-local"));

        let ring = self.output_ring.clone();
        self.stdout_drainer = Some(tokio::spawn(async move {
            while let Ok(Some(line)) = lines.next_line().await {
                if let Ok(frame) = parse_fd5_control_line(&line) {
                    tracing::debug!(?frame, "coop-server control frame");
                } else {
                    ring.push_line(&line);
                    tracing::debug!(target: "coop_server::stdout", "{line}");
                }
            }
        }));

        let ip = bound_host.parse::<IpAddr>().unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
        let addr = SocketAddr::new(ip, bound_port);
        let challenge = generate_random_hex(16);
        let ready_ok = probe_http_readiness(addr, &self.bootstrap_secret, &challenge, Duration::from_secs(5))
            .await
            .unwrap_or(false);
        if !ready_ok {
            return Err(SupervisorError::ReadinessFailed {
                reason: format!("HMAC readiness probe failed on {addr}"),
            });
        }

        let lock = self.owner_lock.as_ref().ok_or_else(|| io_err("missing owner lock", io::Error::other("not owned")))?;
        shutdown.while_running(|| lock.write_runtime_record(&ServerRuntimeRecord {
            pid,
            port: bound_port,
            host: bound_host.clone(),
            started_at_ms: now_secs.saturating_mul(1_000),
        })).ok_or_else(interrupted)??;
        self.bound_port = Some(bound_port);
        self.environment_id = Some(environment_id.clone());
        self.heartbeat.reset();
        Ok(ServerStartedInfo { pid, host: bound_host, bound_port, environment_id })
    }

    /// Awaits unexpected child process exit immediately (zero polling latency).
    pub async fn wait_exit(&mut self) -> Option<i32> {
        let child = self.child.as_mut()?;
        match child.wait().await {
            Ok(status) => status.code(),
            Err(err) => {
                tracing::error!(%err, "failed to observe backend exit");
                None
            }
        }
    }

    pub fn try_read_fd5_message(&mut self) -> Result<Option<ControlPipeMessage>, SupervisorError> {
        let Some(reader) = self.fd5_control.as_mut() else { return Ok(None); };
        let mut line = String::new();
        if reader.read_line(&mut line).map_err(|e| io_err("read fd5 control pipe", e))? == 0 {
            return Ok(None);
        }
        Ok(Some(parse_fd5_control_line(&line)?))
    }

    fn take_drainers(&mut self) -> impl Iterator<Item = tokio::task::JoinHandle<()>> + use<> {
        self.fd5_control.take();
        [self.stdout_drainer.take(), self.stderr_drainer.take()].into_iter().flatten()
    }

    pub(crate) async fn shutdown_async(&mut self) -> Result<(), SupervisorError> {
        let mut failure = None;
        for task in self.take_drainers() {
            task.abort();
            if let Err(err) = task.await && !err.is_cancelled() {
                failure = Some(io_err("join backend pipe reader", io::Error::other(err)));
            }
        }
        if let Some(child) = self.child.take() {
            let lock = self.owner_lock.take();
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            tokio::task::spawn_blocking(move || reap_backend(child, lock, deadline))
                .await.map_err(|e| io_err("join backend teardown", io::Error::other(e)))??;
        }
        failure.map_or(Ok(()), Err)
    }

    pub fn shutdown(&mut self) -> Result<(), SupervisorError> {
        if tokio::runtime::Handle::try_current().is_err()
            && let Some(runtime) = self.runtime.take()
        {
            return runtime.block_on(self.shutdown_async());
        }
        for task in self.take_drainers() {
            task.abort();
        }
        if let Some(child) = self.child.take() {
            reap_backend(child, self.owner_lock.take(), std::time::Instant::now() + Duration::from_secs(5))?;
        }
        Ok(())
    }
}

fn reap_backend(
    mut child: GuardedChild,
    lock: Option<ServerOwnerLock>,
    deadline: std::time::Instant,
) -> Result<(), SupervisorError> {
    child.kill_tree_and_wait(deadline.saturating_duration_since(std::time::Instant::now()))?;
    if let Some(lock) = lock {
        lock.clear_if_owned(child.pid())?;
    }
    Ok(())
}

impl Drop for BackendSupervisor {
    fn drop(&mut self) {
        for task in self.take_drainers() {
            task.abort();
        }
        // GuardedChild's non-blocking fallback must run before releasing the database.
        drop(self.child.take());
    }
}

fn now_unix_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[cfg(test)]
#[path = "supervisor_tests.rs"]
mod tests;
