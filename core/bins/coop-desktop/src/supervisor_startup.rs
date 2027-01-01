//! Per-generation desktop bootstrap, progress-based readiness and HMAC verification.
//! Only the guarded child can renew the heavy-work lease, never past the hard deadline.

use std::io;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use super::BackendChild;
use tokio::io::AsyncWriteExt as _;
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until, timeout_at};

use super::{
    BackendSupervisor, ControlPipeMessage, READINESS_TOTAL_TIMEOUT_SECS, ServerOutputRing,
    ServerStartedInfo, SupervisorError, generate_random_hex,
    io_err, now_unix_secs, probe_http_readiness,
};
#[cfg(not(windows))]
use super::{ServerOwnerLock, ServerRuntimeRecord};
use crate::shutdown::ShutdownCoordinator;

// Slow disks can take minutes per SQLite checkpoint or fsync. Bound both a
// stalled step and an entire takeover that keeps reporting work without finishing.
const HEAVY_IDLE: Duration = Duration::from_secs(READINESS_TOTAL_TIMEOUT_SECS);
const MAX_TAKEOVER: Duration = Duration::from_secs(2 * 60 * 60);
const EXIT_DRAIN_GRACE: Duration = Duration::from_millis(250);

pub(super) struct StartupWindow<'a> {
    progress: Option<super::StartupProgressListener<'a>>,
    pid: u32,
    seq: u64,
    stage: String,
    heavy: bool,
    idle: Duration,
    deadline: Instant,
    hard_limit: Instant,
}

impl StartupWindow<'_> {
    pub(super) fn new(pid: u32, start: Instant, idle: Duration) -> Self {
        Self {
            progress: None, pid, seq: 0, stage: "bootstrap".into(), heavy: false, idle,
            deadline: start + idle.min(MAX_TAKEOVER),
            hard_limit: start + MAX_TAKEOVER,
        }
    }

    pub(super) fn deadline(&self) -> Instant {
        self.deadline
    }

    pub(super) fn hard_limit(&self) -> Instant {
        self.hard_limit
    }

    pub(super) fn observe(&mut self, frame: &ControlPipeMessage, now: Instant) {
        let ControlPipeMessage::StartupProgress { pid, seq, stage, heavy } = frame else { return };
        if *pid != self.pid || *seq <= self.seq || now >= self.deadline || !super::valid_stage(stage) {
            return;
        }
        if *heavy {
            self.deadline = (now + HEAVY_IDLE).min(self.hard_limit());
        } else if self.heavy {
            // Once heavy work ends, immediately restore the short startup budget.
            self.deadline = (now + self.idle.min(MAX_TAKEOVER)).min(self.hard_limit());
        }
        if self.stage != *stage || self.heavy != *heavy {
            if let Some(report) = self.progress {
                report(stage, *heavy);
            }
            tracing::info!(pid, seq, stage, heavy, "server startup phase");
            self.stage.clone_from(stage);
        }
        self.heavy = *heavy;
        self.seq = *seq;
    }

    async fn wait_ready(
        &mut self,
        child: &mut BackendChild,
        mut rx: mpsc::Receiver<ControlPipeMessage>,
    ) -> Result<ControlPipeMessage, SupervisorError> {
        loop {
            tokio::select! {
                biased;
                _ = sleep_until(self.deadline()) => {
                    let reason = if self.deadline == self.hard_limit() {
                        format!("server startup exceeded total limit {MAX_TAKEOVER:?}")
                    } else {
                        let idle = if self.heavy { HEAVY_IDLE } else { self.idle };
                        format!("timed out waiting for ServerReady (startup window {idle:?})")
                    };
                    return Err(SupervisorError::ReadinessFailed { reason });
                }
                message = rx.recv() => match message {
                    Some(frame @ ControlPipeMessage::ServerReady { .. }) => return Ok(frame),
                    Some(frame) => self.observe(&frame, Instant::now()),
                    None => return Err(SupervisorError::ReadinessFailed {
                        reason: "coop-server stdout closed before ServerReady".into(),
                    }),
                },
                status = child.wait() => {
                    status?;
                    // An exited child can still have pending control bytes in the OS pipe.
                    // Record its final phase without accepting a late ServerReady.
                    let drain_until = self.deadline().min(Instant::now() + EXIT_DRAIN_GRACE);
                    while Instant::now() < drain_until
                        && let Ok(Some(frame)) = timeout_at(drain_until, rx.recv()).await
                    {
                        self.observe(&frame, Instant::now());
                    }
                    return Err(SupervisorError::ReadinessFailed {
                        reason: "coop-server exited before ServerReady".into(),
                    });
                }
            }
        }
    }
}

impl BackendSupervisor {
    pub(crate) async fn start_generation(
        &mut self,
        ready_timeout: Duration,
        shutdown: &ShutdownCoordinator,
        progress: Option<super::StartupProgressListener<'_>>,
    ) -> Result<ServerStartedInfo, SupervisorError> {
        self.start_exit_code = None;
        self.output_ring = ServerOutputRing::for_generation(
            &self.bootstrap_secret,
            &self.session_bootstrap_token,
            std::env::var("COOP_EXTERNAL_MCP_TOKEN").ok(),
        );
        self.runtime = tokio::runtime::Handle::try_current().ok();
        #[cfg(windows)]
        let image = {
            if let Some(report) = progress {
                report("image.prepare", false);
            }
            let image = super::daemon::Image::prepare(&self.config).await?;
            if let Some(report) = progress {
                report("daemon.adopt", false);
            }
            image
        };
        #[cfg(windows)]
        if let Some(info) = self.try_adopt(&image, shutdown).await? {
            return Ok(info);
        }
        #[cfg(not(windows))]
        let lock = ServerOwnerLock::acquire(&self.config.state_dir.join("userdata"))?;
        if let Some(report) = progress {
            report("bootstrap", false);
        }
        let now_secs = now_unix_secs();
        let ndjson = self.build_bootstrap_payload(now_secs)?.encode_ndjson()?;
        let spec = self.build_spawn_spec();
        #[cfg(not(windows))]
        let child = shutdown.while_running(|| BackendChild::spawn(spec)).ok_or_else(interrupted)??;
        #[cfg(windows)]
        let (child, ndjson) = shutdown.while_running(|| {
            BackendChild::spawn(spec, image, &ndjson, &self.bootstrap_secret, &self.host_scope)
        }).ok_or_else(interrupted)??;
        let mut window = StartupWindow::new(child.pid(), Instant::now(), ready_timeout);
        #[cfg(not(windows))]
        {
            self.owner_lock = Some(lock);
        }
        window.progress = progress;
        self.child = Some(child);
        let result = self.handshake(&mut window, &ndjson, now_secs, shutdown).await;
        if let Err(err) = result {
            self.collect_exit_output().await;
            let output = self.output_tail();
            let detail = match err {
                SupervisorError::ReadinessFailed { reason } => reason,
                other => other.to_string(),
            };
            let reason = format!(
                "{detail}\nLast startup stage: {} (seq {}, pid {}, exit {:?})\nServer output:\n{}",
                window.stage, window.seq, window.pid, self.start_exit_code,
                if output.is_empty() { "[none]" } else { output.trim_end() },
            );
            return Err(SupervisorError::ReadinessFailed { reason });
        }
        result
    }

    // A child may exit before its final stderr write reaches the reader task.
    // Never wait indefinitely for inherited handles held open by descendants.
    async fn collect_exit_output(&mut self) {
        let deadline = Instant::now() + EXIT_DRAIN_GRACE;
        if let Some(child) = self.child.as_mut()
            && let Ok(Ok(status)) = timeout_at(deadline, child.wait()).await
        {
            self.start_exit_code = status.code();
        }
        for reader in [&mut self.stderr_drainer, &mut self.stdout_drainer] {
            if let Some(task) = reader.as_mut()
                && let Ok(joined) = timeout_at(deadline, task).await
            {
                reader.take();
                if let Err(err) = joined {
                    tracing::warn!(%err, "server output reader failed");
                }
            }
        }
    }

    async fn handshake(
        &mut self,
        window: &mut StartupWindow<'_>,
        ndjson: &str,
        _started_at: u64,
        shutdown: &ShutdownCoordinator,
    ) -> Result<ServerStartedInfo, SupervisorError> {
        let child = self.child.as_mut().ok_or_else(interrupted)?;
        let pid = child.pid();
        if let Some(stderr) = child.take_stderr() {
            self.stderr_drainer = Some(tokio::spawn(self.output_ring.clone().drain(stderr, None)));
        }
        let stdout = child.take_stdout().ok_or(SupervisorError::MissingPipe { pipe: "stdout" })?;
        let (tx, rx) = mpsc::channel(16);
        self.stdout_drainer = Some(tokio::spawn(self.output_ring.clone().drain(stdout, Some(tx))));
        let mut stdin = child.take_stdin().ok_or(SupervisorError::MissingPipe { pipe: "stdin" })?;
        timeout_at(window.deadline(), async {
            stdin.write_all(ndjson.as_bytes()).await?;
            stdin.flush().await
        }).await.map_err(|_| io_err("bootstrap stdin", io::ErrorKind::TimedOut.into()))?
            .map_err(|e| io_err("write bootstrap stdin", e))?;
        drop(stdin);

        let ControlPipeMessage::ServerReady { port, host, environment_id, .. } = window.wait_ready(child, rx).await?
        else {
            return Err(SupervisorError::ReadinessFailed { reason: "invalid readiness frame".into() });
        };
        let bound_port = port.unwrap_or(self.config.port);
        let bound_host = host.unwrap_or_else(|| self.config.host.clone());
        let environment_id = environment_id.unwrap_or_else(|| String::from("env-local"));
        let ip = bound_host.parse::<IpAddr>().map_err(|_| SupervisorError::ReadinessFailed {
            reason: "invalid readiness host".into(),
        })?;
        if !ip.is_loopback() && !self.config.tailscale_serve_enabled {
            return Err(SupervisorError::ReadinessFailed { reason: "non-loopback readiness host".into() });
        }
        let addr = SocketAddr::new(ip, bound_port);
        let challenge = generate_random_hex(16);
        window.stage = "serverReady.hmac".into();
        if let Some(report) = window.progress {
            report(&window.stage, false);
        }
        if !probe_http_readiness(addr, &self.bootstrap_secret, &challenge, Duration::from_secs(5)).await? {
            return Err(SupervisorError::ReadinessFailed {
                reason: format!("HMAC readiness probe failed on {addr}"),
            });
        }

        #[cfg(windows)]
        child.publish(&self.config, &self.host_scope, &self.bootstrap_secret,
            &ServerStartedInfo { pid, host: bound_host.clone(), bound_port, environment_id: environment_id.clone() }, shutdown).await?;
        #[cfg(not(windows))]
        {
            let lock = self.owner_lock.as_ref().ok_or_else(|| io_err("missing owner lock", io::Error::other("not owned")))?;
            shutdown.while_running(|| lock.write_runtime_record(&ServerRuntimeRecord {
                pid,
                port: bound_port,
                host: bound_host.clone(),
                started_at_ms: _started_at.saturating_mul(1_000),
            })).ok_or_else(interrupted)??;
        }
        self.bound_port = Some(bound_port);
        self.environment_id = Some(environment_id.clone());
        self.heartbeat.reset();
        Ok(ServerStartedInfo { pid, host: bound_host, bound_port, environment_id })
    }
}

fn interrupted() -> SupervisorError {
    io_err("backend stopping", io::ErrorKind::Interrupted.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_valid_transitions_reach_the_startup_observer() {
        let reports = parking_lot::Mutex::new(Vec::new());
        let progress = |stage: &str, heavy| reports.lock().push((stage.to_owned(), heavy));
        let now = Instant::now();
        let mut window = StartupWindow::new(99, now, Duration::from_secs(10));
        window.progress = Some(&progress);
        for (pid, seq, stage, heavy) in [
            (100, 1, "sqlite_migration", true),
            (99, 2, "sqlite_snapshot", true),
            (99, 1, "sqlite_migration", true),
            (99, 3, "sqlite_snapshot", true),
            (99, 4, "gateway.bind", false),
        ] {
            window.observe(&ControlPipeMessage::StartupProgress {
                pid, seq, stage: stage.into(), heavy,
            }, now);
        }
        assert_eq!(
            *reports.lock(),
            [("sqlite_snapshot".to_owned(), true), ("gateway.bind".to_owned(), false)]
        );
    }
}
