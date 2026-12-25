//! @layer L4
//! @purpose Minimize/close-to-tray WebView2 teardown (~25-35MB idle), <200ms in-RAM coop-code://app restore & Win11 Snap Layouts titlebar
//! @invariants Exact baseline geometry (38/52 DIP, 0.179 luminance); warm CoreWebView2Environment retained; zero disk I/O on restore; zero unwrap/expect
//! @public-surface TITLEBAR_HEIGHT_DIPS, TITLEBAR_HEIGHT, MACOS_WORKSPACE_TOPBAR_HEIGHT, RELATIVE_LUMINANCE_THRESHOLD, LIGHT_SYMBOL_HEX, DARK_SYMBOL_HEX, APP_ORIGIN_CANONICAL, APP_ORIGIN_WIN32, APP_ORIGIN_LINUX, HostPlatform, WindowBounds, TraySuspendedSnapshot, PreMappedAsset, InRamAssetStore, BootSnapshot, ActivationTrigger, WebViewLifecycleHooks, TrayWindowController, TrayWindowError, window_controls_symbol_color, attach_win11_snap_layouts

use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::num::{NonZeroU32, NonZeroUsize};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use coop_ffi_desktop_os::{
    DesktopOsError, TITLEBAR_HEIGHT_DIP, TITLEBAR_LUMINANCE_THRESHOLD, TitlebarAppearance,
    TitlebarSubclassGuard, symbol_rgb,
};
use serde::{Deserialize, Serialize};

#[path = "asset_protocol.rs"]
pub mod asset_protocol;

pub use asset_protocol::{
    AssetResponse, ByteRange, InRamAssetStore, PreMappedAsset, RangeOutcome,
    has_static_asset_extension, infer_mime_type, normalize_asset_path, parse_range_header,
    percent_decode_strict,
};

pub const TITLEBAR_HEIGHT_DIPS: u32 = TITLEBAR_HEIGHT_DIP;
pub const TITLEBAR_HEIGHT: u32 = TITLEBAR_HEIGHT_DIPS;
pub const MACOS_WORKSPACE_TOPBAR_HEIGHT: u32 = 52;
pub const MACOS_WINDOW_BUTTON_RADIUS: u32 = 7;
pub const RELATIVE_LUMINANCE_THRESHOLD: f64 = TITLEBAR_LUMINANCE_THRESHOLD;
pub const LIGHT_SYMBOL_HEX: &str = "#f1f1f3";
pub const DARK_SYMBOL_HEX: &str = "#18181b";
pub const TITLEBAR_TRANSPARENT_COLOR: &str = "#01000000";
pub const LIGHT_WINDOW_BG_HEX: &str = "#f4f4f4";
pub const DARK_WINDOW_BG_HEX: &str = "#121213";
pub const WIN32_CAPTION_BUTTONS_WIDTH_DIP: u32 = 138;
pub const MAIN_WINDOW_BOUNDS_PERSIST_DEBOUNCE_MS: u64 = 500;
pub const SAVED_BOUNDS_EDGE_TOLERANCE_PX: i32 = 1;
pub const WIN32_MINIMIZED_COORD_SENTINEL: i32 = -32_000;
pub const TRAY_SUSPEND_BUDGET_MS: u64 = 50;
pub const RESTORE_TARGET_BUDGET_MS: u64 = 200;
pub const IDLE_TRAY_MEMORY_BUDGET_MB: (u32, u32) = (25, 35);

pub const APP_ORIGIN_CANONICAL: &str = "coop-code://app";
pub const APP_ORIGIN_WIN32: &str = "http://coop-code.localhost";
pub const APP_ORIGIN_LINUX: &str = "coop-code://localhost";

#[derive(Debug, thiserror::Error)]
pub enum TrayWindowError {
    #[error("invalid color hex `{input}`")]
    InvalidColor { input: String },
    #[error("invalid window geometry: {reason}")]
    InvalidGeometry { reason: &'static str },
    #[error("desktop os titlebar error: {0}")]
    DesktopOs(#[from] DesktopOsError),
    #[error("in-RAM asset `{path}` not found or rejected")]
    AssetNotFound { path: String },
    #[error("webview lifecycle failure: {reason}")]
    Lifecycle { reason: String },
    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("io error during {op}: {source}")]
    Io { op: &'static str, #[source] source: io::Error },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HostPlatform {
    Win32,
    Darwin,
    Linux,
}

impl HostPlatform {
    pub const fn current() -> Self {
        #[cfg(target_os = "windows")]
        { Self::Win32 }
        #[cfg(target_os = "macos")]
        { Self::Darwin }
        #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
        { Self::Linux }
    }

    pub const fn app_origin(self) -> &'static str {
        match self {
            Self::Win32 => APP_ORIGIN_WIN32,
            Self::Darwin => APP_ORIGIN_CANONICAL,
            Self::Linux => APP_ORIGIN_LINUX,
        }
    }
}

pub fn parse_hex_rgb(hex: &str) -> Result<u32, TrayWindowError> {
    let clean = hex.trim().strip_prefix('#').unwrap_or(hex.trim());
    if clean.len() != 6 {
        return Err(TrayWindowError::InvalidColor { input: hex.to_owned() });
    }
    let rgb = u32::from_str_radix(clean, 16)
        .map_err(|_| TrayWindowError::InvalidColor { input: hex.to_owned() })?;
    Ok(0xff00_0000 | rgb)
}

/// Returns `#f1f1f3` when WCAG relative luminance `< 0.179`, else `#18181b`.
pub fn window_controls_symbol_color(bg_argb: u32) -> &'static str {
    if symbol_rgb(bg_argb) == 0xf1_f1f3 { LIGHT_SYMBOL_HEX } else { DARK_SYMBOL_HEX }
}

pub fn macos_traffic_light_position(zoom_factor: f64) -> (i32, i32) {
    let zoom = if zoom_factor.is_finite() && zoom_factor > 0.1 { zoom_factor } else { 1.0 };
    let y = ((f64::from(MACOS_WORKSPACE_TOPBAR_HEIGHT) * zoom) / 2.0
        - f64::from(MACOS_WINDOW_BUTTON_RADIUS))
        .round() as i32;
    (16, y)
}

pub fn build_titlebar_appearance(
    bg_argb: u32,
    caption_buttons_width_dip: u32,
) -> Result<TitlebarAppearance, TrayWindowError> {
    let width = NonZeroU32::new(caption_buttons_width_dip).ok_or(TrayWindowError::InvalidGeometry {
        reason: "caption button width must be non-zero",
    })?;
    Ok(TitlebarAppearance { bg_argb, caption_buttons_width_dip: width })
}

/// Attaches the Win11 `HTMAXBUTTON` Snap Layouts subclass via `coop-ffi-desktop-os`.
pub fn attach_win11_snap_layouts(
    hwnd: NonZeroUsize,
    appearance: TitlebarAppearance,
) -> Result<TitlebarSubclassGuard, TrayWindowError> {
    Ok(TitlebarSubclassGuard::attach(hwnd, appearance)?)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowBounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub is_maximized: bool,
}

impl Default for WindowBounds {
    fn default() -> Self {
        Self { x: 120, y: 80, width: 1280, height: 840, is_maximized: false }
    }
}

/// Guards persisted window bounds against Win32 `-32000` minimized coordinates and zero rects.
pub fn sanitize_window_bounds(
    candidate: WindowBounds,
    is_minimized: bool,
    previous: Option<WindowBounds>,
) -> Option<WindowBounds> {
    if is_minimized
        || candidate.x <= WIN32_MINIMIZED_COORD_SENTINEL
        || candidate.y <= WIN32_MINIMIZED_COORD_SENTINEL
        || candidate.width < 200
        || candidate.height < 160
    {
        return previous;
    }
    Some(candidate)
}

/// Pre-computed synchronous snapshot injected via `window.__COOP_BOOT__` and `window.desktopBridge`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BootSnapshot {
    pub app_branding: Option<String>,
    pub system_locale: Option<String>,
    pub preferred_system_languages: Vec<String>,
    pub primary_paste_enabled: bool,
    pub window_fullscreen_state: bool,
    pub local_environment_bootstraps: Vec<serde_json::Value>,
    pub local_environment_enabled: bool,
    #[serde(skip)]
    pub local_environment_bearer_token: Option<String>,
    pub last_route_hash: String,
    pub client_settings_json: Option<String>,
    #[serde(default)]
    pub zoom_factor: Option<f64>,
    pub platform_origin: String,
    pub titlebar_height_dips: u32,
    #[serde(default)]
    pub legacy_local_storage: BTreeMap<String, String>,
}

impl BootSnapshot {
    pub fn for_platform(platform: HostPlatform) -> Self {
        let locale = crate::win32_dialogs::detect_system_locale().unwrap_or_else(|| String::from("en-US"));
        Self {
            app_branding: Some(String::from("Co-op Code")),
            system_locale: Some(locale.clone()),
            preferred_system_languages: vec![locale],
            primary_paste_enabled: true,
            window_fullscreen_state: false,
            local_environment_bootstraps: Vec::new(),
            local_environment_enabled: true,
            local_environment_bearer_token: None,
            last_route_hash: String::from("#/"),
            client_settings_json: None,
            zoom_factor: None,
            platform_origin: platform.app_origin().to_owned(),
            titlebar_height_dips: TITLEBAR_HEIGHT_DIPS,
            legacy_local_storage: BTreeMap::new(),
        }
    }

    pub fn to_bridge_snapshot(&self) -> crate::bridge_script::BootSnapshot {
        let display = self.app_branding.as_deref().unwrap_or("Co-op Code");
        let client_settings = self
            .client_settings_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
        crate::bridge_script::BootSnapshot {
            origin: self.platform_origin.clone(),
            titlebar_height: self.titlebar_height_dips,
            app_branding: Some(serde_json::json!({
                "baseName": display,
                "stageLabel": "Beta",
                "displayName": display,
            })),
            system_locale: self.system_locale.clone(),
            preferred_system_languages: self.preferred_system_languages.clone(),
            primary_paste_enabled: self.primary_paste_enabled,
            window_fullscreen_state: self.window_fullscreen_state,
            local_environment_bootstraps: self.local_environment_bootstraps.clone(),
            local_environment_enabled: self.local_environment_enabled,
            client_settings,
            zoom_factor:self.zoom_factor.filter(|v|(0.5..=3.0).contains(v)).unwrap_or(1.0),
            last_hash_route: Some(self.last_route_hash.clone()),
            ..crate::bridge_script::BootSnapshot::default()
        }
    }

    pub fn render_init_script(&self) -> Result<String, TrayWindowError> {
        let mut js = crate::bridge_script::generate_bridge_script(&self.to_bridge_snapshot())?;
        if !self.legacy_local_storage.is_empty() {
            let safe_json = serde_json::to_string(&self.legacy_local_storage)?
                .replace("</", "<\\/")
                .replace('\u{2028}', "\\u2028")
                .replace('\u{2029}', "\\u2029");
            let sentinel = crate::legacy_leveldb::LEGACY_LEVELDB_SENTINEL;
            js.push_str("(function(){try{var S=\"");
            js.push_str(sentinel);
            js.push_str("\";if(typeof localStorage===\"undefined\"||localStorage.getItem(S))return;var D=");
            js.push_str(&safe_json);
            js.push_str(";for(var k in D){if(Object.prototype.hasOwnProperty.call(D,k)&&localStorage.getItem(k)===null){localStorage.setItem(k,D[k]);}}localStorage.setItem(S,\"1\");}catch(_){}})();\n");
        }
        Ok(js)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TraySuspendedSnapshot {
    pub route_hash: String,
    pub bounds: WindowBounds,
    pub zoom_factor: f64,
    pub background_hex: String,
    pub window_controls_symbol_hex: String,
    pub open_preview_tab_ids: Vec<String>,
    pub suspended_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivationTrigger { TrayClick, GlobalShortcut, DeepLink(String), ActivationPipe(String) }

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebViewControllerState { Active { controller_id: u64 }, DestroyedInTray }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraySuspendReceipt {
    pub destroyed_controller_id: Option<u64>,
    pub warm_environment_id: u64,
    pub saved_route_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayRestoreReceipt {
    pub controller_id: u64,
    pub warm_environment_id: u64,
    pub entry_url: String,
    pub init_script_bytes: usize,
    pub index_asset_bytes: usize,
    pub elapsed_us: u64,
    pub within_200ms_budget: bool,
}

pub trait WebViewLifecycleHooks {
    fn destroy_controller(&mut self, controller_id: u64) -> Result<(), TrayWindowError>;
    fn recreate_controller(&mut self, warm_environment_id: u64, bounds: WindowBounds, background_hex: &str, init_script: &str, entry_url: &str) -> Result<u64, TrayWindowError>;
}

pub struct TrayWindowController<H: WebViewLifecycleHooks> {
    platform: HostPlatform,
    entry_base_url: Option<String>,
    warm_environment_id: u64,
    controller: WebViewControllerState,
    tray_icon_alive: bool,
    activation_broker_alive: bool,
    local_server_alive: bool,
    renderer_ready: bool,
    web_links_ready: bool,
    pending_deep_links: VecDeque<String>,
    pending_activations: VecDeque<String>,
    snapshot: TraySuspendedSnapshot,
    boot: BootSnapshot,
    assets: InRamAssetStore,
    hooks: H,
}

impl<H: WebViewLifecycleHooks> TrayWindowController<H> {
    pub fn new(platform: HostPlatform, warm_environment_id: u64, initial_controller_id: u64, assets: InRamAssetStore, hooks: H) -> Self {
        let bg_argb = parse_hex_rgb(DARK_WINDOW_BG_HEX).unwrap_or(0xff12_1213);
        Self {
            platform,
            entry_base_url: None,
            warm_environment_id,
            controller: WebViewControllerState::Active { controller_id: initial_controller_id },
            tray_icon_alive: true,
            activation_broker_alive: true,
            local_server_alive: true,
            renderer_ready: true,
            web_links_ready: true,
            pending_deep_links: VecDeque::new(),
            pending_activations: VecDeque::new(),
            snapshot: TraySuspendedSnapshot {
                route_hash: String::from("#/"),
                bounds: WindowBounds::default(),
                zoom_factor: 1.0,
                background_hex: DARK_WINDOW_BG_HEX.to_owned(),
                window_controls_symbol_hex: window_controls_symbol_color(bg_argb).to_owned(),
                open_preview_tab_ids: Vec::new(),
                suspended_at_ms: 0,
            },
            boot: BootSnapshot::for_platform(platform),
            assets,
            hooks,
        }
    }

    pub fn set_entry_base_url(&mut self, base_url: Option<String>) {
        if let Some(ref origin) = base_url {
            self.boot.platform_origin = origin.trim_end_matches('/').to_owned();
        } else {
            self.boot.platform_origin = self.platform.app_origin().to_owned();
        }
        self.entry_base_url = base_url;
    }

    pub fn current_route_hash(&self) -> &str {
        &self.snapshot.route_hash
    }

    pub fn set_route_hash(&mut self, hash: String) {
        let normalized = if hash.starts_with('#') { hash } else { format!("#{hash}") };
        self.snapshot.route_hash = normalized.clone();
        self.boot.last_route_hash = normalized;
    }

    pub fn update_bounds(&mut self, bounds: WindowBounds, is_minimized: bool) {
        if let Some(valid) = sanitize_window_bounds(bounds, is_minimized, Some(self.snapshot.bounds)) {
            self.snapshot.bounds = valid;
        }
    }

    pub fn set_background_hex(&mut self, hex: &str) -> Result<&'static str, TrayWindowError> {
        let argb = parse_hex_rgb(hex)?;
        let symbol = window_controls_symbol_color(argb);
        self.snapshot.background_hex = hex.to_owned();
        self.snapshot.window_controls_symbol_hex = symbol.to_owned();
        Ok(symbol)
    }

    pub fn set_zoom_factor(&mut self, factor: f64) {
        if factor.is_finite() && (0.5..=3.0).contains(&factor) {
            self.snapshot.zoom_factor = factor;
            self.boot.zoom_factor = Some(factor);
        }
    }

    pub fn boot_snapshot_mut(&mut self) -> &mut BootSnapshot { &mut self.boot }
    pub const fn hooks(&self) -> &H { &self.hooks }
    pub fn hooks_mut(&mut self) -> &mut H { &mut self.hooks }
    pub const fn controller_state(&self) -> &WebViewControllerState { &self.controller }
    pub const fn warm_environment_id(&self) -> u64 { self.warm_environment_id }
    pub const fn background_services_alive(&self) -> bool {
        self.tray_icon_alive && self.activation_broker_alive && self.local_server_alive
    }

    /// Destroys the main WebView2 controller on close/minimize-to-tray while preserving
    /// the warm `CoreWebView2Environment`, tray icon, activation broker, and local server.
    pub fn suspend_to_tray(
        &mut self,
        route_hash: String,
        open_preview_tab_ids: Vec<String>,
    ) -> Result<TraySuspendReceipt, TrayWindowError> {
        let normalized_route = if route_hash.starts_with('#') { route_hash } else { format!("#{route_hash}") };
        self.snapshot.route_hash = normalized_route.clone();
        self.snapshot.open_preview_tab_ids = open_preview_tab_ids;
        self.snapshot.suspended_at_ms = now_unix_ms();
        self.boot.last_route_hash = normalized_route.clone();
        self.renderer_ready = false;
        self.web_links_ready = false;

        let destroyed_controller_id = match self.controller {
            WebViewControllerState::Active { controller_id } => {
                self.hooks.destroy_controller(controller_id)?;
                self.controller = WebViewControllerState::DestroyedInTray;
                Some(controller_id)
            }
            WebViewControllerState::DestroyedInTray => None,
        };
        Ok(TraySuspendReceipt {
            destroyed_controller_id,
            warm_environment_id: self.warm_environment_id,
            saved_route_hash: normalized_route,
        })
    }

    /// Recreates the WebView2 controller from the warm environment, serving in-RAM
    /// `coop-code://app` assets and pre-computed `window.__COOP_BOOT__` in `< 200ms`.
    pub fn restore_from_tray(&mut self, trigger: ActivationTrigger) -> Result<TrayRestoreReceipt, TrayWindowError> {
        match trigger {
            ActivationTrigger::DeepLink(url) => self.pending_deep_links.push_back(url),
            ActivationTrigger::ActivationPipe(payload) => self.pending_activations.push_back(payload),
            ActivationTrigger::TrayClick | ActivationTrigger::GlobalShortcut => {}
        }
        let started = Instant::now();
        let index_asset = self.assets.resolve("/index.html")?;
        let index_asset_bytes = index_asset.bytes.len();
        let init_script = self.boot.render_init_script()?;
        let base = self
            .entry_base_url
            .as_deref()
            .unwrap_or_else(|| self.platform.app_origin())
            .trim_end_matches('/');
        let entry_url = format!("{base}/{}", self.snapshot.route_hash);
        let controller_id = match self.controller {
            WebViewControllerState::Active { controller_id } => controller_id,
            WebViewControllerState::DestroyedInTray => {
                let id = self.hooks.recreate_controller(
                    self.warm_environment_id,
                    self.snapshot.bounds,
                    &self.snapshot.background_hex,
                    &init_script,
                    &entry_url,
                )?;
                self.controller = WebViewControllerState::Active { controller_id: id };
                id
            }
        };
        let elapsed_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        Ok(TrayRestoreReceipt {
            controller_id,
            warm_environment_id: self.warm_environment_id,
            entry_url,
            init_script_bytes: init_script.len(),
            index_asset_bytes,
            elapsed_us,
            within_200ms_budget: elapsed_us < RESTORE_TARGET_BUDGET_MS.saturating_mul(1_000),
        })
    }

    pub fn mark_renderer_ready(&mut self) -> Vec<String> {
        self.renderer_ready = true;
        self.pending_activations.drain(..).collect()
    }

    pub fn mark_web_links_ready(&mut self) -> Vec<String> {
        self.web_links_ready = true;
        self.pending_deep_links.drain(..).collect()
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[derive(Debug, Default)]
pub struct HeadlessWebViewHooks {
    next_id: u64,
    pub destroyed_ids: Vec<u64>,
    pub recreated_urls: Vec<String>,
    pub last_init_script: Option<String>,
}

impl WebViewLifecycleHooks for HeadlessWebViewHooks {
    fn destroy_controller(&mut self, controller_id: u64) -> Result<(), TrayWindowError> {
        self.destroyed_ids.push(controller_id);
        Ok(())
    }

    fn recreate_controller(
        &mut self,
        _warm_environment_id: u64,
        _bounds: WindowBounds,
        _background_hex: &str,
        init_script: &str,
        entry_url: &str,
    ) -> Result<u64, TrayWindowError> {
        self.next_id = self.next_id.saturating_add(1).max(2);
        self.recreated_urls.push(entry_url.to_owned());
        self.last_init_script = Some(init_script.to_owned());
        Ok(self.next_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geometry_constants_luminance_and_minimized_bounds_guard() -> Result<(), TrayWindowError> {
        assert_eq!(TITLEBAR_HEIGHT, 38);
        assert_eq!(MACOS_WORKSPACE_TOPBAR_HEIGHT, 52);
        assert!((RELATIVE_LUMINANCE_THRESHOLD - 0.179).abs() < f64::EPSILON);
        assert_eq!(window_controls_symbol_color(parse_hex_rgb("#18181b")?), LIGHT_SYMBOL_HEX);
        assert_eq!(window_controls_symbol_color(parse_hex_rgb("#f4f4f4")?), DARK_SYMBOL_HEX);
        assert_eq!(macos_traffic_light_position(1.0), (16, 19));
        let appearance = build_titlebar_appearance(parse_hex_rgb("#121213")?, WIN32_CAPTION_BUTTONS_WIDTH_DIP)?;
        assert_eq!(appearance.height_dip(), 38);
        assert_eq!(appearance.symbol_rgb(), 0xf1_f1f3);
        let saved = WindowBounds { x: 200, y: 120, width: 1400, height: 900, is_maximized: false };
        let minimized = WindowBounds { x: -32_000, y: -32_000, width: 160, height: 28, is_maximized: false };
        assert_eq!(sanitize_window_bounds(minimized, true, Some(saved)), Some(saved));
        assert_eq!(sanitize_window_bounds(minimized, false, Some(saved)), Some(saved));
        Ok(())
    }

    #[test]
    fn in_ram_asset_store_resolves_spa_routes_and_blocks_traversal() -> Result<(), TrayWindowError> {
        let mut store = InRamAssetStore::with_minimal_shell();
        store.insert("/assets/app.js", b"console.log('ok')".to_vec())?;
        assert_eq!(store.resolve("/assets/app.js")?.mime_type, "text/javascript; charset=utf-8");
        assert_eq!(store.resolve("/threads/local/t_1")?.path, "/index.html");
        assert!(store.resolve("/../../etc/passwd").is_err());
        Ok(())
    }

    #[test]
    fn tray_teardown_destroys_webview_and_restores_under_200ms() -> Result<(), TrayWindowError> {
        let mut ctrl = TrayWindowController::new(
            HostPlatform::Win32,
            7,
            1,
            InRamAssetStore::with_minimal_shell(),
            HeadlessWebViewHooks::default(),
        );
        ctrl.boot_snapshot_mut().local_environment_bearer_token = Some(String::from("bearer-cached"));
        let suspend = ctrl.suspend_to_tray(String::from("#/threads/local/42"), vec![String::from("tab-1")])?;
        assert_eq!(suspend.destroyed_controller_id, Some(1));
        assert_eq!(ctrl.controller_state(), &WebViewControllerState::DestroyedInTray);
        assert!(ctrl.background_services_alive());
        assert_eq!(ctrl.warm_environment_id(), 7);

        let restore = ctrl.restore_from_tray(ActivationTrigger::DeepLink(String::from("coop-code://open/42")))?;
        assert!(restore.within_200ms_budget);
        assert_eq!(restore.warm_environment_id, 7);
        assert_eq!(restore.entry_url, "http://coop-code.localhost/#/threads/local/42");
        assert_eq!(ctrl.controller_state(), &WebViewControllerState::Active { controller_id: restore.controller_id });
        assert_eq!(ctrl.mark_web_links_ready(), vec![String::from("coop-code://open/42")]);
        Ok(())
    }
}
