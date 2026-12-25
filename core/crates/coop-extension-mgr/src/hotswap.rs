//! Zero-restart browser engine hot-swap state machine, sidecar crash self-heal, and zero-residue uninstall.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use coop_process_guard::{GuardedChild, SpawnSpec};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::policy::{
    InstallPolicy, enforce_install_policy, validate_installed_extension_manifest,
    validate_installed_extension_manifest_with_verifier,
};
use crate::trash_cleanup::{
    TRASH_PREFIX, atomic_trash_and_remove_dir, remove_path_with_backoff, sweep_leftover_trash,
};
use crate::verify::{EMBEDDED_BROWSER_CEF_ID, ManifestVerifier, SignedExtensionManifest};
use crate::{ExtensionError, io_err};

pub const DEFAULT_SIDECAR_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BrowserEngineKind {
    SystemWebView,
    CefSidecar,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CookieSnapshot {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: Option<String>,
    pub expires_at_unix_s: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TabSnapshot {
    pub tab_id: String,
    pub url: String,
    pub title: String,
    pub scroll_x: f64,
    pub scroll_y: f64,
    pub color_scheme: String,
    pub owner: String,
    pub cookies: Vec<CookieSnapshot>,
    pub has_unsaved_form_state: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EngineSnapshot {
    pub tabs: Vec<TabSnapshot>,
    pub active_tab_id: Option<String>,
}

impl EngineSnapshot {
    pub fn cookie_count(&self) -> usize {
        self.tabs.iter().map(|t| t.cookies.len()).sum()
    }

    pub fn dirty_tab_ids(&self) -> Vec<String> {
        self.tabs
            .iter()
            .filter(|t| t.has_unsaved_form_state)
            .map(|t| t.tab_id.clone())
            .collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwapPhase {
    Idle,
    CheckingDirtyTabs,
    Snapshotting,
    DrainingOldEngine,
    SwitchingEngine,
    RestoringTabs,
    SelfHealing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HotSwapOutcome {
    AlreadyActive(BrowserEngineKind),
    RequiresUserConfirmation {
        dirty_tab_ids: Vec<String>,
    },
    Switched {
        from: BrowserEngineKind,
        to: BrowserEngineKind,
        restored_tabs: usize,
        restored_cookies: usize,
    },
    SelfHealed {
        crashed_engine: BrowserEngineKind,
        fallback: BrowserEngineKind,
        exit_code: Option<i32>,
        restored_tabs: usize,
        restored_cookies: usize,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UninstallReport {
    pub extension_id: String,
    pub terminated_sidecar: bool,
    pub removed_paths: Vec<PathBuf>,
    pub remaining_residue: Vec<PathBuf>,
    pub active_engine: BrowserEngineKind,
}

/// Engine backend abstraction implemented by SystemWebView and CEF sidecar controllers.
pub trait BrowserEngineBackend: Send + Sync {
    fn kind(&self) -> BrowserEngineKind;
    fn snapshot(&self) -> Result<EngineSnapshot, ExtensionError>;
    fn drain(&self) -> Result<(), ExtensionError>;
    fn start(&self) -> Result<(), ExtensionError>;
    fn restore(&self, snapshot: &EngineSnapshot) -> Result<(), ExtensionError>;
    fn stop(&self) -> Result<(), ExtensionError>;
}

/// Managed CEF sidecar subprocess bound to `coop-process-guard`.
pub struct SidecarProcessHandle {
    child: Mutex<Option<GuardedChild>>,
}

impl SidecarProcessHandle {
    pub fn spawn(spec: SpawnSpec) -> Result<Self, ExtensionError> {
        let child = GuardedChild::spawn(spec).map_err(|err| ExtensionError::Sidecar {
            reason: format!("failed to spawn guarded sidecar: {err}"),
        })?;
        Ok(Self {
            child: Mutex::new(Some(child)),
        })
    }

    pub fn from_guarded_child(child: GuardedChild) -> Self {
        Self {
            child: Mutex::new(Some(child)),
        }
    }

    pub fn pid(&self) -> Option<u32> {
        self.child.lock().as_ref().map(GuardedChild::pid)
    }

    pub fn is_attached(&self) -> bool {
        self.child.lock().is_some()
    }

    /// Terminates the sidecar process tree via `coop-process-guard` and waits for full drain.
    pub fn terminate(&self) -> Result<bool, ExtensionError> {
        self.terminate_and_wait(DEFAULT_SIDECAR_DRAIN_TIMEOUT)
    }

    /// Terminates the sidecar process tree, waits up to `timeout` for all descendants to exit,
    /// and drops all OS handles before returning.
    pub fn terminate_and_wait(&self, timeout: Duration) -> Result<bool, ExtensionError> {
        let Some(mut child) = self.child.lock().take() else {
            return Ok(false);
        };
        let result = child.kill_tree_and_wait(timeout);
        drop(child);
        result.map_err(|err| ExtensionError::Sidecar {
            reason: format!("failed to terminate and drain guarded sidecar tree: {err}"),
        })?;
        Ok(true)
    }
}

struct HotSwapState {
    active_engine: BrowserEngineKind,
    phase: SwapPhase,
    last_snapshot: Option<EngineSnapshot>,
    sidecar: Option<SidecarProcessHandle>,
    self_heal_count: u64,
    respawn_available: bool,
    last_crash_reason: Option<String>,
}

/// Coordinates zero-restart hot-swap, crash self-healing, and zero-residue uninstall.
pub struct HotSwapController {
    state: Mutex<HotSwapState>,
    system_webview: Arc<dyn BrowserEngineBackend>,
    cef_sidecar: Arc<dyn BrowserEngineBackend>,
    extensions_dir: PathBuf,
    extension_id: String,
    install_policy: InstallPolicy,
    verifier: Option<ManifestVerifier>,
}

struct PhaseResetGuard<'a> {
    state: &'a Mutex<HotSwapState>,
    armed: bool,
}

impl<'a> PhaseResetGuard<'a> {
    fn new(state: &'a Mutex<HotSwapState>) -> Self {
        Self { state, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PhaseResetGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.state.lock().phase = SwapPhase::Idle;
        }
    }
}

impl HotSwapController {
    pub fn new(
        extensions_dir: impl Into<PathBuf>,
        system_webview: Arc<dyn BrowserEngineBackend>,
        cef_sidecar: Arc<dyn BrowserEngineBackend>,
    ) -> Self {
        let extensions_dir = extensions_dir.into();
        let _ = sweep_leftover_trash(&extensions_dir);
        Self {
            state: Mutex::new(HotSwapState {
                active_engine: BrowserEngineKind::SystemWebView,
                phase: SwapPhase::Idle,
                last_snapshot: None,
                sidecar: None,
                self_heal_count: 0,
                respawn_available: false,
                last_crash_reason: None,
            }),
            system_webview,
            cef_sidecar,
            extensions_dir,
            extension_id: EMBEDDED_BROWSER_CEF_ID.to_owned(),
            install_policy: InstallPolicy::default(),
            verifier: None,
        }
    }

    pub fn with_extension_id(mut self, id: impl Into<String>) -> Self {
        self.extension_id = id.into();
        self
    }

    pub fn with_install_policy(mut self, policy: InstallPolicy) -> Self {
        self.install_policy = policy;
        self
    }

    pub fn with_manifest_verifier(mut self, verifier: ManifestVerifier) -> Self {
        self.verifier = Some(verifier);
        self
    }

    pub(super) fn validate_installed_manifest(&self) -> Result<(), ExtensionError> {
        if let Some(ref verifier) = self.verifier {
            validate_installed_extension_manifest_with_verifier(
                &self.extensions_dir,
                &self.extension_id,
                &self.install_policy,
                verifier,
            )
        } else {
            validate_installed_extension_manifest(
                &self.extensions_dir,
                &self.extension_id,
                &self.install_policy,
            )
        }
    }

    pub fn validate_candidate_manifest(
        &self,
        manifest: &SignedExtensionManifest,
    ) -> Result<(), ExtensionError> {
        enforce_install_policy(manifest, Some(&self.extensions_dir), &self.install_policy)
    }

    pub fn active_engine(&self) -> BrowserEngineKind {
        self.state.lock().active_engine
    }

    pub fn phase(&self) -> SwapPhase {
        self.state.lock().phase
    }

    pub fn self_heal_count(&self) -> u64 {
        self.state.lock().self_heal_count
    }

    pub fn last_crash_reason(&self) -> Option<String> {
        self.state.lock().last_crash_reason.clone()
    }

    pub fn last_snapshot(&self) -> Option<EngineSnapshot> {
        self.state.lock().last_snapshot.clone()
    }

    pub fn attach_sidecar(&self, handle: SidecarProcessHandle) {
        self.state.lock().sidecar = Some(handle);
    }

    fn backend(&self, kind: BrowserEngineKind) -> &Arc<dyn BrowserEngineBackend> {
        match kind {
            BrowserEngineKind::SystemWebView => &self.system_webview,
            BrowserEngineKind::CefSidecar => &self.cef_sidecar,
        }
    }
}

impl HotSwapController {
    /// Atomically swaps between `SystemWebView` and `CefSidecar` without restarting the host.
    /// Never holds `self.state` mutex across subprocess start/stop/drain/cleanup work.
    pub fn swap_to(
        &self,
        target: BrowserEngineKind,
        force: bool,
    ) -> Result<HotSwapOutcome, ExtensionError> {
        let from = {
            let mut guard = self.state.lock();
            if guard.phase == SwapPhase::SelfHealing {
                return Err(ExtensionError::InvalidState {
                    reason: "sidecar recovery in progress".into(),
                });
            }
            if guard.phase != SwapPhase::Idle {
                return Err(ExtensionError::InvalidState {
                    reason: "engine swap already in progress".into(),
                });
            }
            let from = guard.active_engine;
            if from == target {
                return Ok(HotSwapOutcome::AlreadyActive(target));
            }
            guard.phase = SwapPhase::CheckingDirtyTabs;
            from
        };
        let mut phase_guard = PhaseResetGuard::new(&self.state);
        if target == BrowserEngineKind::CefSidecar {
            self.validate_installed_manifest()?;
        }

        let old_backend = self.backend(from);
        let new_backend = self.backend(target);
        let snapshot = old_backend.snapshot()?;
        let dirty_tab_ids = snapshot.dirty_tab_ids();
        if !dirty_tab_ids.is_empty() && !force {
            return Ok(HotSwapOutcome::RequiresUserConfirmation { dirty_tab_ids });
        }
        {
            let mut guard = self.state.lock();
            guard.phase = SwapPhase::Snapshotting;
            guard.last_snapshot = Some(snapshot.clone());
            guard.phase = SwapPhase::DrainingOldEngine;
        }
        old_backend.drain()?;

        self.state.lock().phase = SwapPhase::SwitchingEngine;
        if let Err(err) = new_backend.start() {
            let _ = old_backend.start();
            let _ = old_backend.restore(&snapshot);
            return Err(ExtensionError::HotSwap {
                reason: format!("failed to start {target:?}: {err}"),
            });
        }

        self.state.lock().phase = SwapPhase::RestoringTabs;
        if let Err(err) = new_backend.restore(&snapshot) {
            let _ = new_backend.stop();
            let _ = old_backend.start();
            let _ = old_backend.restore(&snapshot);
            return Err(ExtensionError::HotSwap {
                reason: format!("failed to restore snapshot on {target:?}: {err}"),
            });
        }

        let _ = old_backend.stop();
        let restored_tabs = snapshot.tabs.len();
        let restored_cookies = snapshot.cookie_count();
        let stale_sidecar = {
            let mut guard = self.state.lock();
            guard.active_engine = target;
            guard.respawn_available = target == BrowserEngineKind::CefSidecar;
            guard.phase = SwapPhase::Idle;
            if from == BrowserEngineKind::CefSidecar {
                guard.sidecar.take()
            } else {
                None
            }
        };
        phase_guard.disarm();
        if let Some(sidecar) = stale_sidecar {
            sidecar.terminate()?;
        }
        Ok(HotSwapOutcome::Switched {
            from,
            to: target,
            restored_tabs,
            restored_cookies,
        })
    }

    /// Attempt one CEF restart per explicit activation, then use the system engine.
    pub fn handle_sidecar_crash(
        &self,
        exit_code: Option<i32>,
        reason: impl Into<String>,
    ) -> Result<HotSwapOutcome, ExtensionError> {
        self.recover_sidecar(exit_code, reason.into(), true)
    }
}

mod recovery;

impl HotSwapController {
    /// Terminates the sidecar via `coop-process-guard`, removes extension + staging/cache files,
    /// and verifies zero leftover files remain on disk.
    pub fn uninstall_zero_residue(&self) -> Result<UninstallReport, ExtensionError> {
        let had_attached_sidecar = self
            .state
            .lock()
            .sidecar
            .as_ref()
            .is_some_and(SidecarProcessHandle::is_attached);
        if self.active_engine() == BrowserEngineKind::CefSidecar
            && self.swap_to(BrowserEngineKind::SystemWebView, true).is_err()
        {
            self.recover_sidecar(None, "uninstall forced fallback".into(), false)?;
        }

        let sidecar = self.state.lock().sidecar.take();
        let post_terminated = match sidecar {
            Some(sidecar) => sidecar.terminate()?,
            None => false,
        };
        let terminated_sidecar =
            post_terminated || (had_attached_sidecar && self.state.lock().sidecar.is_none());
        let _ = self.cef_sidecar.stop();

        let mut removed_paths = Vec::new();
        let mut removed_paths_main = Vec::new();
        remove_extension_artifacts(&self.extensions_dir, &self.extension_id, &mut removed_paths_main)?;
        removed_paths.extend(removed_paths_main);
        removed_paths.extend(sweep_leftover_trash(&self.extensions_dir)?);

        let cache_root = self.extensions_dir.join("cache");
        if cache_root.is_dir() {
            remove_matching_entries(&cache_root, &self.extension_id, &mut removed_paths)?;
        }

        let mut remaining_residue = Vec::new();
        collect_residue(&self.extensions_dir, &self.extension_id, &mut remaining_residue)?;
        if cache_root.is_dir() {
            collect_residue(&cache_root, &self.extension_id, &mut remaining_residue)?;
        }

        if !remaining_residue.is_empty() {
            return Err(ExtensionError::UninstallResidue {
                id: self.extension_id.clone(),
                paths: remaining_residue,
            });
        }

        Ok(UninstallReport {
            extension_id: self.extension_id.clone(),
            terminated_sidecar,
            removed_paths,
            remaining_residue,
            active_engine: self.active_engine(),
        })
    }
}

fn remove_extension_artifacts(
    extensions_dir: &Path,
    extension_id: &str,
    removed: &mut Vec<PathBuf>,
) -> Result<(), ExtensionError> {
    if !extensions_dir.exists() {
        return Ok(());
    }
    let main_dir = extensions_dir.join(extension_id);
    if atomic_trash_and_remove_dir(&main_dir, extension_id)?.is_some() {
        removed.push(main_dir);
    }
    remove_matching_entries(extensions_dir, extension_id, removed)
}

fn remove_matching_entries(
    dir: &Path,
    extension_id: &str,
    removed: &mut Vec<PathBuf>,
) -> Result<(), ExtensionError> {
    let entries = fs::read_dir(dir).map_err(|err| io_err(dir, err))?;
    for entry_res in entries {
        let entry = entry_res.map_err(|err| io_err(dir, err))?;
        let path = entry.path();
        let name = entry.file_name();
        if matches_extension_artifact(&name.to_string_lossy(), extension_id) {
            remove_path_with_backoff(&path)?;
            removed.push(path);
        }
    }
    Ok(())
}

fn collect_residue(
    dir: &Path,
    extension_id: &str,
    residue: &mut Vec<PathBuf>,
) -> Result<(), ExtensionError> {
    if !dir.exists() {
        return Ok(());
    }
    let entries = fs::read_dir(dir).map_err(|err| io_err(dir, err))?;
    for entry_res in entries {
        let entry = entry_res.map_err(|err| io_err(dir, err))?;
        let name = entry.file_name();
        if matches_extension_artifact(&name.to_string_lossy(), extension_id) {
            residue.push(entry.path());
        }
    }
    Ok(())
}

fn matches_extension_artifact(file_name: &str, extension_id: &str) -> bool {
    file_name == extension_id
        || file_name
            .strip_prefix(extension_id)
            .is_some_and(|rest| rest.starts_with('.') || rest.starts_with('-') || rest.starts_with('_'))
        || file_name
            .strip_prefix(TRASH_PREFIX)
            .and_then(|rest| rest.strip_prefix(extension_id))
            .is_some_and(|rest| rest.starts_with('-'))
}

#[cfg(test)]
#[test]
fn late_crash_leaves_active_system_webview_untouched() -> Result<(), ExtensionError> {
    struct InactiveCallbackGuard(BrowserEngineKind);
    impl BrowserEngineBackend for InactiveCallbackGuard {
        fn kind(&self) -> BrowserEngineKind {
            self.0
        }
        fn snapshot(&self) -> Result<EngineSnapshot, ExtensionError> {
            panic!("stale crash attempted to snapshot an inactive sidecar")
        }
        fn drain(&self) -> Result<(), ExtensionError> {
            panic!("unexpected drain")
        }
        fn start(&self) -> Result<(), ExtensionError> {
            panic!("unexpected restart")
        }
        fn restore(&self, _: &EngineSnapshot) -> Result<(), ExtensionError> {
            panic!("unexpected restore")
        }
        fn stop(&self) -> Result<(), ExtensionError> {
            panic!("unexpected stop")
        }
    }
    let controller = HotSwapController::new(
        PathBuf::new(),
        Arc::new(InactiveCallbackGuard(BrowserEngineKind::SystemWebView)),
        Arc::new(InactiveCallbackGuard(BrowserEngineKind::CefSidecar)),
    );
    assert_eq!(
        controller.handle_sidecar_crash(None, "late notification")?,
        HotSwapOutcome::AlreadyActive(BrowserEngineKind::SystemWebView)
    );
    assert_eq!(controller.phase(), SwapPhase::Idle);
    assert_eq!(controller.self_heal_count(), 0);
    assert_eq!(controller.last_crash_reason(), None);
    Ok(())
}
