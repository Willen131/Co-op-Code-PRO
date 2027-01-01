//! desktop:* IPC router with sender/origin guard and subsystem dispatch
//! Rejects non-main frames and untrusted origins; exports exact channel sentinel

use std::sync::Arc;

pub use coop_contracts::generated::ipc_channels::*;
use coop_extension_mgr::{BrowserEngineKind, EngineSnapshot, HotSwapController, HotSwapOutcome,
    ManifestVerifier, EMBEDDED_BROWSER_CEF_ID};
use coop_ffi_desktop_os::{
    CAPTURE_MAX_HEIGHT, CAPTURE_MAX_WIDTH, DesktopOrigin, DesktopOsError, GetAssertionRequest,
    MakeCredentialRequest, NativeWebAuthnBridgePort, TITLEBAR_HEIGHT_DIP, TitlebarAppearance,
    UIA_MAX_NODES, UIA_MAX_UTF8_BYTES, calculate_bitrate, symbol_rgb,
};
use coop_preview_engine::operations::Ipc as PreviewIpc;
use coop_preview_engine::preflight::PREFLIGHT_BUDGET;
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::num::NonZeroU32;
use thiserror::Error;

pub use crate::bridge_script::{
    BROWSER_ENGINE_STATE_CHANGE_CHANNEL, PREFLIGHT_STATUS_CHANGE_CHANNEL,
};

pub const TRUSTED_ORIGINS: &[&str] = &[
    "coop-code://app",
    "coop-code-dev://app",
    "http://coop-code.localhost",
    "coop-code://localhost",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum IpcTransport {
    SyncGetter,
    AsyncInvoke,
    OneWaySend,
    PushEvent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum IpcSubsystem {
    PreviewEngine,
    ExtensionMgr,
    DesktopOs,
    HostService,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IpcRouteMeta {
    pub channel: &'static str,
    pub transport: IpcTransport,
    pub subsystem: IpcSubsystem,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IpcSenderContext {
    pub origin: String,
    pub is_main_frame: bool,
    pub window_label: String,
}

impl IpcSenderContext {
    pub fn main_frame(origin: impl Into<String>) -> Self {
        Self {
            origin: origin.into(),
            is_main_frame: true,
            window_label: "main".to_owned(),
        }
    }

    pub fn subframe(origin: impl Into<String>) -> Self {
        Self {
            origin: origin.into(),
            is_main_frame: false,
            window_label: "main".to_owned(),
        }
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum IpcError {
    #[error("untrusted IPC sender: {reason}")]
    UntrustedSender { reason: String },
    #[error("unknown IPC channel: {channel}")]
    UnknownChannel { channel: String },
    #[error("IPC transport mismatch on `{channel}`: expected {expected:?}, got {actual:?}")]
    TransportMismatch {
        channel: String,
        expected: IpcTransport,
        actual: IpcTransport,
    },
    #[error("invalid IPC payload on `{channel}`: {reason}")]
    InvalidPayload { channel: String, reason: String },
    #[error("desktop OS error on `{channel}`: {message}")]
    DesktopOs { channel: String, message: String },
    #[error("extension manager error on `{channel}`: {message}")]
    Extension { channel: String, message: String },
    #[error("host handler error on `{channel}`: {message}")]
    Host { channel: String, message: String },
}

pub fn is_trusted_origin(raw: &str) -> bool {
    let trimmed = raw.trim();
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') || authority.contains(':') {
        return false;
    }
    let scheme_lc = scheme.to_ascii_lowercase();
    let auth_lc = authority.to_ascii_lowercase();
    matches!(
        (scheme_lc.as_str(), auth_lc.as_str()),
        ("coop-code", "app")
            | ("coop-code-dev", "app")
            | ("http", "coop-code.localhost")
            | ("coop-code", "localhost")
    )
}

pub fn validate_sender(sender: &IpcSenderContext) -> Result<(), IpcError> {
    if !sender.is_main_frame {
        return Err(IpcError::UntrustedSender {
            reason: "IPC rejected from non-main frame".to_owned(),
        });
    }
    if !is_trusted_origin(&sender.origin) {
        return Err(IpcError::UntrustedSender {
            reason: format!("untrusted origin `{}`", sender.origin),
        });
    }
    Ok(())
}

pub fn classify_route(channel: &str) -> Option<IpcRouteMeta> {
    let static_channel = ALL_DESKTOP_IPC_CHANNELS.iter().copied().find(|c| *c == channel)?;
    let (transport, subsystem) = match static_channel {
        // 7 synchronous pre-hydrated getters
        GET_APP_BRANDING_CHANNEL | GET_SYSTEM_LOCALE_CHANNEL
        | GET_PREFERRED_SYSTEM_LANGUAGES_CHANNEL | GET_PRIMARY_PASTE_ENABLED_CHANNEL
        | GET_WINDOW_FULLSCREEN_STATE_CHANNEL | GET_LOCAL_ENVIRONMENT_BOOTSTRAPS_CHANNEL
        | GET_LOCAL_ENVIRONMENT_ENABLED_CHANNEL => (IpcTransport::SyncGetter, IpcSubsystem::HostService),

        // 3 one-way renderer -> main sends
        SET_CHAT_WORKSPACE_CHANNEL | CHAT_ZOOM_CHANNEL | MAC_PERMISSION_HELPER_CHANNEL => {
            (IpcTransport::OneWaySend, IpcSubsystem::HostService)
        }

        // Non-preview host/os push events
        SNAP_SHOT_EVENT_CHANNEL => (IpcTransport::PushEvent, IpcSubsystem::DesktopOs),
        CHAT_ZOOM_CHANGED_CHANNEL | CHAT_POPUP_CHANGED_CHANNEL | MENU_ACTION_CHANNEL
        | THREAD_NOTIFICATION_ACTIVATED_CHANNEL | THREAD_NOTIFICATION_FAILED_CHANNEL
        | WEB_LINK_OPEN_CHANNEL | QUIT_SHORTCUT_CHANNEL | TRACKPAD_SCROLL_BEGIN_CHANNEL
        | TRACKPAD_SCROLL_END_CHANNEL | WINDOW_FULLSCREEN_STATE_CHANNEL | WINDOW_HIDDEN_STATE_CHANNEL
        | DESKTOP_APP_ACTIVATION_REQUEST_CHANNEL | LOCAL_ENVIRONMENT_BOOTSTRAPS_CHANGED_CHANNEL
        | NATIVE_RESUME_CHANNEL
        | SSH_PASSWORD_PROMPT_CHANNEL | SSH_PASSWORD_PROMPT_SETTLED_CHANNEL
        | PORT_FORWARD_CHANGE_CHANNEL => (IpcTransport::PushEvent, IpcSubsystem::HostService),

        // 2 extension manager cookie import invokes
        PREVIEW_IMPORT_SOURCES_CHANNEL | PREVIEW_IMPORT_COOKIES_CHANNEL => {
            (IpcTransport::AsyncInvoke, IpcSubsystem::ExtensionMgr)
        }

        // 13 Desktop OS / SnapShot / titlebar invokes
        SET_WINDOW_CONTROLS_APPEARANCE_CHANNEL | SETUP_SNAP_SHOT_CHANNEL
        | PREVIEW_SNAP_SHOT_CONFIG_CHANNEL | APPLY_SNAP_SHOT_CONFIG_CHANNEL
        | REQUEST_SNAP_SHOT_PERMISSIONS_CHANNEL | GET_SNAP_SHOT_STATE_CHANNEL
        | CHECK_SNAP_SHOT_SHORTCUT_CHANNEL | SET_SNAP_SHOT_SHORTCUT_SUPPRESSED_CHANNEL
        | LIST_PENDING_SNAP_SHOTS_CHANNEL | READ_SNAP_SHOT_CHANNEL
        | SET_SNAP_SHOT_ANIMATION_DESTINATION_CHANNEL | DISMISS_SNAP_SHOT_ANIMATION_CHANNEL
        | ACKNOWLEDGE_SNAP_SHOT_CHANNEL => (IpcTransport::AsyncInvoke, IpcSubsystem::DesktopOs),

        other => match preview_ipc_from_channel(other) {
            Some(op) if op.is_push() => (IpcTransport::PushEvent, IpcSubsystem::PreviewEngine),
            Some(_) => (IpcTransport::AsyncInvoke, IpcSubsystem::PreviewEngine),
            None => (IpcTransport::AsyncInvoke, IpcSubsystem::HostService),
        },
    };
    Some(IpcRouteMeta {
        channel: static_channel,
        transport,
        subsystem,
    })
}

pub fn all_routes() -> Vec<IpcRouteMeta> {
    ALL_DESKTOP_IPC_CHANNELS
        .iter()
        .filter_map(|ch| classify_route(ch))
        .collect()
}

pub fn preview_ipc_from_channel(channel: &str) -> Option<PreviewIpc> {
    serde_json::from_value(Value::String(channel.to_owned())).ok()
}

pub trait DesktopHostPort: Send + Sync {
    fn read_sync_getter(&self, channel: &str) -> Result<Value, IpcError>;
    fn invoke_host(&self, channel: &str, payload: &Value) -> Result<Value, IpcError>;
    fn handle_one_way(&self, channel: &str, payload: &Value) -> Result<(), IpcError>;
    fn emit_event(&self, channel: &str, payload: &Value) -> Result<(), IpcError>;
    fn invoke_desktop_os(&self, channel: &str, payload: &Value) -> Result<Value, IpcError>;
    fn invoke_extension(&self, channel: &str, payload: &Value) -> Result<Value, IpcError>;
}

pub struct DesktopIpcRouter {
    host: Arc<dyn DesktopHostPort>,
    hot_swap: Option<Arc<HotSwapController>>,
    extensions_dir: Option<std::path::PathBuf>,
    download_cancel: Mutex<Option<coop_extension_mgr::DownloadCancelToken>>,
    webauthn: Option<Arc<dyn NativeWebAuthnBridgePort + Send + Sync>>,
    runtime_origin: RwLock<Option<String>>,
}

impl DesktopIpcRouter {
    pub fn new(host: Arc<dyn DesktopHostPort>) -> Self {
        Self {
            host,
            hot_swap: None,
            extensions_dir: None,
            download_cancel: Mutex::new(None),
            webauthn: None,
            runtime_origin: RwLock::new(None),
        }
    }

    pub fn set_runtime_origin(&self, origin: Option<String>) {
        *self.runtime_origin.write() = origin.map(|s| s.trim_end_matches('/').to_ascii_lowercase());
    }

    pub fn hot_swap(&self) -> Option<&Arc<HotSwapController>> {
        self.hot_swap.as_ref()
    }

    pub fn with_hot_swap(mut self, controller: Arc<HotSwapController>) -> Self {
        self.hot_swap = Some(controller);
        self
    }

    pub fn with_extensions_dir(mut self, dir: std::path::PathBuf) -> Self {
        self.extensions_dir = Some(dir);
        self
    }

    pub fn with_webauthn(mut self, bridge: Arc<dyn NativeWebAuthnBridgePort + Send + Sync>) -> Self {
        self.webauthn = Some(bridge);
        self
    }

    pub(crate) fn validate_router_sender(&self, sender: &IpcSenderContext) -> Result<(), IpcError> {
        if !sender.is_main_frame {
            return Err(IpcError::UntrustedSender {
                reason: "IPC rejected from non-main frame".to_owned(),
            });
        }
        if is_trusted_origin(&sender.origin) {
            return Ok(());
        }
        let normalized = sender.origin.trim().trim_end_matches('/').to_ascii_lowercase();
        if self.runtime_origin.read().as_deref() == Some(normalized.as_str()) {
            return Ok(());
        }
        Err(IpcError::UntrustedSender {
            reason: format!("untrusted origin `{}`", sender.origin),
        })
    }

    pub fn dispatch_sync(&self, sender: &IpcSenderContext, channel: &str) -> Result<Value, IpcError> {
        self.validate_router_sender(sender)?;
        Self::require_transport(channel, IpcTransport::SyncGetter)?;
        self.host.read_sync_getter(channel)
    }

    pub fn dispatch_send(&self, sender: &IpcSenderContext, channel: &str, payload: &Value) -> Result<(), IpcError> {
        self.validate_router_sender(sender)?;
        Self::require_transport(channel, IpcTransport::OneWaySend)?;
        self.host.handle_one_way(channel, payload)
    }

    pub fn emit_push(&self, channel: &str, payload: &Value) -> Result<(), IpcError> {
        if !matches!(channel, PREFLIGHT_STATUS_CHANGE_CHANNEL | BROWSER_ENGINE_STATE_CHANGE_CHANNEL) {
            Self::require_transport(channel, IpcTransport::PushEvent)?;
        }
        self.host.emit_event(channel, payload)
    }

    pub fn dispatch_invoke(&self, sender: &IpcSenderContext, channel: &str, payload: &Value) -> Result<Value, IpcError> {
        self.validate_router_sender(sender)?;
        let meta = Self::require_transport(channel, IpcTransport::AsyncInvoke)?;
        if sender.window_label != "main"
            && matches!(channel, SHOW_THREAD_NOTIFICATION_CHANNEL | DISMISS_THREAD_NOTIFICATION_CHANNEL)
        {
            return Err(IpcError::UntrustedSender {
                reason: "Thread notifications require the main window".into(),
            });
        }
        if sender.window_label != "main" && matches!(channel,
            SETUP_SNAP_SHOT_CHANNEL | PREVIEW_SNAP_SHOT_CONFIG_CHANNEL | APPLY_SNAP_SHOT_CONFIG_CHANNEL
            | REQUEST_SNAP_SHOT_PERMISSIONS_CHANNEL | CHECK_SNAP_SHOT_SHORTCUT_CHANNEL
            | SET_SNAP_SHOT_SHORTCUT_SUPPRESSED_CHANNEL | LIST_PENDING_SNAP_SHOTS_CHANNEL
            | READ_SNAP_SHOT_CHANNEL | ACKNOWLEDGE_SNAP_SHOT_CHANNEL
            | SET_SNAP_SHOT_ANIMATION_DESTINATION_CHANNEL | DISMISS_SNAP_SHOT_ANIMATION_CHANNEL
        ) {
            return Err(IpcError::UntrustedSender { reason: "Snapshot access requires the main window".into() });
        }
        match meta.subsystem {
            IpcSubsystem::PreviewEngine => self.route_preview(channel, payload),
            IpcSubsystem::ExtensionMgr => self.host.invoke_extension(channel, payload),
            IpcSubsystem::DesktopOs => self.route_desktop_os(channel, payload),
            IpcSubsystem::HostService => self.host.invoke_host(channel, payload),
        }
    }

    pub fn hot_swap_engine(&self, target: BrowserEngineKind, force: bool) -> Result<HotSwapOutcome, IpcError> {
        self.controller()?.swap_to(target, force).map_err(engine_error)
    }

    fn controller(&self) -> Result<&HotSwapController, IpcError> {
        self.hot_swap.as_deref().ok_or_else(|| engine_error("hot-swap controller not attached"))
    }

    pub fn ingest_sidecar_surface_event<H: coop_preview_engine::underlay::CompositionHost>(
        &self,
        surface: &mut coop_preview_engine::underlay::Surface<H>,
        event_json: &Value,
        dmabuf_sock_fd: Option<i32>,
    ) -> Result<bool, IpcError> {
        crate::underlay_host::ingest_sidecar_surface_event(surface, event_json, dmabuf_sock_fd)
    }

    fn webauthn_call<T>(
        &self, sender: &IpcSenderContext, origin: DesktopOrigin, channel: &str,
        call: impl FnOnce(&dyn NativeWebAuthnBridgePort) -> Result<T, DesktopOsError>,
    ) -> Result<T, IpcError> {
        validate_sender(sender)?;
        if origin.as_str() != sender.origin {
            return Err(IpcError::UntrustedSender { reason: DesktopOsError::InvalidOrigin.to_string() });
        }
        self.webauthn.as_deref()
            .ok_or_else(|| DesktopOsError::PlatformUnsupported { capability: "webauthn".into() })
            .and_then(|bridge| call(bridge))
            .map_err(|err| IpcError::DesktopOs { channel: channel.into(), message: err.to_string() })
    }

    pub fn dispatch_webauthn_create(
        &self, sender: &IpcSenderContext, request: &MakeCredentialRequest,
    ) -> Result<coop_ffi_desktop_os::WebAuthnAttestation, IpcError> {
        self.webauthn_call(sender, request.request.origin, "webauthn:create", |bridge| {
            bridge.make_credential(request)
        })
    }

    pub fn dispatch_webauthn_get(
        &self, sender: &IpcSenderContext, request: &GetAssertionRequest,
    ) -> Result<coop_ffi_desktop_os::WebAuthnAssertion, IpcError> {
        self.webauthn_call(sender, request.request.origin, "webauthn:get", |bridge| {
            bridge.get_assertion(request)
        })
    }

    pub fn last_engine_snapshot(&self) -> Option<EngineSnapshot> {
        self.hot_swap.as_ref().and_then(|c| c.last_snapshot())
    }

    fn require_transport(channel: &str, expected: IpcTransport) -> Result<IpcRouteMeta, IpcError> {
        let Some(meta) = classify_route(channel) else {
            return Err(IpcError::UnknownChannel { channel: channel.to_owned() });
        };
        if meta.transport != expected {
            return Err(IpcError::TransportMismatch {
                channel: channel.to_owned(), expected, actual: meta.transport,
            });
        }
        Ok(meta)
    }

    fn route_preview(&self, channel: &str, payload: &Value) -> Result<Value, IpcError> {
        let Some(op) = preview_ipc_from_channel(channel) else {
            return Err(IpcError::UnknownChannel { channel: channel.to_owned() });
        };
        match op {
            PreviewIpc::CreateTab | PreviewIpc::CloseTab => {
                required_str(channel, payload, "tabId")?;
                self.host.invoke_host(channel, payload)
            }
            PreviewIpc::SetShown if payload.get("occlusionRects").is_some() || payload.get("rect").is_some() => {
                self.host.invoke_host(channel, payload)?;
                Ok(json!({"ok": true}))
            }
            PreviewIpc::GetConfig => {
                match payload["action"].as_str() {
                    Some("retryPreflight") => return extension_ipc::retry_preflight(),
                    Some("hotSwapEngine") => {
                        let target = match required_str(channel, payload, "engine")? {
                            "system" | "system-webview" => BrowserEngineKind::SystemWebView,
                            "cef-sidecar" => BrowserEngineKind::CefSidecar,
                            _ => return Err(IpcError::InvalidPayload {
                                channel: channel.into(), reason: "unknown browser engine".into(),
                            }),
                        };
                        let force = payload["force"] == true;
                        if let HotSwapOutcome::RequiresUserConfirmation { dirty_tab_ids } =
                            self.hot_swap_engine(target, force)?
                        {
                            return Err(engine_error(coop_extension_mgr::ExtensionError::RequiresUserConfirmation { dirty_tab_ids }));
                        }
                        return Ok(self.browser_engine_state());
                    }
                    Some("uninstallSidecar") => {
                        self.controller()?.uninstall_zero_residue().map_err(engine_error)?;
                        return Ok(self.browser_engine_state());
                    }
                    Some("cancelDownload") => {
                        if let Some(tok) = self.download_cancel.lock().take() { tok.cancel(); }
                        return Ok(self.browser_engine_state());
                    }
                    Some("downloadSidecar") if self.extensions_dir.is_some() => {
                        let tok = coop_extension_mgr::DownloadCancelToken::new();
                        *self.download_cancel.lock() = Some(tok.clone());
                        let res = extension_ipc::download_sidecar_blocking(self.extensions_dir.as_deref().unwrap_or_else(|| std::path::Path::new("")), payload, tok);
                        *self.download_cancel.lock() = None;
                        res?;
                        return Ok(self.browser_engine_state());
                    }
                    Some("pickOfflineBundle") => {
                        return Ok(extension_ipc::pick_offline_bundle_path()
                            .map_or(Value::Null, |p| json!({ "archivePath": p })));
                    }
                    Some("importOfflineBundle") if self.extensions_dir.is_some() => {
                        if let Some(ref dir) = self.extensions_dir {
                            let _ = extension_ipc::import_offline_bundle_blocking(dir, payload)?;
                            return Ok(self.browser_engine_state());
                        }
                    }
                    None if payload["query"] == "browserEngine" => return Ok(self.browser_engine_state()),
                    _ => {}
                }
                let mut cfg = self.host.invoke_host(channel, payload)?;
                if let Some(obj) = cfg.as_object_mut() {
                    obj.insert("engine".into(), json!(if self.cef_active() { "cef-sidecar" } else { "system-webview" }));
                    obj.insert("preflightBudgetMs".into(), json!(PREFLIGHT_BUDGET.as_millis() as u64));
                }
                Ok(cfg)
            }
            PreviewIpc::RecordingStart => {
                let width = payload.get("width").and_then(Value::as_u64).unwrap_or(1280) as u32;
                let height = payload.get("height").and_then(Value::as_u64).unwrap_or(720) as u32;
                let fps = payload.get("fps").and_then(Value::as_u64).unwrap_or(30) as u32;
                let bitrate = calculate_bitrate(width, height, fps);
                let mut enriched = payload.clone();
                if let Some(obj) = enriched.as_object_mut() {
                    obj.insert("bitrateBps".to_owned(), json!(bitrate));
                }
                self.host.invoke_host(channel, &enriched)
            }
            _ => self.host.invoke_host(channel, payload),
        }
    }

    pub(crate) fn cef_active(&self) -> bool {
        self.hot_swap.as_ref().is_some_and(|c| c.active_engine() == BrowserEngineKind::CefSidecar)
    }

    pub fn browser_engine_state(&self) -> Value {
        let cef = self.cef_active();
        let version = self.verified_sidecar_version();
        json!({
            "activeEngine": if cef { "cef-sidecar" } else { "system" },
            "sidecarInstalled": cef || version.is_some(), "sidecarVersion": version,
            "signatureVerified": version.is_some(), "downloadProgress": null,
            "dirtyTabCount": self.last_engine_snapshot().map_or(0, |s| s.dirty_tab_ids().len()),
        })
    }

    fn verified_sidecar_version(&self) -> Option<String> {
        let root = self.extensions_dir.as_ref()?.join(EMBEDDED_BROWSER_CEF_ID).join("versions");
        let versions = std::fs::read_dir(root).ok()?;
        let verifier = ManifestVerifier::default_release().ok()?;
        versions.flatten().filter_map(|entry| {
            if !entry.file_type().ok()?.is_dir() { return None; }
            let dir = entry.path();
            let read = |name| {
                let path = dir.join(name);
                let meta = path.symlink_metadata().ok()?;
                if !meta.is_file() || meta.len() > 1024 * 1024 { return None; }
                std::fs::read(path).ok()
            };
            let verified = verifier.verify_and_parse_manifest(
                &read("manifest.json")?, &read("manifest.json.sig")?,
            ).ok()?;
            let m = verified.manifest();
            if m.id != EMBEDDED_BROWSER_CEF_ID || entry.file_name() != m.version.as_str()
                || !dir.join(&m.entry_binary).is_file() { return None; }
            Some((entry.metadata().ok()?.modified().ok()?, m.version.clone()))
        }).max().map(|(_, version)| version)
    }

    fn route_desktop_os(&self, channel: &str, payload: &Value) -> Result<Value, IpcError> {
        if channel == SET_WINDOW_CONTROLS_APPEARANCE_CHANNEL {
            let mut enriched = payload.clone();
            if let Some(hex) = payload.get("backgroundColor").and_then(Value::as_str)
                && hex.starts_with('#') && hex.len() == 7
                && hex[1..].bytes().all(|b| b.is_ascii_hexdigit())
                && let Ok(argb) = crate::tray_window::parse_hex_rgb(hex)
                && let Some(width) = NonZeroU32::new(138)
            {
                let appearance = TitlebarAppearance {
                    bg_argb: argb,
                    caption_buttons_width_dip: width,
                };
                if let Some(obj) = enriched.as_object_mut() {
                    obj.insert("heightDip".to_owned(), json!(appearance.height_dip()));
                    obj.insert(
                        "symbolColor".to_owned(),
                        json!(format!("#{:06x}", symbol_rgb(argb))),
                    );
                }
            } else if let Some(obj) = enriched.as_object_mut() {
                obj.insert("heightDip".to_owned(), json!(TITLEBAR_HEIGHT_DIP));
            }
            return self.host.invoke_desktop_os(channel, &enriched);
        }
        if channel == GET_SNAP_SHOT_STATE_CHANNEL {
            let mut state = self.host.invoke_desktop_os(channel, payload)?;
            if let Some(obj) = state.as_object_mut() {
                obj.insert("maxWidth".to_owned(), json!(CAPTURE_MAX_WIDTH));
                obj.insert("maxHeight".to_owned(), json!(CAPTURE_MAX_HEIGHT));
                obj.insert("uiaMaxNodes".to_owned(), json!(UIA_MAX_NODES));
                obj.insert("uiaMaxUtf8Bytes".to_owned(), json!(UIA_MAX_UTF8_BYTES));
            }
            return Ok(state);
        }
        self.host.invoke_desktop_os(channel, payload)
    }
}

fn required_str<'a>(channel: &str, payload: &'a Value, key: &str) -> Result<&'a str, IpcError> {
    payload
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| IpcError::InvalidPayload {
            channel: channel.to_owned(),
            reason: format!("missing non-empty string field `{key}`"),
        })
}

fn engine_error(error: impl ToString) -> IpcError {
    IpcError::Extension { channel: PREVIEW_GET_CONFIG_CHANNEL.into(), message: error.to_string() }
}

pub use extension_ipc::build_host_hot_swap_controller;

#[derive(Default)]
pub struct LocalDesktopHostPort;

impl DesktopHostPort for LocalDesktopHostPort {
    fn read_sync_getter(&self, _: &str) -> Result<Value, IpcError> { Ok(Value::Null) }
    fn invoke_host(&self, _: &str, _: &Value) -> Result<Value, IpcError> { Ok(json!({ "ok": true })) }
    fn handle_one_way(&self, _: &str, _: &Value) -> Result<(), IpcError> { Ok(()) }
    fn emit_event(&self, _: &str, _: &Value) -> Result<(), IpcError> { Ok(()) }
    fn invoke_desktop_os(&self, _: &str, payload: &Value) -> Result<Value, IpcError> { Ok(payload.clone()) }
    fn invoke_extension(&self, _: &str, _: &Value) -> Result<Value, IpcError> { Ok(json!({ "ok": true })) }
}

#[path = "extension_ipc.rs"]
mod extension_ipc;

#[cfg(test)]
#[path = "ipc_router_tests.rs"]
mod ipc_router_tests;
