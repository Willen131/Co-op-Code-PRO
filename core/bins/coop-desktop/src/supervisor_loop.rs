//! Event-driven Tokio supervisor monitor for instant coop-server crash healing & exit/ctrl-c signals
//! Zero polling; uses child.wait() (<10ms crash detection); preserves session bootstrap token across restarts

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::shutdown::ShutdownCoordinator;
use parking_lot::RwLock;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::boot_paths::{DesktopRuntimeState, exchange_desktop_bearer_token};
use crate::native_host::{request_host_quit, signal_ui_wake};
use crate::sidecar_host::SidecarCrashNotice;
use crate::supervisor::{
    BackendSupervisor, RestartDecision, RestartPolicy, STARTUP_IDLE_TIMEOUT, ServerStartedInfo,
};

#[path = "supervisor_heartbeat.rs"]
mod heartbeat;

const STEADY_HEALTH_RESET_SECS: u64 = 15;

#[derive(Debug, Clone)]
pub enum HostSupervisorEvent {
    #[cfg(windows)]
    TrayQuitChecked { idle: bool, pid: u32 },
    BackendRestartScheduled(Duration),
    BackendRestarted(DesktopRuntimeState),
    BackendFatal(String),
    SidecarCrashed(SidecarCrashNotice),
}

pub struct SupervisorHandle {
    #[cfg(windows)]
    pub(crate) tray_quit: Arc<tokio::sync::Notify>,
    pub(crate) shutdown: Arc<ShutdownCoordinator>,
    pub(crate) demand: heartbeat::Demand,
    join: JoinHandle<(BackendSupervisor, Option<String>)>,
    auxiliary: Vec<JoinHandle<()>>,
}

impl Drop for SupervisorHandle {
    fn drop(&mut self) {
        self.join.abort();
        for task in &self.auxiliary {
            task.abort();
        }
    }
}

impl SupervisorHandle {
    pub fn shutdown_blocking(self, rt: &tokio::runtime::Runtime) -> Result<(), String> {
        self.finish_blocking(rt, None)
    }

    pub(crate) fn finish_blocking(
        mut self,
        rt: &tokio::runtime::Runtime,
        confirmed_pid: Option<u32>,
    ) -> Result<(), String> {
        self.shutdown.request_stop();
        for task in &self.auxiliary {
            task.abort();
        }
        rt.block_on(async {
            let mut failure = None;
            for task in self.auxiliary.drain(..) {
                if let Err(err) = task.await
                    && !err.is_cancelled()
                {
                    failure = Some("Supervisor signal task failed".to_owned());
                }
            }
            let joined = tokio::time::timeout(Duration::from_secs(55), &mut self.join).await;
            let (mut backend, fatal) = match joined {
                Ok(Ok(result)) => result,
                Ok(Err(_)) => return Err("Backend monitor failed".into()),
                Err(_) => {
                    self.join.abort();
                    // Losing the monitor is never consent to stop detached work.
                    let _ = (&mut self.join).await;
                    return Err("Backend monitor shutdown timed out".into());
                }
            };
            #[cfg(windows)]
            if fatal.is_none() {
                backend.finish_host(confirmed_pid).await.map_err(|e| e.to_string())?;
            }
            #[cfg(not(windows))]
            let _ = confirmed_pid;
            #[cfg(not(windows))]
            backend.shutdown_async().await.map_err(|e| e.to_string())?;
            fatal.or(failure).map_or(Ok(()), Err)
        })
    }
}

pub fn spawn_supervisor_monitor(
    rt: &tokio::runtime::Runtime,
    supervisor: BackendSupervisor,
    runtime_state: Arc<RwLock<DesktopRuntimeState>>,
    has_gateway_assets: bool,
    exit_after: Option<Duration>,
    sidecar_crash_rx: Option<mpsc::Receiver<SidecarCrashNotice>>,
) -> (mpsc::Receiver<HostSupervisorEvent>, SupervisorHandle) {
    let (ev_tx, ev_rx) = mpsc::channel(64);
    let shutdown = Arc::new(ShutdownCoordinator::default());
    let mut auxiliary = Vec::with_capacity(3);
    if let Some(budget) = exit_after {
        let stop = shutdown.clone();
        auxiliary.push(rt.spawn(async move {
            tokio::time::sleep(budget).await;
            if stop.request_stop() {
                request_host_quit();
            }
        }));
    }
    let stop = shutdown.clone();
    auxiliary.push(rt.spawn(async move {
        while tokio::signal::ctrl_c().await.is_ok() && !stop.is_stopping() {
            request_host_quit();
        }
    }));
    if let Some(mut rx) = sidecar_crash_rx {
        let tx = ev_tx.clone();
        let stop = shutdown.clone();
        auxiliary.push(rt.spawn(async move {
            while let Some(notice) = rx.recv().await {
                if stop.is_stopping()
                    || tx
                        .try_send(HostSupervisorEvent::SidecarCrashed(notice))
                        .is_err()
                {
                    break;
                }
                signal_ui_wake();
            }
        }));
    }
    let demand = heartbeat::Demand::default();
    #[cfg(windows)]
    let tray_quit = Arc::new(tokio::sync::Notify::new());
    let join = rt.spawn(run_supervisor_task(
        supervisor,
        runtime_state,
        has_gateway_assets,
        ev_tx,
        shutdown.clone(),
        demand.clone(),
        #[cfg(windows)]
        tray_quit.clone(),
    ));
    (
        ev_rx,
        SupervisorHandle {
            shutdown,
            join,
            auxiliary,
            demand,
            #[cfg(windows)]
            tray_quit,
        },
    )
}

async fn run_supervisor_task(
    mut supervisor: BackendSupervisor,
    runtime_state: Arc<RwLock<DesktopRuntimeState>>,
    has_gateway_assets: bool,
    ev_tx: mpsc::Sender<HostSupervisorEvent>,
    shutdown: Arc<ShutdownCoordinator>,
    demand: heartbeat::Demand,
    #[cfg(windows)] tray_quit: Arc<tokio::sync::Notify>,
) -> (BackendSupervisor, Option<String>) {
    let mut started_at = Instant::now();
    let mut crash_streak = 0_u32;
    let mut stop_rx = std::pin::pin!(shutdown.stopped());
    let mut fatal = None;
    'monitor: loop {
        let address = {
            let state = runtime_state.read();
            state
                .host
                .parse::<IpAddr>()
                .ok()
                .map(|ip| SocketAddr::new(ip, state.bound_port))
        };
        let health = demand.until_hung(
            supervisor.heartbeat().clone(),
            address,
            supervisor.bootstrap_secret().to_owned(),
        );
        let (mut exit_code, hung) = tokio::select! {
            biased;
            _ = &mut stop_rx => break,
            () = async {
                #[cfg(windows)]
                tray_quit.notified().await;
                #[cfg(not(windows))]
                std::future::pending::<()>().await;
            } => {
                #[cfg(windows)]
                {
                    let pid = runtime_state.read().pid;
                    let idle = supervisor.tray_quit_idle().await;
                    let event = HostSupervisorEvent::TrayQuitChecked { idle, pid };
                    tokio::select! {
                        biased;
                        _ = &mut stop_rx => break,
                        result = ev_tx.send(event) => if result.is_err() { break; },
                    }
                    signal_ui_wake();
                }
                continue;
            }
            code = supervisor.wait_exit() => (code, false),
            () = health => {
                tracing::warn!("coop-server failed consecutive readiness checks");
                (None, true)
            }
        };
        if !hung && started_at.elapsed().as_secs() >= STEADY_HEALTH_RESET_SECS {
            crash_streak = 0;
        }
        let mut last_error = format!(
            "Last startup stage: ready\nServer output:\n{}",
            supervisor.output_tail()
        );
        tracing::warn!(?exit_code, crash_streak, %last_error, "coop-server exited or stopped responding");
        loop {
            let decision = RestartPolicy::classify_exit(exit_code, crash_streak);
            let RestartDecision::RestartAfter(backoff) = decision else {
                fatal = Some(format!(
                    "Local coop-server stopped ({decision:?}, exit_code={exit_code:?}).\n{last_error}"
                ));
                break 'monitor;
            };
            if let Err(err) = supervisor.shutdown_async().await {
                fatal = Some(format!("Backend cleanup failed: {err}\n{last_error}"));
                break 'monitor;
            }
            crash_streak = crash_streak.saturating_add(1);
            let delay = tokio::time::sleep(backoff);
            if shutdown.is_stopping() {
                break 'monitor;
            }
            let _ = ev_tx.try_send(HostSupervisorEvent::BackendRestartScheduled(backoff));
            signal_ui_wake();
            tokio::select! {
                biased;
                _ = &mut stop_rx => break 'monitor,
                _ = delay => {}
            }
            let restarted = tokio::select! {
                biased;
                _ = &mut stop_rx => break 'monitor,
                result = supervisor.start_generation(STARTUP_IDLE_TIMEOUT, &shutdown, None) => result,
            };
            let info = match restarted {
                Ok(info) => info,
                Err(err) => {
                    last_error = err.to_string();
                    exit_code = supervisor.start_exit_code();
                    tracing::warn!(crash_streak, ?exit_code, %err, "coop-server restart failed");
                    continue;
                }
            };
            let token = supervisor.session_bootstrap_token().to_owned();
            let state = tokio::select! {
                biased;
                _ = &mut stop_rx => break 'monitor,
                state = build_restarted_state(token, info, has_gateway_assets) => state,
            };
            // A dropped restart notification leaves the old document bound to
            // a retired port. Reserve before taking the state/shutdown locks.
            let permit = tokio::select! {
                biased;
                _ = &mut stop_rx => break 'monitor,
                result = ev_tx.reserve() => match result {
                    Ok(permit) => permit,
                    Err(_) => break 'monitor,
                },
            };
            let Some(mut current) = runtime_state.try_write_for(Duration::from_millis(100)) else {
                if !shutdown.is_stopping() {
                    fatal = Some("Backend state is still in use after restart".into());
                }
                break 'monitor;
            };
            if shutdown
                .while_running(|| {
                    *current = state.clone();
                    permit.send(HostSupervisorEvent::BackendRestarted(state));
                })
                .is_none()
            {
                break 'monitor;
            }
            started_at = Instant::now();
            signal_ui_wake();
            break;
        }
    }
    if let Some(reason) = &fatal {
        let _ = ev_tx.try_send(HostSupervisorEvent::BackendFatal(reason.clone()));
        shutdown.request_stop();
        signal_ui_wake();
    }
    if fatal.is_none() {
        let port = runtime_state.read().bound_port;
        if let Err(err) = crate::mobile_access_ipc::handle_manage_mobile_access(
            port,
            supervisor.bootstrap_secret(),
            &serde_json::json!({"action":"shutdown"}),
        )
        .await
        {
            tracing::warn!(%err, "desktop access shutdown incomplete");
        }
    }
    (supervisor, fatal)
}

async fn build_restarted_state(
    bootstrap_token: String,
    info: ServerStartedInfo,
    has_gateway_assets: bool,
) -> DesktopRuntimeState {
    let ip = info
        .host
        .parse::<IpAddr>()
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
    let addr = SocketAddr::new(ip, info.bound_port);
    let bearer_token = exchange_desktop_bearer_token(addr, &bootstrap_token, Duration::from_secs(5))
        .await
        .unwrap_or_else(|err| {
            tracing::warn!(%err, "bearer token re-exchange failed after restart; falling back to bootstrap token");
            bootstrap_token.clone()
        });
    let entry_origin = if has_gateway_assets {
        format!("http://{}:{}", info.host, info.bound_port)
    } else {
        crate::tray_window::HostPlatform::current()
            .app_origin()
            .to_owned()
    };
    DesktopRuntimeState::from_started(
        info.pid,
        &info.host,
        info.bound_port,
        info.environment_id,
        bootstrap_token,
        bearer_token,
        entry_origin,
    )
}
