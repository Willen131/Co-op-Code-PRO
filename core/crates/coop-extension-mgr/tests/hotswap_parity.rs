use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use coop_extension_mgr::{
    BrowserEngineBackend, BrowserEngineKind, CookieSnapshot, EngineSnapshot, ExtensionError,
    HotSwapController, HotSwapOutcome, SidecarProcessHandle, SwapPhase, TabSnapshot,
};
use coop_process_guard::SpawnSpec;
use parking_lot::Mutex;

type TestResult = Result<(), Box<dyn std::error::Error>>;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Result<Self, std::io::Error> {
        let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "coop-ext-hotswap-{prefix}-{}-{id}",
            std::process::id()
        ));
        if path.exists() {
            let _ = fs::remove_dir_all(&path);
        }
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct MockEngine {
    kind: BrowserEngineKind,
    snapshot: Mutex<EngineSnapshot>,
    drains: AtomicUsize,
    starts: AtomicUsize,
    stops: AtomicUsize,
    restores: AtomicUsize,
    fail_snapshot: AtomicBool,
    fail_restore: AtomicBool,
}

impl MockEngine {
    fn new(kind: BrowserEngineKind, snapshot: EngineSnapshot) -> Arc<Self> {
        Arc::new(Self {
            kind,
            snapshot: Mutex::new(snapshot),
            drains: AtomicUsize::new(0),
            starts: AtomicUsize::new(0),
            stops: AtomicUsize::new(0),
            restores: AtomicUsize::new(0),
            fail_snapshot: AtomicBool::new(false),
            fail_restore: AtomicBool::new(false),
        })
    }

    fn current_snapshot(&self) -> EngineSnapshot {
        self.snapshot.lock().clone()
    }
}

impl BrowserEngineBackend for MockEngine {
    fn kind(&self) -> BrowserEngineKind {
        self.kind
    }

    fn snapshot(&self) -> Result<EngineSnapshot, ExtensionError> {
        if self.fail_snapshot.load(Ordering::SeqCst) {
            return Err(ExtensionError::Sidecar {
                reason: "sidecar crashed".to_owned(),
            });
        }
        Ok(self.snapshot.lock().clone())
    }

    fn drain(&self) -> Result<(), ExtensionError> {
        self.drains.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn start(&self) -> Result<(), ExtensionError> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn restore(&self, snapshot: &EngineSnapshot) -> Result<(), ExtensionError> {
        if self.fail_restore.load(Ordering::SeqCst) {
            return Err(ExtensionError::Sidecar {
                reason: "restore failed".to_owned(),
            });
        }
        self.restores.fetch_add(1, Ordering::SeqCst);
        *self.snapshot.lock() = snapshot.clone();
        Ok(())
    }

    fn stop(&self) -> Result<(), ExtensionError> {
        self.stops.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

fn sample_snapshot(dirty: bool) -> EngineSnapshot {
    EngineSnapshot {
        active_tab_id: Some("tab-1".to_owned()),
        tabs: vec![TabSnapshot {
            tab_id: "tab-1".to_owned(),
            url: "https://localhost:5173/dashboard".to_owned(),
            title: "Dashboard".to_owned(),
            scroll_x: 12.5,
            scroll_y: 480.0,
            color_scheme: "dark".to_owned(),
            owner: "agent:primary".to_owned(),
            cookies: vec![CookieSnapshot {
                name: "coop_session".to_owned(),
                value: "opaque-token".to_owned(),
                domain: "localhost".to_owned(),
                path: "/".to_owned(),
                secure: true,
                http_only: true,
                same_site: Some("Lax".to_owned()),
                expires_at_unix_s: Some(1_893_456_000),
            }],
            has_unsaved_form_state: dirty,
        }],
    }
}

#[test]
fn hotswap_requires_confirmation_for_dirty_tabs_and_preserves_state_on_force() -> TestResult {
    let tmp = TempDir::new("swap")?;
    let initial = sample_snapshot(true);
    let webview = MockEngine::new(BrowserEngineKind::SystemWebView, initial.clone());
    let cef = MockEngine::new(BrowserEngineKind::CefSidecar, EngineSnapshot::default());
    let controller = HotSwapController::new(tmp.path(), webview.clone(), cef.clone());

    let blocked = controller.swap_to(BrowserEngineKind::CefSidecar, false)?;
    assert_eq!(
        blocked,
        HotSwapOutcome::RequiresUserConfirmation {
            dirty_tab_ids: vec!["tab-1".to_owned()],
        }
    );
    assert_eq!(controller.active_engine(), BrowserEngineKind::SystemWebView);
    assert_eq!(controller.phase(), SwapPhase::Idle);

    let switched = controller.swap_to(BrowserEngineKind::CefSidecar, true)?;
    assert_eq!(
        switched,
        HotSwapOutcome::Switched {
            from: BrowserEngineKind::SystemWebView,
            to: BrowserEngineKind::CefSidecar,
            restored_tabs: 1,
            restored_cookies: 1,
        }
    );
    assert_eq!(controller.active_engine(), BrowserEngineKind::CefSidecar);
    assert_eq!(webview.drains.load(Ordering::SeqCst), 1);
    assert_eq!(cef.starts.load(Ordering::SeqCst), 1);
    assert_eq!(cef.restores.load(Ordering::SeqCst), 1);
    assert_eq!(cef.current_snapshot(), initial);

    let already = controller.swap_to(BrowserEngineKind::CefSidecar, false)?;
    assert_eq!(
        already,
        HotSwapOutcome::AlreadyActive(BrowserEngineKind::CefSidecar)
    );
    Ok(())
}

#[test]
fn hotswap_rolls_back_on_restore_failure_and_self_heals_on_sidecar_crash() -> TestResult {
    let tmp = TempDir::new("self-heal")?;
    let initial = sample_snapshot(false);
    let webview = MockEngine::new(BrowserEngineKind::SystemWebView, initial.clone());
    let cef = MockEngine::new(BrowserEngineKind::CefSidecar, EngineSnapshot::default());
    cef.fail_restore.store(true, Ordering::SeqCst);
    let controller = HotSwapController::new(tmp.path(), webview.clone(), cef.clone());

    let failed = controller.swap_to(BrowserEngineKind::CefSidecar, false);
    assert!(matches!(failed, Err(ExtensionError::HotSwap { .. })));
    assert_eq!(controller.active_engine(), BrowserEngineKind::SystemWebView);
    assert_eq!(controller.phase(), SwapPhase::Idle);

    cef.fail_restore.store(false, Ordering::SeqCst);
    controller.swap_to(BrowserEngineKind::CefSidecar, false)?;
    *webview.snapshot.lock() = EngineSnapshot::default();
    cef.fail_snapshot.store(true, Ordering::SeqCst);
    cef.fail_restore.store(true, Ordering::SeqCst);
    let starts = cef.starts.load(Ordering::SeqCst);

    let healed = controller.handle_sidecar_crash(Some(139), "SIGSEGV")?;
    assert_eq!(cef.starts.load(Ordering::SeqCst), starts + 1);
    assert_eq!(
        healed,
        HotSwapOutcome::SelfHealed {
            crashed_engine: BrowserEngineKind::CefSidecar,
            fallback: BrowserEngineKind::SystemWebView,
            exit_code: Some(139),
            restored_tabs: 1,
            restored_cookies: 1,
        }
    );
    assert_eq!(controller.active_engine(), BrowserEngineKind::SystemWebView);
    assert_eq!(controller.self_heal_count(), 1);
    assert!(
        controller
            .last_crash_reason()
            .is_some_and(|r| r.starts_with("SIGSEGV") && r.contains("restore failed"))
    );
    assert_eq!(webview.current_snapshot(), initial);
    Ok(())
}

#[tokio::test]
async fn zero_residue_uninstall_kills_guarded_sidecar_and_cleans_all_artifacts() -> TestResult {
    let tmp = TempDir::new("uninstall")?;
    let ext_dir = tmp.path().join("extensions");
    let main_dir = ext_dir.join("embedded-browser-cef/versions/1.2.3");
    let cache_dir = ext_dir.join("cache");
    let sibling_staging = ext_dir.join("embedded-browser-cef.staging");
    let sibling_part = cache_dir.join("embedded-browser-cef.tar.zst.part");
    let unrelated = ext_dir.join("other-extension");
    fs::create_dir_all(&main_dir)?;
    fs::create_dir_all(&sibling_staging)?;
    fs::create_dir_all(&cache_dir)?;
    fs::create_dir_all(&unrelated)?;
    fs::write(main_dir.join("cef-sidecar.exe"), b"binary")?;
    fs::write(sibling_part, b"partial")?;
    fs::write(unrelated.join("keep.txt"), b"keep")?;

    let spec = sleeper_spec();
    let sidecar = SidecarProcessHandle::spawn(spec)?;
    assert!(sidecar.pid().is_some());

    let webview = MockEngine::new(BrowserEngineKind::SystemWebView, sample_snapshot(false));
    let cef = MockEngine::new(BrowserEngineKind::CefSidecar, EngineSnapshot::default());
    let controller = HotSwapController::new(&ext_dir, webview, cef);
    controller.attach_sidecar(sidecar);
    controller.swap_to(BrowserEngineKind::CefSidecar, false)?;

    let report = controller.uninstall_zero_residue()?;
    assert!(report.terminated_sidecar);
    assert!(report.remaining_residue.is_empty());
    assert_eq!(report.active_engine, BrowserEngineKind::SystemWebView);
    assert!(!ext_dir.join("embedded-browser-cef").exists());
    assert!(!sibling_staging.exists());
    assert!(!cache_dir.join("embedded-browser-cef.tar.zst.part").exists());
    assert!(unrelated.join("keep.txt").is_file());
    Ok(())
}

#[test]
fn hotswap_does_not_hold_state_mutex_during_old_backend_stop() -> TestResult {
    struct BlockingStopEngine {
        kind: BrowserEngineKind,
        entered_stop: Arc<std::sync::Barrier>,
        release_stop: Arc<std::sync::Barrier>,
    }
    impl BrowserEngineBackend for BlockingStopEngine {
        fn kind(&self) -> BrowserEngineKind { self.kind }
        fn snapshot(&self) -> Result<EngineSnapshot, ExtensionError> { Ok(EngineSnapshot::default()) }
        fn drain(&self) -> Result<(), ExtensionError> { Ok(()) }
        fn start(&self) -> Result<(), ExtensionError> { Ok(()) }
        fn restore(&self, _: &EngineSnapshot) -> Result<(), ExtensionError> { Ok(()) }
        fn stop(&self) -> Result<(), ExtensionError> {
            self.entered_stop.wait();
            self.release_stop.wait();
            Ok(())
        }
    }
    let tmp = TempDir::new("no-lock-stop")?;
    let entered = Arc::new(std::sync::Barrier::new(2));
    let release = Arc::new(std::sync::Barrier::new(2));
    let webview = Arc::new(BlockingStopEngine {
        kind: BrowserEngineKind::SystemWebView,
        entered_stop: Arc::clone(&entered),
        release_stop: Arc::clone(&release),
    });
    let cef = MockEngine::new(BrowserEngineKind::CefSidecar, EngineSnapshot::default());
    let controller = Arc::new(HotSwapController::new(tmp.path(), webview, cef));
    let observer = Arc::clone(&controller);
    let probe = std::thread::spawn(move || {
        entered.wait();
        let observed_phase = observer.phase();
        let observed_engine = observer.active_engine();
        release.wait();
        (observed_phase, observed_engine)
    });
    controller.swap_to(BrowserEngineKind::CefSidecar, true)?;
    let (observed_phase, observed_engine) = probe.join().map_err(|_| "observer panicked")?;
    assert_eq!(observed_phase, SwapPhase::RestoringTabs);
    assert_eq!(observed_engine, BrowserEngineKind::SystemWebView);
    assert_eq!(controller.active_engine(), BrowserEngineKind::CefSidecar);
    assert_eq!(controller.phase(), SwapPhase::Idle);
    Ok(())
}

fn sleeper_spec() -> SpawnSpec {
    #[cfg(windows)]
    let (program, args) = (
        PathBuf::from("cmd.exe"),
        vec![
            OsString::from("/C"),
            OsString::from("ping -n 30 127.0.0.1 >nul"),
        ],
    );
    #[cfg(not(windows))]
    let (program, args) = (PathBuf::from("sleep"), vec![OsString::from("30")]);
    SpawnSpec {
        program,
        args,
        cwd: None,
        env_clear: false,
        envs: Vec::new(),
        kill_on_parent_death: true,
        hide_window: true,
        extra_pipes: 0,
    }
}
