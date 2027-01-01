//! Native platform WebView/Win11 titlebar lifecycle hooks and zero-wakeup event-driven desktop host loop
//! Zero 16ms/25ms polling; Win32 MsgWaitForMultipleObjectsEx idle wait; TitlebarSubclassGuard detaches before DestroyWindow

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use coop_contracts::generated::ipc_channels::{
    LOCAL_ENVIRONMENT_BOOTSTRAPS_CHANGED_CHANNEL, NATIVE_RESUME_CHANNEL,
};
use coop_process_guard::{GuardedChild, SpawnSpec};
use parking_lot::{Mutex, RwLock};
use tokio::sync::mpsc;

use crate::boot_paths::DesktopRuntimeState;
pub use crate::host_port::{HostOutboundEvent, LiveDesktopHostPort, WindowActionSink};
use crate::ipc_router::{BROWSER_ENGINE_STATE_CHANGE_CHANNEL, DesktopHostPort, DesktopIpcRouter};
use crate::sidecar_host::SidecarCrashNotice;
use crate::supervisor::BackendSupervisor;
use crate::supervisor_loop::{HostSupervisorEvent, spawn_supervisor_monitor};
use crate::tray_icon::TrayIconHandle;
use crate::tray_window::{
    ActivationTrigger, BootSnapshot, DARK_WINDOW_BG_HEX, HostPlatform, InRamAssetStore,
    TrayWindowController, TrayWindowError, WebViewLifecycleHooks, WindowBounds,
};
#[cfg(windows)]
use crate::tray_window::{
    WIN32_CAPTION_BUTTONS_WIDTH_DIP, build_titlebar_appearance, parse_hex_rgb,
};
use crate::web_message::{dispatch_with_workers, encode_event_message};
#[path = "ssh_target/bridge.rs"]
mod remote_bridge;
pub(crate) use remote_bridge::WorkerLane;
#[path = "mobile_bridge.rs"]
mod mobile_bridge;
use crate::win32_dialogs;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlatformPumpSignal {
    Idle,
    CloseToTray,
    RestoreFromTray,
    Quit,
}

static PENDING_SIGNAL: AtomicU8 = AtomicU8::new(0);
#[path = "webview_recovery.rs"]
mod recovery;
use recovery::{Recovery, WEBVIEW_RECOVERY};
pub(crate) static PUMP_WAKE: tokio::sync::Notify = tokio::sync::Notify::const_new();
const SIGNAL_NONE: u8 = 0;
const SIGNAL_CLOSE_TO_TRAY: u8 = 1;
const SIGNAL_RESTORE: u8 = 2;
const SIGNAL_QUIT: u8 = 3;

#[cfg(windows)]
mod quit;

#[cfg(windows)]
#[path = "webview2_host.rs"]
mod win32_window;

#[cfg(windows)]
static UI_WAKE_EVENT: Mutex<Option<Arc<win32_window::UiWakeEvent>>> = Mutex::new(None);

pub fn signal_ui_wake() {
    PUMP_WAKE.notify_one();
    #[cfg(windows)]
    if let Some(ev) = UI_WAKE_EVENT.lock().as_ref() {
        ev.signal();
    }
}

pub fn request_close_to_tray() {
    PENDING_SIGNAL.fetch_max(SIGNAL_CLOSE_TO_TRAY, Ordering::Release);
    signal_ui_wake();
}

pub fn request_tray_restore() {
    #[cfg(windows)]
    crate::tray_icon::startup::activate();
    PENDING_SIGNAL.fetch_max(SIGNAL_RESTORE, Ordering::Release);
    signal_ui_wake();
}

pub fn request_host_quit() {
    // The STA must be able to cancel this request before stopping the monitor.
    PENDING_SIGNAL.store(SIGNAL_QUIT, Ordering::Release);
    signal_ui_wake();
}

#[derive(Default)]
pub struct DesktopWindowActions {
    hwnd: Arc<AtomicUsize>,
    pending_theme: Mutex<Option<bool>>,
    pending_fullscreen: Mutex<Option<bool>>,
}

impl DesktopWindowActions {
    pub fn new(hwnd: Arc<AtomicUsize>) -> Self {
        Self {
            hwnd,
            ..Self::default()
        }
    }

    pub fn take_pending_theme(&self) -> Option<bool> {
        self.pending_theme.lock().take()
    }

    pub fn take_pending_fullscreen(&self) -> Option<bool> {
        self.pending_fullscreen.lock().take()
    }
}

impl WindowActionSink for DesktopWindowActions {
    fn reveal_window(&self) {
        request_tray_restore();
    }
    fn close_to_tray(&self) {
        request_close_to_tray();
    }
    fn set_fullscreen(&self, fullscreen: bool) {
        *self.pending_fullscreen.lock() = Some(fullscreen);
        signal_ui_wake();
    }
    fn set_theme(&self, dark: bool) {
        let hwnd = self.hwnd.load(Ordering::Acquire);
        if hwnd != 0 {
            win32_dialogs::set_immersive_dark_mode(hwnd, dark);
        }
        *self.pending_theme.lock() = Some(dark);
        signal_ui_wake();
    }
    fn notify_outbound(&self) {
        signal_ui_wake();
    }
}

#[path = "native_hooks.rs"]
mod native_hooks;
pub use native_hooks::*;

mod startup_pump;
pub use startup_pump::HostUi;

pub struct ResidentHostLoopOptions {
    pub exit_after: Option<Duration>,
    pub has_gateway_assets: bool,
    pub ui: HostUi,
    pub runtime_state: Arc<RwLock<DesktopRuntimeState>>,
    pub ipc_router: Arc<DesktopIpcRouter>,
    pub host_port: Arc<LiveDesktopHostPort>,
    pub window_actions: Arc<DesktopWindowActions>,
    pub outbound_rx: mpsc::Receiver<HostOutboundEvent>,
    pub sidecar_crash_rx: Option<mpsc::Receiver<SidecarCrashNotice>>,
}

fn drain_host_frame_activations(
    primary: &mut crate::single_instance::Primary,
    tray: &mut TrayWindowController<NativePlatformWebViewHooks>,
    host_port: &LiveDesktopHostPort,
) {
    primary.activate_pending_with_host(tray, Some(host_port));
    if let Some(hwnd) = tray.hooks().active_hwnd_usize() {
        host_port.bind_hwnd(Some(hwnd));
    }
}

/// Runs the zero-wakeup event-driven desktop host loop on the creating STA thread.
/// Win32 wake events and messages share a single blocking wait.
pub fn run_resident_host_loop(
    rt: &tokio::runtime::Runtime,
    tray: &mut TrayWindowController<NativePlatformWebViewHooks>,
    supervisor: BackendSupervisor,
    mut opts: ResidentHostLoopOptions,
    primary: &mut crate::single_instance::Primary,
) -> Result<(), String> {
    let ui = opts.ui;
    ui.set_tooltip("Co-op Code");
    let tray_active = || ui.tray_active();

    let mut mobile = mobile_bridge::MobileBridge::start(rt, supervisor.bootstrap_secret());
    let mut remote = std::cell::OnceCell::<remote_bridge::RemoteBridge>::new();
    let (mut sup_rx, sup_handle) = spawn_supervisor_monitor(
        rt,
        supervisor,
        Arc::clone(&opts.runtime_state),
        opts.has_gateway_assets,
        opts.exit_after,
        opts.sidecar_crash_rx.take(),
    );

    let shutdown = sup_handle.shutdown.clone();
    let sidecar = crate::sidecar_host::resident_backend(opts.ipc_router.hot_swap());
    #[cfg(windows)]
    let sync_cef = || {
        let selected = opts.ipc_router.hot_swap().is_some_and(|swap| {
            swap.active_engine() == coop_extension_mgr::BrowserEngineKind::CefSidecar
        });
        opts.host_port
            .set_cef_preview(rt.handle(), sidecar.as_deref().filter(|_| selected));
    };
    #[cfg(windows)]
    sync_cef();
    if ui.tray_enabled && !tray_active() && tray.hooks().active_hwnd_usize().is_none() {
        request_tray_restore();
    }
    crate::tray_icon::set_tray_dark_theme(opts.host_port.is_dark_theme());
    let mut webview_recovery_window: Vec<Instant> = Vec::new();
    #[cfg(windows)]
    let mut last_saved_zoom = tray.boot_snapshot_mut().zoom_factor.unwrap_or(1.0);
    let mut pending_zoom_save: Option<(Instant, f64)> = None;
    let mut pending_events = recovery::PendingEvents::default();
    opts.host_port.snapshot_listener(true);
    let mut fatal_error: Option<String> = None;
    #[cfg(windows)]
    let mut quit = quit::QuitGuard::default();

    'host: loop {
        #[cfg(windows)]
        let more_msgs = win32_window::pump_messages();
        #[cfg(windows)]
        if win32_window::take_power_resume(tray.hooks().active_hwnd_usize()) {
            sup_handle.demand.power_resume();
            pending_events.power = true;
        }
        #[cfg(not(windows))]
        let more_msgs = false;

        if shutdown.is_stopping() {
            break;
        }
        #[cfg(windows)]
        opts.host_port.poll_snapshot(rt);
        match PENDING_SIGNAL.swap(SIGNAL_NONE, Ordering::AcqRel) {
            #[cfg(windows)]
            SIGNAL_QUIT if ui.tray_enabled => quit.request(&sup_handle.tray_quit),
            SIGNAL_QUIT => break 'host,
            SIGNAL_CLOSE_TO_TRAY => {
                if !tray_active()
                    || opts
                        .host_port
                        .invoke_host(
                            coop_contracts::generated::ipc_channels::GET_CLIENT_SETTINGS_CHANNEL,
                            &serde_json::Value::Null,
                        )
                        .is_ok_and(|s| s["closeToTray"] == false)
                {
                    request_host_quit();
                    continue;
                }
                if let Some(b) = crate::window_bounds::persist_hwnd_bounds(
                    opts.host_port.home_dir(),
                    tray.hooks().active_hwnd_usize(),
                ) {
                    tray.update_bounds(b, false);
                }
                if let Some((_, zoom)) = pending_zoom_save.take()
                    && let Some(home) = opts.host_port.home_dir()
                    && let Err(err) = crate::window_bounds::save_zoom(home, zoom)
                {
                    tracing::warn!(%err, "Cannot persist window zoom");
                }
                sup_handle.demand.set_visible(false);
                pending_events = recovery::PendingEvents::default();
                let route = tray.current_route_hash().to_owned();
                opts.host_port.reset_renderer_subscriptions();
                opts.host_port.bind_hwnd(None);
                if let Err(err) = tray.hooks_mut().prepare_tray() {
                    tracing::warn!(%err, "unable to prepare standby tray controller");
                }
                let _ = tray.suspend_to_tray(route, Vec::new());
            }
            SIGNAL_RESTORE if tray.restore_from_tray(ActivationTrigger::TrayClick).is_ok() => {
                tray.hooks().activate();
                opts.host_port.bind_hwnd(tray.hooks().active_hwnd_usize());
            }
            _ => {}
        }

        if shutdown.is_stopping() {
            break;
        }
        if let Some(action) = recovery::take_pending()
            && tray.hooks().active_hwnd_usize().is_some()
        {
            let now = Instant::now();
            webview_recovery_window.retain(|t| now.duration_since(*t) < Duration::from_secs(60));
            if webview_recovery_window.len() >= 3 {
                fatal_error = Some(String::from(
                    "Repeated WebView2 process failures within 60 seconds.",
                ));
                break 'host;
            }
            webview_recovery_window.push(now);
            if let Err(err) = recovery::refresh(tray, &opts.host_port, action) {
                fatal_error = Some(format!("WebView2 crash recovery failed: {err}"));
                break 'host;
            }
        }

        #[cfg(windows)]
        if win32_window::take_system_theme_changed() {
            opts.host_port.sync_system_theme();
        }
        #[cfg(windows)]
        if let Some(visible) =
            win32_window::take_window_visibility_changed(tray.hooks().active_hwnd_usize())
        {
            sup_handle.demand.set_visible(visible);
            opts.host_port.set_window_visible(visible);
        }
        if let Some(dark) = opts.window_actions.take_pending_theme() {
            tray.hooks_mut().set_theme_dark(dark);
            crate::tray_icon::set_tray_dark_theme(dark);
            let hex = if dark {
                DARK_WINDOW_BG_HEX
            } else {
                crate::tray_window::LIGHT_WINDOW_BG_HEX
            };
            let _ = tray.set_background_hex(hex);
        }
        if let Some(fs_on) = opts.window_actions.take_pending_fullscreen()
            && let Some(hwnd) = tray.hooks().active_hwnd_usize()
        {
            win32_dialogs::window_set_fullscreen(hwnd, fs_on);
        }

        if shutdown.is_stopping() {
            break;
        }
        drain_host_frame_activations(primary, tray, &opts.host_port);

        while let Ok(sup_ev) = sup_rx.try_recv() {
            if shutdown.is_stopping() {
                break 'host;
            }
            match sup_ev {
                #[cfg(windows)]
                HostSupervisorEvent::TrayQuitChecked { idle, pid } => {
                    let current = opts.runtime_state.read().pid;
                    if quit.checked(idle, pid, current) {
                        break 'host;
                    }
                }
                HostSupervisorEvent::BackendRestartScheduled(delay) => {
                    tracing::debug!(?delay, "backend retry")
                }
                HostSupervisorEvent::BackendRestarted(state) => {
                    opts.ipc_router
                        .set_runtime_origin(Some(state.entry_origin.clone()));
                    if let Err(err) = pending_events.backend_restarted(
                        tray,
                        &opts.host_port,
                        &state,
                        opts.has_gateway_assets,
                    ) {
                        fatal_error = Some(format!("WebView2 backend refresh failed: {err}"));
                        break 'host;
                    }
                }
                HostSupervisorEvent::SidecarCrashed(notice) => {
                    if !sidecar
                        .as_ref()
                        .is_some_and(|s| s.is_current(notice.generation))
                    {
                        continue;
                    }
                    tracing::warn!(generation = notice.generation, reason = %notice.reason, "handling CEF sidecar crash");
                    if let Some(hs) = opts.ipc_router.hot_swap() {
                        let _ = hs.handle_sidecar_crash(notice.exit_code, notice.reason);
                    }
                    #[cfg(windows)]
                    sync_cef();
                    let state = opts.ipc_router.browser_engine_state();
                    let msg = encode_event_message(BROWSER_ENGINE_STATE_CHANGE_CHANNEL, &state);
                    tray.hooks().post_web_message(&msg);
                }
                HostSupervisorEvent::BackendFatal(reason) => {
                    fatal_error = Some(reason);
                    break 'host;
                }
            }
        }

        pending_events.flush(tray.hooks());
        let origin = tray.hooks().active_origin();
        let hwnd = tray.hooks().active_hwnd_usize().unwrap_or(0);
        let view = (tray.hooks().next_id, opts.runtime_state.read().bound_port);
        while let Some((source, reply)) = mobile.try_recv() {
            if source == view {
                tray.hooks().post_web_message(&reply);
            }
        }
        while let Some((source, reply)) = remote
            .get_mut()
            .and_then(remote_bridge::RemoteBridge::try_recv)
        {
            if source == view {
                tray.hooks().post_web_message(&reply);
            }
            #[cfg(windows)]
            sync_cef();
        }
        let mut full_batch = false;
        for index in 0..64 {
            if shutdown.is_stopping() {
                break 'host;
            }
            let Some(raw) = tray.hooks_mut().try_recv_web_message() else {
                break;
            };
            if index == 0 {
                sup_handle.demand.activity();
            }
            full_batch |= index == 63;
            if let Some(reply) = dispatch_with_workers(
                &opts.ipc_router,
                &origin,
                &raw,
                hwnd,
                &request_close_to_tray,
                |id, payload| mobile.submit(view, id, payload),
                Some(&|lane, id, channel, payload| {
                    remote
                        .get_or_init(|| {
                            remote_bridge::RemoteBridge::start(Arc::downgrade(&opts.ipc_router))
                        })
                        .submit(lane, view, &origin, id, channel, payload)
                }),
            ) {
                tray.hooks().post_web_message(&reply);
            }
            if (raw.contains(crate::bridge_script::INTERNAL_WINDOW_ROUTE_HASH_CMD)
                || raw.contains(crate::bridge_script::INTERNAL_WINDOW_SET_ZOOM_CMD))
                && let Ok(parsed) = crate::web_message::InboundWebMessage::parse(&raw)
                && parsed.kind == "raw"
            {
                match parsed.cmd.as_deref() {
                    Some(crate::bridge_script::INTERNAL_WINDOW_ROUTE_HASH_CMD) => {
                        if let Some(hash) =
                            parsed.payload["hash"].as_str().filter(|h| !h.is_empty())
                        {
                            tray.set_route_hash(hash.to_owned());
                        }
                    }
                    Some(crate::bridge_script::INTERNAL_WINDOW_SET_ZOOM_CMD) => {
                        #[cfg(windows)]
                        {
                            let zoom = win32_dialogs::menu::zoom(hwnd, 0.0);
                            if zoom.is_finite() && (0.5..=3.0).contains(&zoom) {
                                tray.hooks_mut().set_titlebar_zoom(zoom);
                                tray.set_zoom_factor(zoom);
                                if (last_saved_zoom - zoom).abs() > 1e-6 {
                                    pending_zoom_save =
                                        Some((Instant::now() + Duration::from_millis(300), zoom));
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            #[cfg(windows)]
            sync_cef();
        }
        #[cfg(windows)]
        opts.host_port.flush_surface_events();
        for index in 0..64 {
            let Ok(ev) = opts.outbound_rx.try_recv() else {
                break;
            };
            full_batch |= index == 63;
            let encoded = encode_event_message(&ev.channel, &ev.payload);
            tray.hooks().post_web_message(&encoded);
        }
        if let Some(event) = opts.host_port.take_thread_activation() {
            tray.hooks()
                .post_web_message(&encode_event_message(&event.channel, &event.payload));
        }
        if let Some((deadline, zoom)) = pending_zoom_save
            && Instant::now() >= deadline
        {
            pending_zoom_save = None;
            #[cfg(windows)]
            {
                last_saved_zoom = zoom;
            }
            if let Some(home) = opts.host_port.home_dir()
                && let Err(err) = crate::window_bounds::save_zoom(home, zoom)
            {
                tracing::warn!(%err, "Cannot persist window zoom");
            }
        }
        if shutdown.is_stopping() {
            break;
        }
        if full_batch
            || more_msgs
            || primary.has_pending_activations()
            || !opts.outbound_rx.is_empty()
            || PENDING_SIGNAL.load(Ordering::Acquire) != SIGNAL_NONE
            || WEBVIEW_RECOVERY.load(Ordering::Acquire) != 0
        {
            continue;
        }
        #[cfg(windows)]
        let wait_ms = pending_zoom_save.map_or(win32_window::WAIT_INFINITE, |(deadline, _)| {
            deadline
                .saturating_duration_since(Instant::now())
                .as_millis()
                .clamp(1, 300) as u32
        });
        #[cfg(windows)]
        if !ui.wake.wait_or_message(wait_ms) {
            fatal_error = Some("Windows UI wake event failed".into());
            break 'host;
        }
        #[cfg(not(windows))]
        rt.block_on(PUMP_WAKE.notified());
    }

    if let Some((_, zoom)) = pending_zoom_save.take()
        && let Some(home) = opts.host_port.home_dir()
        && let Err(err) = crate::window_bounds::save_zoom(home, zoom)
    {
        tracing::warn!(%err, "Cannot persist window zoom");
    }
    opts.host_port.snapshot_listener(false);
    let _ = crate::window_bounds::persist_hwnd_bounds(
        opts.host_port.home_dir(),
        tray.hooks().active_hwnd_usize(),
    );
    shutdown.request_stop();
    primary.begin_shutdown();
    opts.host_port.bind_hwnd(None);
    #[cfg(windows)]
    drop(tray.hooks_mut().webview.take());
    if let Err(err) = tray.hooks_mut().destroy_controller(0) {
        fatal_error.get_or_insert_with(|| err.to_string());
    }
    if let Some(backend) = sidecar
        && let Err(err) = backend.teardown()
    {
        fatal_error.get_or_insert_with(|| err.to_string());
    }
    #[cfg(windows)]
    let shutdown_result = if fatal_error.is_some() {
        // Release the lease on UI failure so the next desktop can adopt the backend.
        drop(sup_handle);
        Ok(())
    } else {
        sup_handle.finish_blocking(rt, quit.confirmed_pid)
    };
    #[cfg(not(windows))]
    let shutdown_result = sup_handle.shutdown_blocking(rt);
    if let Err(err) = shutdown_result {
        fatal_error.get_or_insert(err);
    }
    drop(ui);
    crate::diagnostics::flush_logs();
    match fatal_error {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

#[cfg(test)]
#[path = "native_host_tests.rs"]
mod tests;

#[cfg(test)]
mod startup_drain_tests;
