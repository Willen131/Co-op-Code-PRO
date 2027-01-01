//! Desktop-only local lease. Disconnect leaves providers and PTYs intact.
//! Reconnection, explicit shutdown and quiescent shutdown share one decision loop.
use super::*;
#[cfg(test)]
#[path = "desktop_lease_tests.rs"]
mod tests;
use coop_server_gateway::{auth::constant_time_eq, ws_rpc_shell_store::ShellStore};
use coop_server_runtime::event_sink::BootRecoveryHandle;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::windows::named_pipe::{NamedPipeServer, ServerOptions},
    sync::broadcast::error::RecvError,
    time::{Instant, sleep_until, timeout},
};

const ORPHAN_GRACE: Duration = Duration::from_secs(120);

pub(super) struct Lease {
    pipe: NamedPipeServer,
    key: String,
}

impl Lease {
    pub fn prepare(
        bootstrap: Option<&BootstrapEnvelope>,
        opts: &ServeOptions,
    ) -> Result<Option<Self>, ServerCliError> {
        let Some(key) = bootstrap.and_then(|b| b.desktop_lease.as_ref()) else {
            return Ok(None);
        };
        if opts.mode != ServerCliMode::Desktop
            || key.len() != 64
            || !key.bytes().all(|c| c.is_ascii_hexdigit())
        {
            return Err(ServerCliError::Bootstrap {
                reason: "invalid desktop lease".into(),
            });
        }
        let path = format!(r"\\.\pipe\coop-desktop-lease-{}", std::process::id());
        let pipe = ServerOptions::new()
            .first_pipe_instance(true)
            .reject_remote_clients(true)
            .max_instances(1)
            .create(path)
            .map_err(|source| ServerCliError::Io {
                op: "create desktop lease",
                source,
            })?;
        Ok(Some(Self {
            pipe,
            key: key.clone(),
        }))
    }

    async fn accept(&mut self) {
        loop {
            if let Err(error) = self.pipe.connect().await {
                tracing::error!(%error, "desktop lease unavailable");
                return std::future::pending().await;
            }
            let handshake = async {
                let mut supplied = [0u8; 64];
                self.pipe.read_exact(&mut supplied).await?;
                if !constant_time_eq(self.key.as_bytes(), &supplied) {
                    return Err(io::Error::from(io::ErrorKind::PermissionDenied));
                }
                self.pipe.write_all(b"A").await
            };
            if matches!(timeout(Duration::from_secs(3), handshake).await, Ok(Ok(()))) {
                return;
            }
            let _ = self.pipe.disconnect();
        }
    }

    pub async fn supervise(
        mut self,
        shell: Arc<ShellStore>,
        pool: PtySessionPool,
        clients: watch::Receiver<usize>,
        recovery: BootRecoveryHandle,
    ) {
        let activity = Activity {
            shell,
            pool,
            clients,
            recovery,
        };
        loop {
            tokio::select! {
                biased;
                () = self.accept() => {},
                () = activity.orphaned() => {
                    tracing::info!("desktop host absent and server idle, shutting down");
                    return;
                }
            }
            if serve_host(&mut self.pipe, &activity).await {
                return;
            }
            let _ = self.pipe.disconnect();
        }
    }
}

async fn serve_host(pipe: &mut NamedPipeServer, activity: &Activity) -> bool {
    while let Ok(command) = pipe.read_u8().await {
        match command {
            b'Q' => return true,
            b'S' | b'X' => {
                // S is advisory while the renderer still owns sockets. X runs
                // after teardown and must preserve remaining clients.
                let idle = if command == b'S' {
                    activity.work_finished()
                } else {
                    activity.renderer_disconnected().await
                };
                let state = if idle { b'I' } else { b'B' };
                if pipe.write_u8(state).await.is_err() {
                    break;
                }
                // An idle status check is not consent to stop work that started
                // while the desktop was closing the renderer.
                if command == b'X' && idle {
                    return activity.idle();
                }
            }
            b'U' => return activity.handoff(pipe).await,
            _ => break,
        }
    }
    false
}

struct Activity {
    shell: Arc<ShellStore>,
    pool: PtySessionPool,
    clients: watch::Receiver<usize>,
    recovery: BootRecoveryHandle,
}

impl Activity {
    async fn renderer_disconnected(&self) -> bool {
        if !self.work_finished() {
            return false;
        }
        // WebView2 closes pooled HTTP sockets asynchronously after controller
        // teardown. Stay below the host's two-second pipe deadline. A remaining
        // remote connection, new work or a lost observer always vetoes exit.
        let mut clients = self.clients.clone();
        let drained = matches!(
            timeout(Duration::from_secs(1), clients.wait_for(|n| *n == 0)).await,
            Ok(Ok(_))
        );
        drained && self.idle()
    }

    async fn handoff(&self, pipe: &mut NamedPipeServer) -> bool {
        let mut clients = self.clients.clone();
        clients.borrow_and_update();
        let mut runs = self.shell.event_sink().subscribe_all();
        let Some(terminals) = self.shell.subscribe_terminal_metadata() else {
            return false;
        };
        if !self.idle() || pipe.write_u8(b'D').await.is_err() {
            return false;
        }
        // The adopting desktop drops the pipe after receiving D. A timeout,
        // another command or activity during this exchange cancels the handoff.
        let disconnected = matches!(
            timeout(Duration::from_secs(2), pipe.read_u8()).await,
            Ok(Err(error)) if matches!(error.kind(), io::ErrorKind::BrokenPipe | io::ErrorKind::UnexpectedEof)
        );
        if !disconnected || !self.idle() {
            return false;
        }
        loop {
            match runs.try_recv() {
                Ok(row) if !row.event.event_type.starts_with("run.") => {}
                Err(tokio::sync::broadcast::error::TryRecvError::Empty) => break,
                _ => return false,
            }
        }
        terminals.is_empty() && matches!(clients.has_changed(), Ok(false))
    }

    fn idle(&self) -> bool {
        *self.clients.borrow() == 0 && self.work_finished()
    }

    fn work_finished(&self) -> bool {
        self.recovery.is_completed()
            && self.pool.active_count() == 0
            && !has_active_runs(self.shell.sqlite())
    }

    async fn orphaned(&self) {
        self.recovery.wait_for_sweep().await;
        let mut clients = self.clients.clone();
        let mut runs = self.shell.event_sink().subscribe_all();
        // Subscribe before sampling. The gateway relays natural EOF even when
        // no renderer is watching terminal output.
        let Some(mut terminals) = self.shell.subscribe_terminal_metadata() else {
            tracing::error!("orphan retirement requires terminal metadata");
            return std::future::pending().await;
        };
        loop {
            clients.borrow_and_update();
            let idle = self.idle();
            tokio::select! {
                biased;
                result = clients.changed() => if result.is_err() { return std::future::pending().await; },
                event = terminals.recv() => {
                    // On lag, resample the live pool and restart the grace period.
                    if matches!(event, Err(RecvError::Closed)) {
                        return std::future::pending().await;
                    }
                },
                () = async {
                    loop {
                        match runs.recv().await {
                            Ok(item) if item.event.event_type.starts_with("run.") => break,
                            Err(RecvError::Lagged(_)) => break,
                            Err(RecvError::Closed) => return std::future::pending().await,
                            Ok(_) => {}
                        }
                    }
                } => {},
                () = sleep_until(Instant::now() + ORPHAN_GRACE), if idle => {
                    if self.idle()
                        && terminals.is_empty()
                        && runs.is_empty()
                        && matches!(clients.has_changed(), Ok(false))
                    {
                        return;
                    }
                }
            }
        }
    }
}

fn has_active_runs(sqlite: &SqliteKernel) -> bool {
    // Keep the two partial index predicates intact. An unreadable database
    // cannot authorize unattended shutdown.
    sqlite.read(|db| Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs
         WHERE status IN ('pending','preparing','starting','running','waiting','compacting','releasing','interrupting'))
         OR EXISTS(SELECT 1 FROM orchestration_v2_projection_runs
         WHERE status IN ('queued','preparing','starting','running','waiting') AND status='queued')",
        [], |row| row.get(0),
    )?)).unwrap_or(true)
}
