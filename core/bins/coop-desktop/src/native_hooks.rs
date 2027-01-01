//! Native platform WebView hooks, Win11 titlebar lifecycle and WebAuthn bridge.
use super::*;

pub struct NativePlatformWebViewHooks {
    #[cfg(windows)]
    pub(super) webview: Option<win32_window::WebView>,
    current_hwnd: Arc<AtomicUsize>,
    pub(super) next_id: u64,
    visible_window: bool,
    #[cfg(windows)]
    preserve_standby: bool,
    #[cfg(windows)]
    initial_zoom: Option<f64>,
    webview_runtime_bin: Option<PathBuf>,
    webview_child: Option<GuardedChild>,
    #[cfg(windows)]
    win32_frame: Option<win32_window::NativeWin32Frame>,
}

pub(crate) fn initial_dark_from_settings_json(raw: Option<&str>) -> bool {
    let parsed = raw
        .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
        .unwrap_or(serde_json::Value::Null);
    let doc = parsed.get("settings").unwrap_or(&parsed);
    let mode = doc.get("appearanceMode").unwrap_or(&doc["theme"]);
    crate::host_port::resolve_theme_dark(mode)
}

#[cfg(windows)]
struct HostWebAuthn(Box<dyn Fn(usize) -> bool + Send + Sync>);

#[cfg(windows)]
impl HostWebAuthn {
    fn current(
        &self,
        hwnd: std::num::NonZeroUsize,
        origin: coop_ffi_desktop_os::DesktopOrigin,
    ) -> bool {
        origin.as_str() == HostPlatform::current().app_origin() && (self.0)(hwnd.get())
    }
}

#[cfg(windows)]
impl coop_ffi_desktop_os::NativeWebAuthnBridgePort for HostWebAuthn {
    fn make_credential(
        &self,
        request: &coop_ffi_desktop_os::MakeCredentialRequest,
    ) -> Result<coop_ffi_desktop_os::WebAuthnAttestation, coop_ffi_desktop_os::DesktopOsError> {
        coop_ffi_desktop_os::WebAuthnBridge::new(&|h, o| self.current(h, o))
            .make_credential(request)
    }

    fn get_assertion(
        &self,
        request: &coop_ffi_desktop_os::GetAssertionRequest,
    ) -> Result<coop_ffi_desktop_os::WebAuthnAssertion, coop_ffi_desktop_os::DesktopOsError> {
        coop_ffi_desktop_os::WebAuthnBridge::new(&|h, o| self.current(h, o)).get_assertion(request)
    }
}

impl NativePlatformWebViewHooks {
    #[cfg(windows)]
    pub fn webauthn(&self) -> Arc<dyn coop_ffi_desktop_os::NativeWebAuthnBridgePort + Send + Sync> {
        Arc::new(HostWebAuthn(Box::new(self.focused_window_check())))
    }

    pub fn shared_hwnd(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.current_hwnd)
    }

    pub fn create_initial(
        visible_window: bool,
        webview_runtime_bin: Option<PathBuf>,
        initial_entry_url: Option<&str>,
    ) -> Result<Self, TrayWindowError> {
        Self::create_for_home(
            visible_window,
            webview_runtime_bin,
            initial_entry_url,
            &std::env::temp_dir(),
            &InRamAssetStore::with_minimal_shell(),
        )
    }

    pub fn create_for_home(
        visible_window: bool,
        webview_runtime_bin: Option<PathBuf>,
        initial_entry_url: Option<&str>,
        home: &Path,
        assets: &InRamAssetStore,
    ) -> Result<Self, TrayWindowError> {
        let profile_dir = home.join("EBWebView");
        Self::create_for_profile(
            visible_window,
            webview_runtime_bin,
            initial_entry_url,
            None,
            &profile_dir,
            assets,
        )
    }

    pub fn create_for_profile(
        visible_window: bool,
        webview_runtime_bin: Option<PathBuf>,
        initial_entry_url: Option<&str>,
        initial_boot: Option<&BootSnapshot>,
        profile_dir: &Path,
        assets: &InRamAssetStore,
    ) -> Result<Self, TrayWindowError> {
        Self::create_for_profile_with_bounds(
            visible_window,
            webview_runtime_bin,
            initial_entry_url,
            initial_boot,
            profile_dir,
            assets,
            WindowBounds::default(),
        )
    }

    pub fn create_for_profile_with_bounds(
        visible_window: bool,
        webview_runtime_bin: Option<PathBuf>,
        initial_entry_url: Option<&str>,
        initial_boot: Option<&BootSnapshot>,
        profile_dir: &Path,
        assets: &InRamAssetStore,
        initial_bounds: WindowBounds,
    ) -> Result<Self, TrayWindowError> {
        Self::unmounted(visible_window, webview_runtime_bin, profile_dir, assets)?
            .mount_initial(initial_entry_url, initial_boot, initial_bounds)
    }

    #[cfg(windows)]
    pub fn prewarm_for_profile(
        profile_dir: &Path,
        assets: &InRamAssetStore,
    ) -> Result<Self, TrayWindowError> {
        let mut hooks = Self::unmounted(true, None, profile_dir, assets)?;
        if let Some(view) = &mut hooks.webview {
            view.begin_prepare()?;
        }
        Ok(hooks)
    }

    fn unmounted(
        visible_window: bool,
        webview_runtime_bin: Option<PathBuf>,
        profile_dir: &Path,
        assets: &InRamAssetStore,
    ) -> Result<Self, TrayWindowError> {
        #[cfg(not(windows))]
        let _ = (profile_dir, assets);
        Ok(Self {
            #[cfg(windows)]
            webview: (visible_window && webview_runtime_bin.is_none())
                .then(|| win32_window::WebView::new(profile_dir, assets))
                .transpose()?,
            current_hwnd: Arc::new(AtomicUsize::new(0)),
            next_id: 1,
            visible_window,
            #[cfg(windows)]
            preserve_standby: false,
            #[cfg(windows)]
            initial_zoom: None,
            webview_runtime_bin,
            webview_child: None,
            #[cfg(windows)]
            win32_frame: None,
        })
    }

    pub fn mount_initial(
        mut self,
        initial_entry_url: Option<&str>,
        initial_boot: Option<&BootSnapshot>,
        initial_bounds: WindowBounds,
    ) -> Result<Self, TrayWindowError> {
        let default_boot = BootSnapshot::for_platform(HostPlatform::current());
        let boot = initial_boot.unwrap_or(&default_boot);
        let initial_dark = initial_dark_from_settings_json(boot.client_settings_json.as_deref());
        let bg_hex = if initial_dark {
            DARK_WINDOW_BG_HEX
        } else {
            crate::tray_window::LIGHT_WINDOW_BG_HEX
        };
        #[cfg(windows)]
        {
            self.initial_zoom = boot.zoom_factor.filter(|z| (0.5..=3.0).contains(z));
        }
        if let Some(url) = initial_entry_url {
            self.mount_frame(initial_bounds, bg_hex, url, &boot.render_init_script()?)?;
        } else {
            self.prepare_tray()?;
        }
        Ok(self)
    }

    pub fn prepare_tray(&mut self) -> Result<(), TrayWindowError> {
        #[cfg(windows)]
        if let Some(view) = &mut self.webview {
            view.prepare()?;
            self.preserve_standby = true;
        }
        Ok(())
    }

    pub fn set_titlebar_zoom(&mut self, zoom: f64) {
        #[cfg(windows)]
        {
            self.initial_zoom = Some(zoom);
            if let Some(frame) = &mut self.win32_frame {
                frame.set_zoom(zoom);
            }
        }
        #[cfg(not(windows))]
        let _ = zoom;
    }

    pub fn set_theme_dark(&mut self, dark: bool) {
        #[cfg(windows)]
        if let Some(frame) = &mut self.win32_frame {
            win32_dialogs::set_immersive_dark_mode(frame.hwnd_usize(), dark);
            let hex = if dark {
                DARK_WINDOW_BG_HEX
            } else {
                crate::tray_window::LIGHT_WINDOW_BG_HEX
            };
            if let Ok(bg) = parse_hex_rgb(hex)
                && let Ok(appearance) =
                    build_titlebar_appearance(bg, WIN32_CAPTION_BUTTONS_WIDTH_DIP)
            {
                frame.update_appearance(appearance);
            }
        }
        #[cfg(not(windows))]
        let _ = dark;
    }

    fn mount_frame(
        &mut self,
        bounds: WindowBounds,
        background_hex: &str,
        entry_url: &str,
        script: &str,
    ) -> Result<(), TrayWindowError> {
        #[cfg(windows)]
        {
            let bg = parse_hex_rgb(background_hex)?;
            let is_dark = coop_ffi_desktop_os::relative_luminance(bg)
                < coop_ffi_desktop_os::TITLEBAR_LUMINANCE_THRESHOLD;
            let appearance = build_titlebar_appearance(bg, WIN32_CAPTION_BUTTONS_WIDTH_DIP)?;
            let mut frame =
                win32_window::NativeWin32Frame::create(
                    bounds,
                    appearance,
                    self.visible_window && !crate::tray_icon::startup::nested(),
                )?;
            win32_dialogs::set_immersive_dark_mode(frame.hwnd_usize(), is_dark);
            if let Some(view) = &mut self.webview {
                view.mount(&frame, entry_url, script)?;
                if let Some(zoom) = self.initial_zoom.filter(|z| (*z - 1.0).abs() > 1e-6) {
                    let applied = win32_dialogs::menu::zoom(frame.hwnd_usize(), zoom);
                    frame.set_zoom(applied);
                }
            }
            self.current_hwnd
                .store(frame.hwnd_usize(), Ordering::Release);
            self.win32_frame = Some(frame);
        }
        #[cfg(not(windows))]
        let _ = (bounds, background_hex, self.visible_window, script);
        if let Some(bin) = &self.webview_runtime_bin {
            let child = GuardedChild::spawn(SpawnSpec {
                program: bin.clone(),
                args: vec![std::ffi::OsString::from(format!("--app={entry_url}"))],
                cwd: None,
                env_clear: false,
                envs: Vec::new(),
                kill_on_parent_death: true,
                hide_window: !self.visible_window,
                extra_pipes: 0,
            })
            .map_err(|err| TrayWindowError::Lifecycle {
                reason: format!("spawn WebView surface: {err}"),
            })?;
            self.webview_child = Some(child);
        }
        Ok(())
    }

    pub fn active_hwnd_usize(&self) -> Option<usize> {
        #[cfg(windows)]
        {
            self.win32_frame
                .as_ref()
                .map(win32_window::NativeWin32Frame::hwnd_usize)
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    pub fn active_origin(&self) -> String {
        #[cfg(windows)]
        if let Some(view) = &self.webview {
            return view.active_origin().to_owned();
        }
        HostPlatform::current().app_origin().to_owned()
    }

    pub fn try_recv_web_message(&mut self) -> Option<String> {
        #[cfg(windows)]
        if let Some(view) = &mut self.webview {
            return view.try_recv_message();
        }
        None
    }

    pub fn post_web_message(&self, json: &str) {
        #[cfg(windows)]
        if let Some(view) = &self.webview
            && let Err(err) = view.post_message(json)
        {
            tracing::debug!(%err, "failed to post WebView2 message");
        }
        #[cfg(not(windows))]
        let _ = json;
    }

    pub(super) fn refresh_document(
        &mut self,
        url: &str,
        script: &str,
        action: Recovery,
    ) -> Result<(), TrayWindowError> {
        #[cfg(windows)]
        if let (Some(frame), Some(view)) = (&self.win32_frame, &mut self.webview) {
            // Reuse the HWND (including its minimized state). Closing the old controller
            // invalidates pending script callbacks and all previous document scripts.
            view.reset_controller(action == Recovery::Browser)?;
            view.mount(frame, url, script)?;
            if let Some(zoom) = self.initial_zoom {
                win32_dialogs::menu::zoom(frame.hwnd_usize(), zoom);
            }
            self.next_id = self.next_id.saturating_add(1);
        }
        #[cfg(not(windows))]
        let _ = (url, script, action);
        Ok(())
    }

    pub fn navigate(&mut self, url: &str) -> Result<(), TrayWindowError> {
        #[cfg(windows)]
        if let Some(view) = &mut self.webview {
            return view.navigate(url);
        }
        #[cfg(not(windows))]
        let _ = url;
        Ok(())
    }

    #[cfg(windows)]
    pub fn reveal_initial(&self, maximized: bool) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{SW_SHOWMAXIMIZED, ShowWindow};
        if maximized && self.visible_window && let Some(frame) = &self.win32_frame {
            // SAFETY: this frame was mounted hidden on the current thread.
            unsafe { ShowWindow(frame.hwnd_usize() as _, SW_SHOWMAXIMIZED) };
        }
        self.activate();
    }

    pub fn activate(&self) {
        #[cfg(windows)]
        if self.visible_window
            && let Some(frame) = &self.win32_frame
        {
            frame.activate();
        }
    }

    #[cfg(windows)]
    pub fn focused_window_check(&self) -> impl Fn(usize) -> bool + use<> {
        let current = Arc::downgrade(&self.current_hwnd);
        move |hwnd| {
            current
                .upgrade()
                .is_some_and(|id| id.load(Ordering::Acquire) == hwnd)
                && win32_window::foreground_hwnd() == hwnd
        }
    }

    pub fn pump_events(&mut self) -> PlatformPumpSignal {
        #[cfg(windows)]
        let _ = win32_window::pump_messages();
        HostUi::take_signal()
    }
}

impl WebViewLifecycleHooks for NativePlatformWebViewHooks {
    fn destroy_controller(&mut self, _controller_id: u64) -> Result<(), TrayWindowError> {
        #[cfg(windows)]
        if let Some(frame) = &self.win32_frame {
            crate::notification_badge::apply(frame.hwnd_usize(), 0, Vec::new());
        }
        self.current_hwnd.store(0, Ordering::Release);
        #[cfg(windows)]
        {
            let keep_standby = std::mem::take(&mut self.preserve_standby);
            if let Some(view) = &mut self.webview {
                if keep_standby {
                    view.suspend();
                } else {
                    view.close();
                }
            }
            drop(self.win32_frame.take());
        }
        if let Some(mut child) = self.webview_child.take() {
            child
                .kill_tree_and_wait(Duration::from_secs(5))
                .map_err(|err| TrayWindowError::Lifecycle {
                    reason: err.to_string(),
                })?;
        }
        Ok(())
    }

    fn recreate_controller(
        &mut self,
        _warm_environment_id: u64,
        bounds: WindowBounds,
        background_hex: &str,
        init_script: &str,
        entry_url: &str,
    ) -> Result<u64, TrayWindowError> {
        #[cfg(windows)]
        let has_active_frame = self.win32_frame.is_some();
        #[cfg(not(windows))]
        let has_active_frame = false;
        if has_active_frame || self.webview_child.is_some() {
            self.destroy_controller(self.next_id)?;
        } else {
            #[cfg(windows)]
            {
                self.preserve_standby = false;
            }
        }
        self.mount_frame(bounds, background_hex, entry_url, init_script)?;
        self.next_id = self.next_id.saturating_add(1).max(2);
        Ok(self.next_id)
    }
}
