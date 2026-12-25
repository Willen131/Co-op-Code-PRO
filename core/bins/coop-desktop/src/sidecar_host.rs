//! @layer L4
//! @purpose Real CEF sidecar lifecycle backend & crash watcher wired to HotSwapController
//! @invariants Zero polling; uses GuardedChild::wait() for immediate crash detection; zero unwrap/expect
//! @public-surface SidecarCrashNotice, LiveCefSidecarBackend, build_live_hot_swap_controller, resolve_installed_sidecar_binary

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use coop_extension_mgr::{
    BrowserEngineBackend, BrowserEngineKind, EngineSnapshot,
    ExtensionError, HotSwapController,
};
use coop_process_guard::{GuardedChild, SpawnSpec};
use coop_preview_engine::cdp_transport::{CefControl, SurfaceSink};
use parking_lot::Mutex;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidecarCrashNotice {
    pub generation: u64,
    pub exit_code: Option<i32>,
    pub reason: String,
}

/// Discovers an Ed25519-verified installed CEF sidecar executable under `<extensions_dir>`.
/// Unsigned `bundled_fallback` paths are intentionally ignored to enforce strict signature verification.
pub fn resolve_installed_sidecar_binary(
    extensions_dir: &Path,
    _bundled_fallback: Option<&Path>,
) -> Option<PathBuf> {
    coop_extension_mgr::installed_binary(extensions_dir)
}

struct RunningSidecar {
    generation: u64,
    pid: u32,
    control: Option<CefControl>,
    process: SidecarProcess,
    temp: SidecarTemp,
}

// A killed CEF launcher cannot remove its profile. Keep it below a private host-owned directory.
struct SidecarTemp(PathBuf);

impl SidecarTemp {
    fn create() -> Result<Self, ExtensionError> {
        let dir = std::env::temp_dir().join(format!("coop-sidecar-{:032x}", rand::random::<u128>()));
        std::fs::create_dir(&dir).map_err(|err| sidecar_error(&format!("CEF temporary directory: {err}")))?;
        Ok(Self(dir))
    }
}

impl Drop for SidecarTemp {
    fn drop(&mut self) {
        // Windows can retain a file lock briefly even after the last job member has exited.
        let mut result = std::fs::remove_dir_all(&self.0);
        for delay in [10, 30, 100, 250, 500, 1000] {
            if !cfg!(windows) || !matches!(result.as_ref().err().and_then(|e|e.raw_os_error()),Some(32|145)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(delay));
            result = std::fs::remove_dir_all(&self.0);
        }
        if let Err(err) = result && err.kind() != std::io::ErrorKind::NotFound {
            tracing::warn!(%err, "could not remove CEF temporary profile");
        }
    }
}

enum SidecarProcess {
    Direct(Box<GuardedChild>),
    Watched {
        stop: oneshot::Sender<()>,
        watcher: JoinHandle<GuardedChild>,
        runtime: tokio::runtime::Handle,
    },
}

// The existing constructor hands main an opaque controller on the UI thread.
thread_local! {
    static RESIDENT: std::cell::RefCell<(Weak<HotSwapController>, Weak<LiveCefSidecarBackend>)>
        = const { std::cell::RefCell::new((Weak::new(), Weak::new())) };
}

pub(crate) fn resident_backend(controller: Option<&Arc<HotSwapController>>) -> Option<Arc<LiveCefSidecarBackend>> {
    RESIDENT.with_borrow(|(owner, backend)| {
        if Arc::ptr_eq(&owner.upgrade()?, controller?) { backend.upgrade() } else { None }
    })
}

fn sidecar_error(reason: &str) -> ExtensionError {
    ExtensionError::Sidecar { reason: reason.to_owned() }
}

async fn drain(stream: Option<impl tokio::io::AsyncRead + Unpin>) {
    if let Some(mut stream) = stream {
        let _ = tokio::io::copy(&mut stream, &mut tokio::io::sink()).await;
    }
    std::future::pending::<()>().await;
}

pub struct LiveCefSidecarBackend {
    frames: Mutex<Option<SurfaceSink>>,
    cleanup: Mutex<Vec<JoinHandle<()>>>,
    extensions_dir: PathBuf,
    bundled_dir: Option<PathBuf>,
    test_binary: Option<PathBuf>,
    snapshot: Mutex<EngineSnapshot>,
    running: Mutex<Option<RunningSidecar>>,
    closing: std::sync::atomic::AtomicBool,
    generation: AtomicU64,
    crash_tx: Option<mpsc::Sender<SidecarCrashNotice>>,
    runtime: Option<tokio::runtime::Handle>,
    gpu_args_provider: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
}

impl LiveCefSidecarBackend {
    pub fn new(
        extensions_dir: PathBuf,
        bundled_dir: Option<PathBuf>,
        crash_tx: Option<mpsc::Sender<SidecarCrashNotice>>,
        runtime: Option<tokio::runtime::Handle>,
        gpu_args_provider: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    ) -> Self {
        Self {
            frames: Mutex::new(None),
            cleanup: Mutex::default(),
            extensions_dir,
            bundled_dir,
            test_binary: None,
            snapshot: Mutex::default(),
            running: Mutex::new(None),
            closing: std::sync::atomic::AtomicBool::new(false),
            generation: AtomicU64::new(0),
            crash_tx,
            runtime,
            gpu_args_provider,
        }
    }

    #[doc(hidden)]
    pub fn with_test_binary(mut self, path: PathBuf) -> Self {
        self.test_binary = Some(path);
        self
    }

    pub fn active_pid(&self) -> Option<u32> {
        self.running.lock().as_ref().map(|r| r.pid)
    }

    pub fn control(&self) -> Option<CefControl> {
        self.running.lock().as_ref()?.control.clone()
    }

    pub fn is_current(&self, generation: u64) -> bool {
        !self.closing.load(Ordering::Acquire)
            && self.running.lock().as_ref().is_some_and(|r| r.generation == generation)
    }

    pub fn teardown(&self) -> Result<(), ExtensionError> {
        self.closing.store(true, Ordering::Release);
        self.stop()?;
        if let Some(rt) = &self.runtime {
            let pending = std::mem::take(&mut *self.cleanup.lock());
            if !pending.is_empty() && tokio::runtime::Handle::try_current().is_err() {
                rt.block_on(async {
                    for task in pending {
                        let _ = task.await;
                    }
                });
            }
        }
        Ok(())
    }
}

impl BrowserEngineBackend for LiveCefSidecarBackend {
    fn kind(&self) -> BrowserEngineKind {
        BrowserEngineKind::CefSidecar
    }

    fn snapshot(&self) -> Result<EngineSnapshot, ExtensionError> {
        Ok(self.snapshot.lock().clone())
    }

    fn drain(&self) -> Result<(), ExtensionError> {
        Ok(())
    }

    fn start(&self) -> Result<(), ExtensionError> {
        let bin = self
            .test_binary
            .clone()
            .or_else(|| resolve_installed_sidecar_binary(&self.extensions_dir, self.bundled_dir.as_deref()))
            .ok_or_else(|| sidecar_error("CEF sidecar executable is unavailable"))?;
        self.stop()?;
        let mut running = self.running.lock();
        if self.closing.load(Ordering::Acquire) || running.is_some() {
            return Err(sidecar_error("sidecar is stopping or already running"));
        }
        let next_gen = self.generation.fetch_add(1, Ordering::AcqRel).saturating_add(1);
        let mut args = vec![OsString::from("--remote-debugging-pipe")];
        for arg in (self.gpu_args_provider)() {
            args.push(OsString::from(arg));
        }
        let cwd = bin.parent().map(Path::to_path_buf);
        let temp = SidecarTemp::create()?;
        let _entered = self.runtime.as_ref().map(|rt| rt.enter());
        let mut child = GuardedChild::spawn(SpawnSpec {
            program: bin,
            args,
            cwd,
            env_clear: false,
            envs: ["TEMP", "TMP", "TMPDIR"].into_iter()
                .map(|key| (key.into(), temp.0.clone().into_os_string())).collect(),
            kill_on_parent_death: true,
            hide_window: true,
            extra_pipes: 0,
        })
        .map_err(|err| ExtensionError::Sidecar {
            reason: format!("spawn coop-cef-sidecar: {err}"),
        })?;
        let pid = child.pid();
        let mut control = None;
        let process = if let Some(rt) = &self.runtime {
            let (stop, mut stopped) = oneshot::channel();
            let crash_tx = self.crash_tx.clone();
            // GuardedChild::wait closes any stdin still owned by the child wrapper.
            let stdin = child.take_stdin().ok_or_else(||sidecar_error("missing CEF stdin"))?;
            let stdout = child.take_stdout().ok_or_else(||sidecar_error("missing CEF stdout"))?;
            let (pipe,mut io) = CefControl::attach(stdin,stdout,self.frames.lock().clone());
            control=Some(pipe);
            let stderr = child.take_stderr();
            let watcher = rt.spawn(async move {
                tokio::select! {
                    biased;
                    _ = &mut stopped => {
                        io.close_input();
                        let _ = tokio::time::timeout(Duration::from_secs(3),child.wait()).await;
                    }
                    status = child.wait() => {
                        if let Some(tx) = crash_tx {
                            let _ = tx.try_send(SidecarCrashNotice {
                                generation: next_gen,
                                exit_code: status.ok().and_then(|s| s.code()),
                                reason: format!("coop-cef-sidecar pid={pid} exited unexpectedly"),
                            });
                        }
                    }
                    _ = drain(stderr) => {}
                }
                io.close_input();
                let _ = tokio::time::timeout(Duration::from_millis(500),io.drained()).await;
                child
            });
            SidecarProcess::Watched { stop, watcher, runtime: rt.clone() }
        } else {
            SidecarProcess::Direct(Box::new(child))
        };
        *running = Some(RunningSidecar { generation: next_gen, pid, control, process, temp });
        tracing::info!(pid, generation = next_gen, "started CEF sidecar");
        Ok(())
    }

    fn restore(&self, snap: &EngineSnapshot) -> Result<(), ExtensionError> {
        *self.snapshot.lock() = snap.clone();
        Ok(())
    }

    fn stop(&self) -> Result<(), ExtensionError> {
        let Some(running) = self.running.lock().take() else { return Ok(()) };
        let mut child = match running.process {
            SidecarProcess::Direct(child) => *child,
            SidecarProcess::Watched { stop, mut watcher, runtime } => {
                let _ = stop.send(());
                if tokio::runtime::Handle::try_current().is_ok() {
                    watcher.abort();
                    let temp = running.temp;
                    let mut cleanup = self.cleanup.lock();
                    cleanup.retain(|task| !task.is_finished());
                    cleanup.push(runtime.spawn_blocking(move || drop(temp)));
                    return Err(sidecar_error("synchronous sidecar stop requires the desktop thread"));
                }
                runtime.block_on(async {
                    match tokio::time::timeout(Duration::from_secs(4), &mut watcher).await {
                        Ok(Ok(child)) => Ok(child),
                        Ok(Err(_)) => Err(sidecar_error("sidecar watcher failed")),
                        Err(_) => {
                            watcher.abort();
                            let _ = watcher.await;
                            Err(sidecar_error("sidecar watcher timed out"))
                        }
                    }
                })?
            }
        };
        child.kill_tree_and_wait(Duration::from_secs(5))
            .map_err(|err| ExtensionError::Sidecar { reason: err.to_string() })?;
        if let Some(rt) = &self.runtime {
            let mut cleanup = self.cleanup.lock();
            cleanup.retain(|task| !task.is_finished());
            cleanup.push(rt.spawn_blocking(move || drop(running.temp)));
        }
        Ok(())
    }
}

struct SystemWebViewBackend {
    snapshot: Mutex<EngineSnapshot>,
}

pub fn bind_surface_sink(controller: &Arc<HotSwapController>, sink: SurfaceSink) {
    if let Some(backend) = resident_backend(Some(controller)) {
        *backend.frames.lock() = Some(sink);
    }
}

impl BrowserEngineBackend for SystemWebViewBackend {
    fn kind(&self) -> BrowserEngineKind { BrowserEngineKind::SystemWebView }
    fn snapshot(&self) -> Result<EngineSnapshot, ExtensionError> { Ok(self.snapshot.lock().clone()) }
    fn drain(&self) -> Result<(), ExtensionError> { Ok(()) }
    fn start(&self) -> Result<(), ExtensionError> { Ok(()) }
    fn restore(&self, snap: &EngineSnapshot) -> Result<(), ExtensionError> {
        *self.snapshot.lock() = snap.clone();
        Ok(())
    }
    fn stop(&self) -> Result<(), ExtensionError> { Ok(()) }
}

pub fn build_live_hot_swap_controller(
    extensions_dir: PathBuf,
    bundled_dir: Option<PathBuf>,
    crash_tx: Option<mpsc::Sender<SidecarCrashNotice>>,
    runtime: Option<tokio::runtime::Handle>,
    gpu_args_provider: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
) -> Arc<HotSwapController> {
    let sys = Arc::new(SystemWebViewBackend { snapshot: Mutex::default() });
    let cef = Arc::new(LiveCefSidecarBackend::new(
        extensions_dir.clone(),
        bundled_dir,
        crash_tx,
        runtime,
        gpu_args_provider,
    ));
    let controller = Arc::new(HotSwapController::new(extensions_dir, sys, cef.clone()));
    RESIDENT.set((Arc::downgrade(&controller), Arc::downgrade(&cef)));
    controller
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_cef_binary_must_not_activate_an_empty_backend() {
        let dir = std::env::temp_dir().join(format!("no-cef-{:032x}", rand::random::<u128>()));
        let backend = LiveCefSidecarBackend::new(dir, None, None, None, Arc::new(Vec::new));
        assert!(backend.start().is_err());
        assert_eq!(backend.active_pid(), None);
    }

    #[test]
    fn unsigned_bundled_fallback_is_never_executed() -> std::io::Result<()> {
        let root = std::env::temp_dir().join(format!("unsigned-cef-{:032x}", rand::random::<u128>()));
        let ext_dir = root.join("extensions");
        let fallback_dir = root.join("bundled");
        std::fs::create_dir_all(&ext_dir)?;
        std::fs::create_dir_all(&fallback_dir)?;
        let bin_name = if cfg!(windows) { "coop-cef-sidecar.exe" } else { "coop-cef-sidecar" };
        std::fs::write(fallback_dir.join(bin_name), b"unsigned-stub")?;
        assert_eq!(resolve_installed_sidecar_binary(&ext_dir, Some(&fallback_dir)), None);
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }
}
