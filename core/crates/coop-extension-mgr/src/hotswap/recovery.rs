use super::{BrowserEngineKind, EngineSnapshot, HotSwapController, HotSwapOutcome, SwapPhase};
use crate::ExtensionError;

impl HotSwapController {
    pub(super) fn recover_sidecar(
        &self,
        exit_code: Option<i32>,
        mut reason: String,
        allow_restart: bool,
    ) -> Result<HotSwapOutcome, ExtensionError> {
        let (child, restart) = {
            let mut state = self.state.lock();
            if state.active_engine != BrowserEngineKind::CefSidecar {
                return Ok(HotSwapOutcome::AlreadyActive(state.active_engine));
            }
            if state.phase == SwapPhase::SelfHealing {
                return Err(ExtensionError::InvalidState {
                    reason: "sidecar recovery in progress".into(),
                });
            }
            if state.phase != SwapPhase::Idle {
                return Err(ExtensionError::InvalidState {
                    reason: "engine swap in progress".into(),
                });
            }
            state.phase = SwapPhase::SelfHealing;
            let restart = std::mem::take(&mut state.respawn_available);
            (state.sidecar.take(), allow_restart && restart)
        };
        let snapshot = self
            .cef_sidecar
            .snapshot()
            .unwrap_or_else(|_| self.last_snapshot().unwrap_or_default());
        let result = (|| {
            if let Some(child) = child {
                child.terminate()?;
            }
            let stopped = self.cef_sidecar.stop();
            if let Err(err) = stopped {
                reason.push_str(&format!(". CEF stop failed: {err}"));
            } else if restart {
                match self.restart_cef(&snapshot) {
                    Ok(()) => return Ok(BrowserEngineKind::CefSidecar),
                    Err(err) => {
                        reason.push_str(&format!(". CEF restart failed: {err}"));
                        let failed_child = self.state.lock().sidecar.take();
                        if let Some(child) = failed_child {
                            child.terminate()?;
                        }
                        if let Err(stop) = self.cef_sidecar.stop() {
                            reason.push_str(&format!(". CEF cleanup failed: {stop}"));
                        }
                    }
                }
            }
            self.system_webview.start()?;
            self.system_webview.restore(&snapshot)?;
            Ok::<_, ExtensionError>(BrowserEngineKind::SystemWebView)
        })();

        let mut state = self.state.lock();
        state.phase = SwapPhase::Idle;
        state.last_crash_reason = Some(reason);
        let restored_tabs = snapshot.tabs.len();
        let restored_cookies = snapshot.cookie_count();
        state.last_snapshot = Some(snapshot);
        let fallback = result?;
        state.active_engine = fallback;
        state.self_heal_count = state.self_heal_count.saturating_add(1);
        Ok(HotSwapOutcome::SelfHealed {
            crashed_engine: BrowserEngineKind::CefSidecar,
            fallback,
            exit_code,
            restored_tabs,
            restored_cookies,
        })
    }

    fn restart_cef(&self, snapshot: &EngineSnapshot) -> Result<(), ExtensionError> {
        self.validate_installed_manifest()?;
        self.cef_sidecar.start()?;
        self.cef_sidecar.restore(snapshot)
    }
}
