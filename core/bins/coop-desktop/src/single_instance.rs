//! Elect a resident host per home, buffer startup activations, and hand over cleanly during shutdown.
//! Elect before backend startup, reply <5ms while Starting, and retry election during ShuttingDown.

mod platform;

use std::{
    cell::RefCell,
    collections::VecDeque,
    io,
    path::{Path, PathBuf},
    process::ExitCode,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicU8, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    runtime::Runtime,
    sync::{mpsc, oneshot},
    time::timeout,
};

use crate::{
    host_port::LiveDesktopHostPort,
    native_host::NativePlatformWebViewHooks,
    shutdown::ShutdownCoordinator,
    tray_window::{ActivationTrigger, RESTORE_TARGET_BUDGET_MS, TrayWindowController},
};

#[cfg(test)]
const BUDGET: Duration = Duration::from_millis(RESTORE_TARGET_BUDGET_MS);
const PIPE_TIMEOUT: Duration = Duration::from_secs(5);
const TAKEOVER_BUDGET: Duration = Duration::from_secs(5);
const BACKOFF_INITIAL: Duration = Duration::from_millis(25);
const BACKOFF_MAX: Duration = Duration::from_millis(200);
const MAX_FRAME: u64 = 256 * 1024;
const MAX_STARTUP_ACTIVATIONS: usize = 64;

const PHASE_STARTING: u8 = 0;
const PHASE_READY: u8 = 1;
const PHASE_SHUTTING_DOWN: u8 = 2;

#[derive(Debug, thiserror::Error)]
pub enum LaunchError {
    #[error("failed to acquire single-instance OS lock: {0}")]
    LockFailed(#[source] io::Error),
    #[error("failed to bind single-instance activation pipe: {0}")]
    ListenerBindFailed(#[source] io::Error),
    #[error("failed to activate existing running instance: {0}")]
    ActivationFailed(#[source] io::Error),
}

impl LaunchError {
    pub const fn dialog_summary(&self) -> &'static str {
        match self {
            Self::LockFailed(_) => {
                "Failed to create or acquire the single-instance OS lock for this profile directory."
            }
            Self::ListenerBindFailed(_) => {
                "Failed to bind the local single-instance activation pipe."
            }
            Self::ActivationFailed(_) => {
                "Co-op Code is already running, but communicating with the existing window failed or timed out."
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Activation {
    command: String,
    args: Vec<String>,
    cwd: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Reply {
    #[serde(default)]
    pid: u32,
    status: String,
    elapsed_ms: u64,
}

impl Reply {
    fn new(status: &str, elapsed_ms: u64) -> Self {
        Self { pid: std::process::id(), status: status.into(), elapsed_ms }
    }
}

struct Request {
    payload: String,
    response: oneshot::Sender<Reply>,
}

struct PrimaryShared {
    phase: AtomicU8,
    startup_queue: Mutex<VecDeque<(u64, String)>>,
    activation_count: AtomicU64,
    shutdown: Arc<ShutdownCoordinator>,
}

struct PrimaryLockState {
    guard: Option<platform::Guard>,
    listener: Option<tokio::task::JoinHandle<io::Result<()>>>,
    listener_result: Option<Result<io::Result<()>, tokio::task::JoinError>>,
}

fn release_lock_state(lock_state: &RefCell<PrimaryLockState>, rt: &Runtime) {
    let listener = lock_state.borrow_mut().listener.take();
    if let Some(handle) = listener {
        let outcome = rt.block_on(handle);
        lock_state.borrow_mut().listener_result = Some(outcome);
    }
    let guard = lock_state.borrow_mut().guard.take();
    drop(guard);
}

pub struct Primary {
    hidden_through: u64,
    pending: mpsc::Receiver<Request>,
    shared: Arc<PrimaryShared>,
    lock_state: Rc<RefCell<PrimaryLockState>>,
}

impl Drop for Primary {
    fn drop(&mut self) {
        self.begin_shutdown();
    }
}

impl Primary {
    pub fn mark_ready(&self) {
        let _guard = self.shared.startup_queue.lock();
        let _ = self.shared.phase.compare_exchange(
            PHASE_STARTING,
            PHASE_READY,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }

    /// Inspect startup demand without consuming any launch arguments.
    pub fn startup_activation_count(&self) -> u64 {
        self.shared.activation_count.load(Ordering::Acquire)
    }

    pub fn hide_through_activation(&mut self, count: u64) {
        self.hidden_through = count;
    }

    pub fn shutdown_coordinator(&self) -> Arc<ShutdownCoordinator> {
        Arc::clone(&self.shared.shutdown)
    }

    pub fn has_pending_activations(&self) -> bool {
        !self.shared.startup_queue.lock().is_empty() || !self.pending.is_empty()
    }

    pub fn is_lock_held(&self) -> bool {
        self.lock_state.borrow().guard.is_some()
    }

    pub fn begin_shutdown(&mut self) {
        {
            let _guard = self.shared.startup_queue.lock();
            self.shared.phase.store(PHASE_SHUTTING_DOWN, Ordering::Release);
        }
        self.shared.shutdown.request_stop();
        self.pending.close();
        while let Ok(request) = self.pending.try_recv() {
            let _ = request.response.send(Reply::new("shutting_down", 0));
        }
    }

    /// Stops the activation pipe, awaits listener teardown, and releases the OS single-instance
    /// mutex on the owning thread strictly before displaying a blocking modal error dialog.
    pub fn release_before_error_dialog(&mut self, rt: &Runtime) {
        self.begin_shutdown();
        release_lock_state(&self.lock_state, rt);
    }

    pub fn activate_pending(
        &mut self,
        tray: &mut TrayWindowController<NativePlatformWebViewHooks>,
    ) {
        self.activate_pending_with_host(tray, None);
    }

    pub fn activate_pending_with_host(
        &mut self,
        tray: &mut TrayWindowController<NativePlatformWebViewHooks>,
        host_port: Option<&LiveDesktopHostPort>,
    ) {
        let buffered: Vec<_> = {
            let mut q = self.shared.startup_queue.lock();
            let _ = self.shared.phase.compare_exchange(
                PHASE_STARTING,
                PHASE_READY,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            q.drain(..).collect()
        };
        for (id, payload) in buffered {
            if self.shared.shutdown.is_stopping() {
                return;
            }
            route_activation_targets(&payload, host_port);
            if id <= self.hidden_through {
                tray.queue_activation(payload);
                continue;
            }
            if tray
                .restore_from_tray(ActivationTrigger::ActivationPipe(payload))
                .is_ok()
            {
                tray.hooks().activate();
            }
        }
        while let Ok(request) = self.pending.try_recv() {
            if self.shared.shutdown.is_stopping() {
                let _ = request.response.send(Reply::new("shutting_down", 0));
                continue;
            }
            if request.response.is_closed() {
                continue;
            }
            let restore_started = Instant::now();
            route_activation_targets(&request.payload, host_port);
            let result =
                tray.restore_from_tray(ActivationTrigger::ActivationPipe(request.payload));
            let status = match result {
                Ok(_) => {
                    tray.hooks().activate();
                    "ok"
                }
                Err(error) => {
                    tracing::error!(%error, "activation failed");
                    "error"
                }
            };
            let elapsed_ms = restore_started.elapsed().as_millis() as u64;
            tracing::info!(
                status,
                elapsed_ms,
                within_200ms = elapsed_ms < RESTORE_TARGET_BUDGET_MS,
                "desktop activation"
            );
            let _ = request.response.send(Reply::new(status, elapsed_ms));
        }
    }
}

fn route_activation_targets(payload: &str, host_port: Option<&LiveDesktopHostPort>) {
    let Some(port) = host_port else { return };
    let Ok(act) = serde_json::from_str::<Activation>(payload) else {
        return;
    };
    let mut idx = 0;
    while idx < act.args.len() {
        match act.args[idx].as_str() {
            "--open" => {
                if let Some(target) = act.args.get(idx + 1)
                    && let Err(err) = port.queue_startup_target_from(target, Some(&act.cwd))
                {
                    tracing::warn!(%err, target, "failed to queue --open activation target");
                }
                idx += 2;
            }
            "--push-wsl" | "--push-ssh" | "--elf" | "--control-path" | "--webview-bin"
            | "--exit-after-ms" | "--home-dir" | "--server-bin" | "--assets-dir" | "--app-id"
            | "--port" => idx += 2,
            arg if !arg.starts_with('-') => {
                if let Err(err) = port.queue_startup_target_from(arg, Some(&act.cwd)) {
                    tracing::warn!(%err, arg, "failed to queue positional activation target");
                }
                idx += 1;
            }
            _ => idx += 1,
        }
    }
}

async fn read_frame(stream: &mut (impl AsyncRead + Unpin)) -> io::Result<String> {
    let mut line = String::new();
    BufReader::new(stream.take(MAX_FRAME)).read_line(&mut line).await?;
    if !line.ends_with('\n') {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "incomplete activation frame"));
    }
    line.pop();
    Ok(line)
}

async fn write_frame(
    stream: &mut (impl AsyncWrite + Unpin),
    data: &impl Serialize,
) -> io::Result<()> {
    let mut frame = serde_json::to_vec(data)?;
    frame.push(b'\n');
    if frame.len() as u64 > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "activation too large"));
    }
    stream.write_all(&frame).await
}

async fn serve(
    mut stream: impl AsyncRead + AsyncWrite + Unpin,
    tx: mpsc::Sender<Request>,
    shared: Arc<PrimaryShared>,
) -> io::Result<()> {
    let payload = read_frame(&mut stream).await?;
    let activation: Activation = serde_json::from_str(&payload)?;
    if activation.command != "activate" {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "unknown command"));
    }
    let immediate = {
        let mut q = shared.startup_queue.lock();
        let phase = shared.phase.load(Ordering::Acquire);
        if shared.shutdown.is_stopping() || phase == PHASE_SHUTTING_DOWN {
            Some("shutting_down")
        } else if phase == PHASE_STARTING {
            if q.len() >= MAX_STARTUP_ACTIVATIONS {
                q.pop_front();
            }
            let id = shared.activation_count.fetch_add(1, Ordering::Release) + 1;
            q.push_back((id, payload.clone()));
            Some("starting")
        } else {
            None
        }
    };
    if let Some(status) = immediate {
        if status == "starting" {
            #[cfg(windows)]
            crate::tray_icon::startup::activate();
            crate::native_host::signal_ui_wake();
        }
        write_frame(&mut stream, &Reply::new(status, 0)).await?;
        return stream.flush().await;
    }
    let (response, reply) = oneshot::channel();
    tx.try_send(Request { payload, response }).map_err(io::Error::other)?;
    crate::native_host::signal_ui_wake();
    write_frame(&mut stream, &reply.await.map_err(io::Error::other)?).await?;
    stream.flush().await
}

async fn listen(
    mut listener: platform::Listener,
    tx: mpsc::Sender<Request>,
    shared: Arc<PrimaryShared>,
) -> io::Result<()> {
    let mut connections = tokio::task::JoinSet::new();
    let result = loop {
        tokio::select! {
            biased;
            _ = shared.shutdown.stopped() => break Ok(()),
            completed = connections.join_next(), if !connections.is_empty() => {
                if let Some(Err(err)) = completed {
                    tracing::warn!(%err, "activation task failed");
                }
            }
            accepted = listener.accept(), if connections.len() < 32 => {
                let stream = match accepted {
                    Ok(stream) => stream,
                    Err(err) => {
                        tracing::warn!(%err, "activation accept failed");
                        if let Err(err) = listener.recover() {
                            break Err(err);
                        }
                        continue;
                    }
                };
                let tx = tx.clone();
                let sh = Arc::clone(&shared);
                connections.spawn(async move {
                    let _ = timeout(PIPE_TIMEOUT, serve(stream, tx, sh)).await;
                });
            }
        }
    };
    drop(listener);
    if timeout(Duration::from_millis(100), async {
        while connections.join_next().await.is_some() {}
    })
    .await
    .is_err()
    {
        connections.shutdown().await;
    }
    result
}

enum ForwardOutcome {
    Activated(Reply),
    RetryTakeover(io::Error),
    Fatal(io::Error),
}

async fn forward_once(address: &Path, args: &[&str], connect_budget: Duration) -> ForwardOutcome {
    let mut stream = match platform::connect(address, connect_budget).await {
        Ok(s) => s,
        Err(err) => return ForwardOutcome::RetryTakeover(err),
    };
    let cwd = match std::env::current_dir() {
        Ok(d) => d,
        Err(err) => return ForwardOutcome::Fatal(err),
    };
    let req = Activation {
        command: "activate".to_owned(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        cwd,
    };
    if let Err(err) = write_frame(&mut stream, &req).await {
        return ForwardOutcome::RetryTakeover(err);
    }
    let raw = match read_frame(&mut stream).await {
        Ok(f) => f,
        Err(err) => return ForwardOutcome::RetryTakeover(err),
    };
    let reply: Reply = match serde_json::from_str(&raw) {
        Ok(r) => r,
        Err(err) => return ForwardOutcome::Fatal(err.into()),
    };
    match reply.status.as_str() {
        "ok" | "starting" => ForwardOutcome::Activated(reply),
        "shutting_down" => ForwardOutcome::RetryTakeover(io::Error::new(
            io::ErrorKind::WouldBlock,
            "existing Co-op Code instance is still shutting down",
        )),
        other => ForwardOutcome::Fatal(io::Error::other(format!(
            "primary rejected activation (`{other}`)"
        ))),
    }
}

fn next_backoff(current: Duration) -> Duration {
    current.saturating_mul(2).min(BACKOFF_MAX)
}

enum ElectOutcome {
    Elected { guard: platform::Guard, address: PathBuf },
    Forwarded(Reply),
}

fn elect_or_forward(
    home: &Path,
    args: &[&str],
    budget: Duration,
) -> Result<ElectOutcome, LaunchError> {
    let start = Instant::now();
    let mut forward_rt: Option<Runtime> = None;
    let mut backoff = BACKOFF_INITIAL;
    let mut last_err: Option<io::Error> = None;
    loop {
        let (guard, address) = platform::elect(home).map_err(LaunchError::LockFailed)?;
        if let Some(guard) = guard {
            return Ok(ElectOutcome::Elected { guard, address });
        }
        let remaining = budget.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            let err = last_err.unwrap_or_else(|| {
                io::Error::new(io::ErrorKind::TimedOut, "timed out activating primary instance")
            });
            return Err(LaunchError::ActivationFailed(err));
        }
        let attempt_at = Instant::now();
        let rt = match forward_rt.as_ref() {
            Some(rt) => rt,
            None => forward_rt.insert(
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(LaunchError::ActivationFailed)?,
            ),
        };
        let connect_budget = backoff.min(remaining);
        let req_budget = remaining.min(PIPE_TIMEOUT);
        let outcome = rt.block_on(async {
            timeout(req_budget, forward_once(&address, args, connect_budget)).await
        });
        let retry_err = match outcome {
            Ok(ForwardOutcome::Activated(reply)) => return Ok(ElectOutcome::Forwarded(reply)),
            Ok(ForwardOutcome::Fatal(err)) => return Err(LaunchError::ActivationFailed(err)),
            Ok(ForwardOutcome::RetryTakeover(err)) => err,
            Err(_) => io::Error::new(io::ErrorKind::TimedOut, "timed out activating primary instance"),
        };
        last_err = Some(retry_err);
        let remaining_after = budget.saturating_sub(start.elapsed());
        if remaining_after.is_zero() {
            let (guard, address) = platform::elect(home).map_err(LaunchError::LockFailed)?;
            if let Some(guard) = guard {
                return Ok(ElectOutcome::Elected { guard, address });
            }
            let err = last_err.unwrap_or_else(|| {
                io::Error::new(io::ErrorKind::TimedOut, "timed out activating primary instance")
            });
            return Err(LaunchError::ActivationFailed(err));
        }
        let rest = backoff.saturating_sub(attempt_at.elapsed()).min(remaining_after);
        if !rest.is_zero() {
            std::thread::sleep(rest);
        }
        backoff = next_backoff(backoff);
    }
}

pub fn wake_default(home: &Path) -> Option<ExitCode> {
    wake_default_with_budget(home, TAKEOVER_BUDGET)
}

fn wake_default_with_budget(home: &Path, budget: Duration) -> Option<ExitCode> {
    let home = home.canonicalize().ok()?;
    #[cfg(unix)]
    if !home.join(".desktop.lock").exists() {
        return None;
    }
    match elect_or_forward(&home, &[], budget) {
        Ok(ElectOutcome::Elected { guard, .. }) => {
            drop(guard);
            None
        }
        Ok(ElectOutcome::Forwarded(reply)) => {
            if let Ok(line) = serde_json::to_string(&reply) {
                println!("{line}");
            }
            Some(ExitCode::SUCCESS)
        }
        Err(LaunchError::LockFailed(_)) => None,
        Err(_) => Some(ExitCode::FAILURE),
    }
}

pub fn launch(
    home: &Path,
    args: &[&str],
    run: impl FnOnce(Primary, &Runtime) -> ExitCode,
) -> Result<ExitCode, LaunchError> {
    std::fs::create_dir_all(home).map_err(LaunchError::LockFailed)?;
    let home = home.canonicalize().map_err(LaunchError::LockFailed)?;
    let (guard, address) = match elect_or_forward(&home, args, TAKEOVER_BUDGET)? {
        ElectOutcome::Forwarded(reply) => {
            if let Ok(line) = serde_json::to_string(&reply) {
                println!("{line}");
            }
            return Ok(ExitCode::SUCCESS);
        }
        ElectOutcome::Elected { guard, address } => (guard, address),
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(LaunchError::ListenerBindFailed)?;
    let (tx, pending) = mpsc::channel(32);
    let listener = {
        let _entered = runtime.enter();
        platform::Listener::bind(address).map_err(LaunchError::ListenerBindFailed)?
    };
    let shutdown = Arc::new(ShutdownCoordinator::default());
    let shared = Arc::new(PrimaryShared {
        phase: AtomicU8::new(PHASE_STARTING),
        startup_queue: Mutex::new(VecDeque::new()),
        activation_count: AtomicU64::new(0),
        shutdown: Arc::clone(&shutdown),
    });
    let listener_handle = runtime.spawn(listen(listener, tx, Arc::clone(&shared)));
    let lock_state = Rc::new(RefCell::new(PrimaryLockState {
        guard: Some(guard),
        listener: Some(listener_handle),
        listener_result: None,
    }));
    let exit = run(
        Primary { hidden_through: 0, pending, shared: Arc::clone(&shared), lock_state: Rc::clone(&lock_state) },
        &runtime,
    );
    shared.phase.store(PHASE_SHUTTING_DOWN, Ordering::Release);
    shutdown.request_stop();
    release_lock_state(&lock_state, &runtime);
    let result = lock_state.borrow_mut().listener_result.take().unwrap_or(Ok(Ok(())));
    runtime.shutdown_timeout(Duration::from_secs(2));
    result
        .map_err(|e| LaunchError::ListenerBindFailed(io::Error::other(e)))?
        .map_err(LaunchError::ListenerBindFailed)?;
    Ok(exit)
}

#[cfg(test)]
mod tests;
