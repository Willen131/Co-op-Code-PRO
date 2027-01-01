//! One STA registration per launch attempt, retained by the resident loop.
use super::*;

pub struct HostUi {
    pub(super) tray_enabled: bool,
    tray: Option<TrayIconHandle>,
    #[cfg(windows)]
    pub(super) wake: Arc<win32_window::UiWakeEvent>,
}

impl HostUi {
    pub fn new(tray_enabled: bool) -> Result<Self, TrayWindowError> {
        #[cfg(windows)]
        let wake = Arc::new(win32_window::UiWakeEvent::new()?);
        #[cfg(windows)]
        {
            *UI_WAKE_EVENT.lock() = Some(Arc::clone(&wake));
        }
        let mut ui = Self {
            tray_enabled,
            tray: None,
            #[cfg(windows)]
            wake,
        };
        if tray_enabled {
            ui.tray = TrayIconHandle::create("Co-op Code")
                .inspect_err(|err| tracing::warn!(%err, "tray unavailable"))
                .ok();
        }
        Ok(ui)
    }

    #[cfg(windows)]
    pub fn nested_startup(
        &self,
        delay: Option<Duration>,
        raise: impl Fn() + 'static,
    ) -> crate::tray_icon::startup::NestedStartup {
        let hwnd = self
            .tray
            .as_ref()
            .map_or(std::ptr::null_mut(), TrayIconHandle::hwnd);
        crate::tray_icon::startup::NestedStartup::enter(hwnd, delay, raise)
    }

    #[cfg(windows)]
    pub fn system_dark_mode() -> bool {
        crate::host_port::resolve_theme_dark(&serde_json::Value::Null)
    }

    pub fn tray_active(&self) -> bool {
        self.tray.as_ref().is_some_and(TrayIconHandle::is_active)
    }

    pub fn set_tooltip(&self, _tooltip: &str) {
        #[cfg(windows)]
        if let Some(tray) = &self.tray {
            tray.set_tooltip(_tooltip);
        }
    }

    pub fn take_signal() -> PlatformPumpSignal {
        match PENDING_SIGNAL.swap(SIGNAL_NONE, Ordering::AcqRel) {
            SIGNAL_QUIT => PlatformPumpSignal::Quit,
            SIGNAL_CLOSE_TO_TRAY => PlatformPumpSignal::CloseToTray,
            SIGNAL_RESTORE => PlatformPumpSignal::RestoreFromTray,
            _ => PlatformPumpSignal::Idle,
        }
    }

    #[cfg(windows)]
    pub fn dispatch_messages(&self) -> bool {
        win32_window::pump_messages()
    }

    #[cfg(windows)]
    pub fn wait(&self, timeout: Option<Duration>) -> bool {
        let ms = timeout.map_or(win32_window::WAIT_INFINITE, |t| {
            t.as_millis().clamp(1, (u32::MAX - 1) as u128) as u32
        });
        self.wake.wait_or_message(ms)
    }
}

impl Drop for HostUi {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            drop(self.tray.take());
            UI_WAKE_EVENT.lock().take();
        }
        PENDING_SIGNAL.store(SIGNAL_NONE, Ordering::Release);
        WEBVIEW_RECOVERY.store(0, Ordering::Release);
    }
}
