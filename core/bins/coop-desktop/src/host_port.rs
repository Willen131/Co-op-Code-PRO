//! Production DesktopHostPort implementation backing IPC channels with real Win32 & runtime state
//! Returns schema-valid values (never `{ok:true}` for string/array/null getters)

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use coop_contracts::generated::ipc_channels::*;
use parking_lot::{Mutex, RwLock};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::boot_paths::DesktopRuntimeState;
use crate::ipc_router::{DesktopHostPort, IpcError};
use crate::keyring_store::DesktopKeyringStore;
use crate::remote_push::RemotePushController;
use crate::underlay_host::SidecarSurfacePump;
use crate::win32_dialogs;

#[cfg(windows)]
#[path = "host_port/cef.rs"]
mod cef;
mod notifications;
#[cfg(windows)]
#[path = "host_port/surfaces.rs"]
mod surfaces;
#[path = "host_port/theme.rs"]
mod theme;
mod visibility;
pub(crate) use theme::resolve as resolve_theme_dark;

#[cfg(test)]
#[path = "host_port_storage_tests.rs"]
mod storage_tests;

#[derive(Debug, Clone)]
pub struct HostOutboundEvent {
    pub channel: String,
    pub payload: Value,
}

pub trait WindowActionSink: Send + Sync {
    fn reveal_window(&self);
    fn close_to_tray(&self);
    fn set_fullscreen(&self, fullscreen: bool);
    fn set_theme(&self, dark: bool);
    fn notify_outbound(&self);
}

#[derive(Default)]
struct NoopWindowActions;

impl WindowActionSink for NoopWindowActions {
    fn reveal_window(&self) {}
    fn close_to_tray(&self) {}
    fn set_fullscreen(&self, _fullscreen: bool) {}
    fn set_theme(&self, _dark: bool) {}
    fn notify_outbound(&self) {}
}

pub struct LiveDesktopHostPort {
    pub(crate) snap_shot: crate::snap_shot::SnapShot,
    remote_push: RemotePushController,
    home_dir: Option<PathBuf>,
    keyring: Option<DesktopKeyringStore>,
    runtime_state: Arc<RwLock<DesktopRuntimeState>>,
    active_hwnd: Arc<AtomicUsize>,
    fullscreen: AtomicBool,
    dark_theme: AtomicBool,
    ssh: ssh_target::SshTunnels,
    preview: crate::preview_ipc::PreviewIpcHost,
    surface_pump: Mutex<SidecarSurfacePump>,
    #[cfg(windows)]
    cef: Mutex<cef::Preview>,
    outbound_tx: Mutex<Option<mpsc::Sender<HostOutboundEvent>>>,
    visibility: visibility::WindowVisibility,
    startup: Mutex<StartupQueue>,
    notifications: Option<Arc<notifications::Activations>>,
    window_actions: RwLock<Arc<dyn WindowActionSink>>,
}

impl Default for LiveDesktopHostPort {
    fn default() -> Self {
        Self::new(RemotePushController::default())
    }
}

#[derive(Default)]
struct StartupQueue { events: Vec<HostOutboundEvent>, web_link_ready: bool, activation_ready: bool }

pub struct HostPortContext {
    pub home_dir: PathBuf,
    pub keyring: DesktopKeyringStore,
    pub runtime_state: Arc<RwLock<DesktopRuntimeState>>,
    pub active_hwnd: Arc<AtomicUsize>,
    pub outbound_tx: mpsc::Sender<HostOutboundEvent>,
    pub window_actions: Arc<dyn WindowActionSink>,
}

impl LiveDesktopHostPort {
    pub fn new(remote_push: RemotePushController) -> Self {
        Self {
            snap_shot: Default::default(),
            remote_push,
            home_dir: None,
            keyring: None,
            runtime_state: Arc::new(RwLock::new(DesktopRuntimeState::default())),
            active_hwnd: Arc::new(AtomicUsize::new(0)),
            fullscreen: AtomicBool::new(false),
            dark_theme: AtomicBool::new(theme::system_dark()),
            ssh: Default::default(),
            preview: Default::default(),
            surface_pump: Mutex::new(SidecarSurfacePump::default()),
            #[cfg(windows)]
            cef: Mutex::default(),
            outbound_tx: Mutex::new(None),
            visibility: Default::default(),
            startup: Mutex::default(),
            notifications: None,
            window_actions: RwLock::new(Arc::new(NoopWindowActions)),
        }
    }

    pub fn queue_startup_target(&self, target: &str) -> std::io::Result<()> {
        self.queue_startup_target_from(target, None)
    }

    pub fn queue_startup_target_from(&self, target: &str, base_cwd: Option<&Path>) -> std::io::Result<()> {
        let (channel, payload) = if target.contains("://") {
            (WEB_LINK_OPEN_CHANNEL, json!(target))
        } else {
            let candidate = match base_cwd.filter(|_| Path::new(target).is_relative()) {
                Some(cwd) => cwd.join(target),
                None => PathBuf::from(target),
            };
            let path = std::path::absolute(candidate)?;
            let platform = if cfg!(windows) { "win32" } else if cfg!(target_os="macos") { "darwin" } else { "linux" };
            (DESKTOP_APP_ACTIVATION_REQUEST_CHANNEL, json!({
                "version":1, "requestId":"startup", "type":"open-workspace",
                "workspaceRoot":path, "platform":platform,
            }))
        };
        let immediate = {
            let mut q = self.startup.lock();
            let ready = if channel == WEB_LINK_OPEN_CHANNEL { q.web_link_ready } else { q.activation_ready };
            if ready { true } else {
                q.events.push(HostOutboundEvent { channel: channel.into(), payload: payload.clone() });
                false
            }
        };
        if immediate {
            let _ = self.emit_event(channel, &payload);
        }
        Ok(())
    }

    pub fn reset_renderer_subscriptions(&self) {
        self.visibility.reset_renderer();
        let mut q = self.startup.lock();
        q.web_link_ready = false;
        q.activation_ready = false;
    }

    pub fn queued_startup_targets_len(&self) -> usize { self.startup.lock().events.len() }

    pub fn with_context(mut self, ctx: HostPortContext) -> Self {
        let tx = ctx.outbound_tx.clone();
        let actions = ctx.window_actions.clone();
        self.preview.set_menu_handler(move |command| {
            if tx.try_send(HostOutboundEvent {
                channel: MENU_ACTION_CHANNEL.into(),
                payload: json!(command),
            }).is_ok() {
                actions.notify_outbound();
            }
        });
        self.home_dir = Some(ctx.home_dir);
        let settings = self.read_client_settings();
        let mode = settings.get("appearanceMode").unwrap_or(&settings["theme"]);
        self.dark_theme.store(theme::resolve(mode), Ordering::Release);
        self.keyring = Some(ctx.keyring);
        self.runtime_state = ctx.runtime_state;
        self.active_hwnd = ctx.active_hwnd;
        *self.outbound_tx.lock() = Some(ctx.outbound_tx);
        *self.window_actions.write() = ctx.window_actions;
        self
    }

    pub fn home_dir(&self) -> Option<&Path> {
        self.home_dir.as_deref()
    }

    pub fn bind_hwnd(&self, hwnd: Option<usize>) {
        #[cfg(windows)]
        if hwnd.is_none() {
            self.close_surface_guests();
        }
        self.active_hwnd.store(hwnd.unwrap_or(0), Ordering::Release);
        #[cfg(windows)]
        self.bind_cef_hwnd(hwnd);
        #[cfg(not(windows))]
        self.surface_pump.lock().set_hwnd(hwnd);
    }

    pub fn sidecar_gpu_args(&self) -> Vec<String> {
        let args = self.surface_pump.lock().sidecar_gpu_args(std::process::id());
        #[cfg(windows)]
        let mut args = args;
        #[cfg(windows)]
        if !args.iter().any(|arg| arg == "--adapter-luid") {
            use crate::underlay_host::underlay_dcomp::{format_adapter_luid_args, query_host_adapter_luid};
            args.extend(format_adapter_luid_args(query_host_adapter_luid(Some(self.current_hwnd()))));
        }
        args
    }

    fn current_hwnd(&self) -> usize {
        self.active_hwnd.load(Ordering::Acquire)
    }

    fn settings_path(&self) -> Option<PathBuf> {
        self.home_dir.as_ref().map(|h| h.join("userdata").join("client-settings.json"))
    }
}

impl LiveDesktopHostPort {
    pub(crate) fn read_client_settings(&self) -> Value {
        let Some(path) = self.settings_path() else {
            return Value::Null;
        };
        read_client_settings_file(&path)
    }

    fn write_client_settings(&self, payload: &Value) -> Result<Value, IpcError> {
        let Some(path) = self.settings_path() else {
            return Ok(payload.clone());
        };
        write_client_settings_atomic(&path, payload).map_err(|message| IpcError::Host {
            channel: SET_CLIENT_SETTINGS_CHANNEL.into(),
            message,
        })?;
        self.snap_shot.configure(payload.get("settings").unwrap_or(payload));
        Ok(payload.clone())
    }

    fn read_connection_catalog(&self) -> Value {
        self.keyring
            .as_ref()
            .and_then(|store| store.get_connection_catalog().ok().flatten())
            .map_or(Value::Null, Value::String)
    }

    fn write_connection_catalog(&self, payload: &Value) -> Value {
        let (Some(store), Some(raw)) = (&self.keyring, payload.as_str()) else {
            return Value::Bool(false);
        };
        Value::Bool(store.set_connection_catalog(raw).is_ok())
    }

    fn build_snap_shot_state(&self) -> Value {
        self.snap_shot.state(&self.read_client_settings())
    }
}

#[path = "host_port/settings_store.rs"]
mod settings_store;
pub use settings_store::{read_client_settings_file, write_client_settings_atomic};

#[path = "ssh_target.rs"]
mod ssh_target;
pub use ssh_target::ssh_askpass;
#[path = "wsl_backend.rs"]
mod wsl_backend;
#[path = "chat_browser.rs"]
mod chat_browser;
#[path = "system_permissions.rs"]
mod system_permissions;

impl DesktopHostPort for LiveDesktopHostPort {
    fn read_sync_getter(&self, channel: &str) -> Result<Value, IpcError> {
        match channel {
            GET_APP_BRANDING_CHANNEL => Ok(json!({
                "baseName": "Co-op Code", "stageLabel": "Beta", "displayName": "Co-op Code"
            })),
            GET_SYSTEM_LOCALE_CHANNEL => Ok(win32_dialogs::detect_system_locale()
                .map_or(Value::Null, Value::String)),
            GET_PREFERRED_SYSTEM_LANGUAGES_CHANNEL => {
                let locale = win32_dialogs::detect_system_locale().unwrap_or_else(|| String::from("en-US"));
                Ok(json!([locale]))
            }
            GET_PRIMARY_PASTE_ENABLED_CHANNEL => Ok(Value::Bool(true)),
            GET_WINDOW_FULLSCREEN_STATE_CHANNEL => Ok(Value::Bool(self.fullscreen.load(Ordering::Acquire))),
            GET_LOCAL_ENVIRONMENT_BOOTSTRAPS_CHANNEL => Ok(Value::Array(self.runtime_state.read().bootstraps_json())),
            GET_LOCAL_ENVIRONMENT_ENABLED_CHANNEL => Ok(Value::Bool(true)),
            _ => Ok(Value::Null),
        }
    }

    fn invoke_host(&self, channel: &str, payload: &Value) -> Result<Value, IpcError> {
        #[cfg(windows)]
        if (channel == PREVIEW_SET_SHOWN_CHANNEL || crate::preview_ipc::supports(channel))
            && self.cef_preview_active()
        {
            if channel == PREVIEW_SET_SHOWN_CHANNEL {
                return self.cef_slot(payload);
            }
            if !matches!(channel, PREVIEW_SET_FORWARDED_SHORTCUTS_CHANNEL | PREVIEW_SET_ANNOTATION_THEME_CHANNEL)
            {
                return self.cef_command(channel, payload);
            }
        }
        #[cfg(windows)]
        if payload["nativeSlot"] == true && (channel == PREVIEW_SET_SHOWN_CHANNEL || crate::preview_ipc::supports(channel)) {
            return self.surface_command(channel, payload);
        }
        if crate::preview_ipc::supports(channel) {
            return self.preview.invoke(channel, payload, self.home_dir.as_deref(), |ch,data|self.emit_event(ch,data));
        }
        match channel {
            #[cfg(windows)]
            CONTEXT_MENU_CHANNEL => win32_dialogs::menu::show(self.current_hwnd(), payload, self.dark_theme.load(Ordering::Acquire))
                .map_err(|message| IpcError::Host { channel: channel.into(), message }),
            #[cfg(not(windows))]
            CONTEXT_MENU_CHANNEL => Err(IpcError::Host {
                channel: channel.into(),
                message: "unsupported desktop operation: native context menu is only available on Windows".into(),
            }),
            GET_LOCAL_ENVIRONMENT_BEARER_TOKEN_CHANNEL => {
                let state = self.runtime_state.read();
                let token = if !state.bearer_token.is_empty() {
                    state.bearer_token.clone()
                } else {
                    state.bootstrap_token.clone()
                };
                Ok(Value::String(token))
            }
            READ_LOCAL_ENVIRONMENT_BOOTSTRAPS_CHANNEL => {
                Ok(Value::Array(self.runtime_state.read().bootstraps_json()))
            }
            GET_HOST_ENVIRONMENT_ID_CHANNEL => {
                Ok(Value::String(self.runtime_state.read().environment_id.clone()))
            }
            GET_CLIENT_SETTINGS_CHANNEL => Ok(self.read_client_settings()),
            SET_CLIENT_SETTINGS_CHANNEL => self.write_client_settings(payload),
            GET_CONNECTION_CATALOG_CHANNEL => Ok(self.read_connection_catalog()),
            SET_CONNECTION_CATALOG_CHANNEL => Ok(self.write_connection_catalog(payload)),
            REVEAL_WINDOW_CHANNEL => {
                self.window_actions.read().reveal_window();
                Ok(Value::Bool(true))
            }
            SET_THEME_CHANNEL => {
                self.update_theme(theme::resolve(payload));
                Ok(Value::Bool(true))
            }
            SYNC_HTML_FULLSCREEN_CHANNEL => {
                // The bridge installs its hidden-state listener before the initial sync.
                self.visibility_ready();
                let fs_on = payload.as_bool().unwrap_or(false);
                let changed = self.fullscreen.swap(fs_on, Ordering::AcqRel) != fs_on;
                self.window_actions.read().set_fullscreen(fs_on);
                if changed {
                    let _ = self.emit_event(WINDOW_FULLSCREEN_STATE_CHANNEL, &Value::Bool(fs_on));
                }
                Ok(Value::Bool(fs_on))
            }
            PICK_FOLDER_CHANNEL => {
                let title = payload.get("title").and_then(Value::as_str);
                Ok(win32_dialogs::pick_folder(self.current_hwnd(), title)
                    .map_or(Value::Null, Value::String))
            }
            PICK_PROJECT_FAVICON_CHANNEL => {
                let picked = win32_dialogs::pick_files(
                    self.current_hwnd(),
                    Some("Select Project Icon"),
                    &[("Images (*.png;*.svg;*.ico;*.jpg;*.webp)", "*.png;*.svg;*.ico;*.jpg;*.webp")],
                    false,
                );
                Ok(picked.into_iter().next().map_or(Value::Null, Value::String))
            }
            PICK_THEME_FILES_CHANNEL => {
                let picked = win32_dialogs::pick_files(
                    self.current_hwnd(),
                    Some("Import Theme Files"),
                    &[("JSON Themes (*.json)", "*.json")],
                    true,
                );
                if picked.is_empty() {
                    return Ok(Value::Null);
                }
                let rows: Vec<Value> = picked
                    .into_iter()
                    .filter_map(|p| {
                        let content = fs::read_to_string(&p).ok()?;
                        let name = std::path::Path::new(&p)
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| p.clone());
                        Some(json!({ "name": name, "path": p, "content": content }))
                    })
                    .collect();
                Ok(Value::Array(rows))
            }
            OPEN_EXTERNAL_CHANNEL => {
                let url = payload.as_str().or_else(|| payload.get("url").and_then(Value::as_str)).unwrap_or("");
                Ok(Value::Bool(win32_dialogs::open_external(url)))
            }
            OPEN_SYSTEM_SETTINGS_CHANNEL | CHECK_SYSTEM_PERMISSION_CHANNEL =>
                system_permissions::check(payload, channel == OPEN_SYSTEM_SETTINGS_CHANNEL)
                    .map_err(|message| IpcError::Host { channel: channel.into(), message }),
            PREVIEW_REVEAL_ARTIFACT_CHANNEL => {
                let path = payload.get("path").and_then(Value::as_str).or_else(|| payload.as_str()).unwrap_or("");
                Ok(Value::Bool(win32_dialogs::show_in_folder(path)))
            }
            PASTE_AS_TEXT_CHANNEL => {
                Ok(win32_dialogs::read_clipboard_text().map_or(Value::Null, Value::String))
            }
            PREVIEW_COPY_ARTIFACT_CHANNEL => {
                let path = payload.get("path").and_then(Value::as_str).unwrap_or("");
                Ok(Value::Bool(!path.is_empty() && win32_dialogs::write_clipboard_text(path)))
            }
            _ => self.invoke_host_secondary(channel, payload),
        }
    }

    fn handle_one_way(&self, channel: &str, payload: &Value) -> Result<(), IpcError> {
        #[cfg(windows)]
        if channel == CHAT_ZOOM_CHANNEL { return self.zoom_chat(payload); }
        tracing::debug!(channel, ?payload, "desktop one-way IPC");
        Ok(())
    }

    fn emit_event(&self, channel: &str, payload: &Value) -> Result<(), IpcError> {
        if let Some(tx) = self.outbound_tx.lock().as_ref() {
            if tx.try_send(HostOutboundEvent {
                channel: channel.to_owned(),
                payload: payload.clone(),
            }).is_err() {
                tracing::warn!(channel, "desktop outbound event queue full; dropping event");
            }
            self.window_actions.read().notify_outbound();
        }
        Ok(())
    }

    fn invoke_desktop_os(&self, channel: &str, payload: &Value) -> Result<Value, IpcError> {
        match channel {
            SET_WINDOW_CONTROLS_APPEARANCE_CHANNEL => {
                if let Some(bg) = payload["backgroundColor"].as_str()
                    && let Ok(argb) = crate::tray_window::parse_hex_rgb(bg)
                {
                    let dark = coop_ffi_desktop_os::relative_luminance(argb)
                        < coop_ffi_desktop_os::TITLEBAR_LUMINANCE_THRESHOLD;
                    self.update_theme(dark);
                } else if let Some(color) = payload["symbolColor"].as_str()
                    && let Ok(argb) = crate::tray_window::parse_hex_rgb(color)
                {
                    let dark = coop_ffi_desktop_os::relative_luminance(argb)
                        >= coop_ffi_desktop_os::TITLEBAR_LUMINANCE_THRESHOLD;
                    self.update_theme(dark);
                } else if payload.is_string() {
                    self.update_theme(theme::resolve(payload));
                }
                Ok(payload.clone())
            }
            GET_SNAP_SHOT_STATE_CHANNEL => Ok(self.build_snap_shot_state()),
            LIST_PENDING_SNAP_SHOTS_CHANNEL | CHECK_SNAP_SHOT_SHORTCUT_CHANNEL
            | REQUEST_SNAP_SHOT_PERMISSIONS_CHANNEL | SETUP_SNAP_SHOT_CHANNEL
            | SET_SNAP_SHOT_SHORTCUT_SUPPRESSED_CHANNEL | READ_SNAP_SHOT_CHANNEL
            | ACKNOWLEDGE_SNAP_SHOT_CHANNEL => self.snap_shot.invoke(
                self.home_dir(), &self.read_client_settings(), channel, payload
            ),
            _ => Err(IpcError::Host {
                channel: channel.into(), message: "unsupported desktop operation".into(),
            }),
        }
    }

    fn invoke_extension(&self, channel: &str, payload: &Value) -> Result<Value, IpcError> {
        if channel == "Coop.osrSurfaceFrame"
            || payload.get("method").and_then(Value::as_str) == Some("Coop.osrSurfaceFrame")
        {
            #[cfg(windows)]
            let imported = self.cef_frame(payload)?;
            #[cfg(not(windows))]
            let imported = self.surface_pump.lock().ingest_cdp_event_direct(payload)?;
            return Ok(json!({ "ok": true, "imported": imported }));
        }
        match channel {
            PREVIEW_IMPORT_SOURCES_CHANNEL => Ok(Value::Array(Vec::new())),
            PREVIEW_IMPORT_COOKIES_CHANNEL => Err(IpcError::Host {
                channel: channel.into(), message: "Browser cookie import is unavailable for this profile".into(),
            }),
            _ => Err(IpcError::Host {
                channel: channel.into(), message: "unsupported desktop operation".into(),
            }),
        }
    }
}

impl LiveDesktopHostPort {
    fn invoke_host_secondary(&self, channel: &str, payload: &Value) -> Result<Value, IpcError> {
        match channel {
            PREVIEW_SET_SHOWN_CHANNEL => {
                self.surface_pump.lock().apply_slot_payload(payload).map_err(|e| IpcError::Host {
                    channel: channel.into(),
                    message: e.to_string(),
                })?;
                Ok(json!({ "ok": true, "sidecarGpuArgs": self.sidecar_gpu_args() }))
            }
            PREVIEW_GET_CONFIG_CHANNEL if payload["action"] == "saveChatLayout" => {
                let Some(home) = self.home_dir() else {return Ok(Value::Null)};
                let layout = &payload["layout"];
                if !layout.is_object() || layout.to_string().len()>262144
                    || !layout["coop.chat.tabs.v1"].is_array() || !layout["coop.chat.sites.v3"].is_array()
                {
                    return Err(IpcError::InvalidPayload {channel:channel.into(),reason:"Invalid chat layout".into()});
                }
                write_client_settings_atomic(&home.join("userdata/chat-layout.json"),layout)
                    .map_err(|message| IpcError::Host {channel:channel.into(),message})?;
                Ok(Value::Null)
            }
            PREVIEW_GET_CONFIG_CHANNEL => {
                let profile = payload
                    .get("profileId")
                    .and_then(Value::as_str)
                    .unwrap_or("default");
                Ok(json!({
                    "partition": format!("persist:preview-{profile}"),
                    "webPreferences": "contextIsolation=false,sandbox=true",
                    "preloadUrl": Value::Null,
                }))
            }
            GET_WSL_STATE_CHANNEL | SET_WSL_BACKEND_ENABLED_CHANNEL | SET_WSL_DISTRO_CHANNEL
            | SET_WSL_ONLY_CHANNEL => self.wsl_ipc(channel, payload),
            ENSURE_SSH_ENVIRONMENT_CHANNEL | DISCONNECT_SSH_ENVIRONMENT_CHANNEL
            | FETCH_SSH_ENVIRONMENT_DESCRIPTOR_CHANNEL | FETCH_SSH_SESSION_STATE_CHANNEL
            | BOOTSTRAP_SSH_BEARER_SESSION_CHANNEL | RESOLVE_SSH_PASSWORD_PROMPT_CHANNEL =>
                self.ssh_ipc(channel, payload),
            PORT_FORWARD_START_CHANNEL | PORT_FORWARD_STOP_CHANNEL | PORT_FORWARD_LIST_CHANNEL | PORT_FORWARD_SHARES_LOOPBACK_CHANNEL => self.ssh_ipc(channel,payload),
            PROBE_REMOTE_EDITORS_CHANNEL => Ok(serde_json::json!(coop_server_runtime::editors::available(true))),
            CLI_COMMAND_GET_STATE_CHANNEL
            | CLI_COMMAND_INSTALL_CHANNEL
            | CLI_COMMAND_UNINSTALL_CHANNEL
            | CLI_COMMAND_ADD_TO_PATH_CHANNEL => crate::cli_install::dispatch(channel, payload)
                .map_err(|message| IpcError::Host { channel: channel.into(), message }),
            SET_NOTIFICATION_BADGE_CHANNEL => crate::notification_badge::update(self.current_hwnd(), payload)
                .map_err(|reason| IpcError::InvalidPayload { channel: channel.into(), reason: reason.into() }),
            SHOW_THREAD_NOTIFICATION_CHANNEL | DISMISS_THREAD_NOTIFICATION_CHANNEL =>
                self.thread_notification(channel, payload),
            MANAGE_LOCAL_SKILLS_CHANNEL => {
                let home = self.home_dir.as_deref().ok_or_else(|| IpcError::Host {
                    channel: channel.into(), message: "desktop storage unavailable".into(),
                })?;
                let environment = self.runtime_state.read().environment_id.clone();
                crate::local_skills::manage(home, &environment, payload)
                    .map_err(|message| IpcError::Host { channel: channel.into(), message })
            }
            TEST_CHAT_BROWSER_PROXY_CHANNEL => chat_browser::test(payload)
                .map_err(|message| IpcError::Host { channel: channel.into(), message }),
            DETECT_CHAT_BROWSER_PROXY_CHANNEL => chat_browser::detect(payload)
                .map_err(|message| IpcError::Host { channel: channel.into(), message }),
            CLEAR_CHAT_SITE_DATA_CHANNEL => chat_browser::clear(self.home_dir.as_deref(), payload)
                .map_err(|message| IpcError::Host { channel: channel.into(), message }),
            TO_LOCAL_BACKEND_PATH_CHANNEL => {
                // Only the native primary backend is advertised by bootstraps_json.
                if payload["backendId"] != crate::boot_paths::PRIMARY_LOCAL_ENVIRONMENT_ID
                    || self.runtime_state.read().bound_port == 0
                {
                    return Ok(Value::Null);
                }
                Ok(payload["path"].as_str().map_or(Value::Null, |p| json!(p)))
            }
            WEB_LINK_READY_CHANNEL | DESKTOP_APP_ACTIVATION_READY_CHANNEL => {
                let (is_ready, is_link) = (payload == true, channel == WEB_LINK_READY_CHANNEL);
                if is_ready { self.visibility_ready(); }
                let target = if is_link { WEB_LINK_OPEN_CHANNEL } else { DESKTOP_APP_ACTIVATION_REQUEST_CHANNEL };
                let drained: Vec<_> = {
                    let mut q = self.startup.lock();
                    if is_link { q.web_link_ready = is_ready; } else { q.activation_ready = is_ready; }
                    if is_ready { q.events.extract_if(.., |e| e.channel == target).map(|e| e.payload).collect() } else { Vec::new() }
                };
                for p in drained { self.emit_event(target, &p)?; }
                Ok(Value::Null)
            }
            DESKTOP_APP_ACTIVATION_COMPLETE_CHANNEL => Ok(Value::Null),
            _ => Err(IpcError::Host {
                channel: channel.into(), message: "unsupported desktop operation".into(),
            }),
        }
    }
}
