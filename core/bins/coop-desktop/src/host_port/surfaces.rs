//! STA-only visible preview guests. External pages never receive the desktop bridge.
use super::{DesktopHostPort, IpcError, LiveDesktopHostPort};
use coop_contracts::generated::ipc_channels::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{cell::RefCell, collections::HashMap, ffi::c_void, os::windows::ffi::OsStrExt};

#[path = "surface_tools.rs"]
mod tools;

type Notify = extern "C" fn(*const u16, *const u16, *const u16, i32, i32, i32, f64);
unsafe extern "C" {
    fn coop_surface_apply(
        hwnd: *mut c_void,
        id: *const u16,
        folder: *const u16,
        url: *const u16,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        shown: i32,
        action: i32,
        dark: i32,
    ) -> i32;
    fn coop_surface_mute(id: *const u16, muted: i32) -> i32;
    fn coop_surface_notify(cb: Notify, focus: extern "C" fn());
    fn coop_surface_zoom(id: *const u16, zoom: f64) -> i32;
    fn coop_surface_theme(id: *const u16, dark: i32) -> i32;
    fn coop_surface_clip(id: *const u16, rects: *const [i32; 4], n: usize) -> i32;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn lstrlenW(s: *const u16) -> i32;
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
fn text(s: *const u16) -> String {
    if s.is_null() {
        return String::new();
    }
    // The COM callback owns the NUL-terminated strings through this invocation.
    let len = unsafe { lstrlenW(s) };
    if len <= 0 {
        return String::new();
    }
    unsafe { String::from_utf16_lossy(std::slice::from_raw_parts(s, len as usize)) }
}
thread_local! {
    static SURFACE_EPOCH: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static FOCUSED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static TABS: RefCell<HashMap<String, Tab>> = RefCell::default();
    static EVENTS: RefCell<Vec<Value>> = const { RefCell::new(Vec::new()) };
    static CUTS: RefCell<Vec<Value>> = const { RefCell::new(Vec::new()) };
}
extern "C" fn focus() {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        crate::win32_dialogs::menu::cancel();
        FOCUSED.set(true);
        crate::native_host::signal_ui_wake();
    }));
}
extern "C" fn navigation(
    id: *const u16,
    url: *const u16,
    title: *const u16,
    back: i32,
    forward: i32,
    error: i32,
    zoom: f64,
) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if id.is_null() {
            SURFACE_EPOCH.set(SURFACE_EPOCH.get().wrapping_add(1));
            TABS.with(|cell| { if let Ok(mut tabs) = cell.try_borrow_mut() { tabs.clear(); } });
            CUTS.with(|cell| { if let Ok(mut cuts) = cell.try_borrow_mut() { cuts.clear(); } });
            EVENTS.with(|cell| { if let Ok(mut events) = cell.try_borrow_mut() { events.clear(); } });
            return;
        }
        let tab_id = text(id);
        let safe_zoom = if zoom.is_finite() && zoom > 0.0 { zoom } else { 1.0 };
        TABS.with(|cell| {
            if let Ok(mut tabs) = cell.try_borrow_mut()
                && let Some(tab) = tabs.get_mut(&tab_id)
            {
                tab.zoom = safe_zoom;
            }
        });
        let url = text(url);
        let title = text(title).chars().take(512).collect::<String>();
        let status = if error != 0 {
            json!({"kind":"LoadFailed","url":url,"title":title,"code":error,"description":"WebView2 navigation failed"})
        } else if url == "about:blank" || url.is_empty() {
            json!({"kind":"Idle"})
        } else {
            json!({"kind":"Success","url":url,"title":title})
        };
        EVENTS.with(|cell| {
            if let Ok(mut queue) = cell.try_borrow_mut() {
                queue.push(json!({"tabId":tab_id,"navStatus":status,"canGoBack":back!=0,"canGoForward":forward!=0,
                    "zoomFactor":safe_zoom,"audioMuted":false,"webContentsId":null,
                    "pictureInPicture":false,"controller":"none","audible":false,"capturing":false}));
            }
        });
        crate::native_host::signal_ui_wake();
    }));
}
#[derive(Clone)]
struct Tab {
    guest: u32,
    color_scheme: &'static str,
    parent: usize,
    folder: Vec<u16>,
    rect: [i32; 4],
    dpr: f64,
    visible: bool,
    muted: bool,
    zoom: f64,
}
fn rect(v: &Value, dpr: f64) -> Option<[i32; 4]> {
    let px = |key: &str| {
        v[key]
            .as_f64()
            .filter(|x| x.abs() <= 65536.)
            .map(|x| (x * dpr).round() as i32)
    };
    let (x, y, w, h) = (px("x")?, px("y")?, px("width")?, px("height")?);
    (w >= 0 && h >= 0).then_some([x, y, w, h])
}
fn clip(id: &[u16], tab: &Tab) -> i32 {
    let masks: Vec<_> = CUTS.with_borrow(|list| {
        list.iter()
            .filter_map(|r| rect(r, tab.dpr))
            .map(|[x, y, w, h]| [x, y, x + w, y + h])
            .collect()
    });
    unsafe { coop_surface_clip(id.as_ptr(), masks.as_ptr(), masks.len()) }
}
impl LiveDesktopHostPort {
    pub(super) fn sync_surface_theme(&self, dark: bool) {
        let ids = TABS.with_borrow(|tabs| tabs.iter()
            .filter(|(_, tab)| tab.parent == self.current_hwnd() && tab.color_scheme == "system")
            .map(|(id, _)| wide(id)).collect::<Vec<_>>());
        for id in ids {
            if unsafe { coop_surface_theme(id.as_ptr(), dark.into()) } < 0 {
                tracing::warn!("WebView2 theme update failed");
            }
        }
    }

    pub(crate) fn close_surface_guests(&self) {
        SURFACE_EPOCH.set(SURFACE_EPOCH.get().wrapping_add(1));
        TABS.take();
        CUTS.take();
        EVENTS.take();
        // This method runs on the host STA on an engine or window change.
        unsafe {
            coop_surface_apply(
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                0,
                0,
                0,
                0,
                5,
                0,
            );
        }
    }

    pub(super) fn zoom_chat(&self, payload: &Value) -> Result<(), IpcError> {
        let invalid = || IpcError::InvalidPayload { channel: CHAT_ZOOM_CHANNEL.into(), reason: "Invalid chat zoom target or direction".into() };
        let (id, tab) = TABS.with_borrow(|tabs| tabs.iter().find(|(id,t)| id.starts_with("webchat:") && t.parent == self.current_hwnd() && payload[0] == t.guest).map(|(id,t)|(id.clone(),t.clone()))).ok_or_else(invalid)?;
        let safe_zoom = if tab.zoom.is_finite() && tab.zoom > 0.0 { tab.zoom } else { 1.0 };
        let current = (safe_zoom.log(1.2) * 2.0).round() / 2.0;
        let level = match payload[1].as_str() {
            Some("in") => current + 0.5,
            Some("out") => current - 0.5,
            Some("reset") => 0.,
            _ => return Err(invalid()),
        }.clamp(-5., 8.);
        let level = if level.abs() < 1e-12 { 0. } else { level };
        self.surface_command(PREVIEW_SET_ZOOM_FACTOR_CHANNEL, &json!({"tabId":id,"zoomFactor":1.2_f64.powf(level)}))?;
        self.emit_event(CHAT_ZOOM_CHANGED_CHANNEL, &json!([tab.guest,level]))
    }

    pub fn flush_surface_events(&self) {
        if FOCUSED.replace(false) {
            let _ = self.emit_event("desktop:surface-focus", &Value::Null);
        }
        for mut state in EVENTS.take() {
            if let Some(id) = state["tabId"].as_str()
                && let Some((scheme,guest,muted)) = TABS.with_borrow(|t| t.get(id).map(|tab| (tab.color_scheme,tab.guest,tab.muted)))
            {
                state["webContentsId"] = json!(guest);
                state["audioMuted"] = json!(muted);
                state["colorScheme"] = json!(scheme);
                let _ = self.emit_event(PREVIEW_STATE_CHANGE_CHANNEL, &state);
            }
        }
    }
    pub(super) fn surface_command(&self, ch: &str, p: &Value) -> Result<Value, IpcError> {
        let bad = |s: &str| IpcError::Host {
            channel: ch.into(),
            message: s.into(),
        };
        let hwnd = self.current_hwnd();
        if hwnd == 0 {
            return Err(bad("Missing WebView2 host"));
        }
        if ch == PREVIEW_SET_SHOWN_CHANNEL
            && let Some(cuts) = p["occlusionRects"].as_array()
        {
            if cuts.len() > 256 || cuts.iter().any(|v| rect(v, 1.).is_none()) {
                return Err(bad("Invalid overlay rectangles"));
            }
            CUTS.replace(cuts.clone());
            for (id, t) in TABS.with_borrow(|t| t.clone()) {
                if t.parent == hwnd && t.visible && clip(&wide(&id), &t) < 0 {
                    return Err(bad("WebView2 clipping failed"));
                }
            }
            if !p["tabId"].is_string() {
                return Ok(Value::Null);
            }
        }
        let id = crate::preview_ipc::tab_id(ch, p)?;
        let home = self
            .home_dir()
            .ok_or_else(|| bad("Missing profile directory"))?;
        let opts = crate::preview_ipc::options(ch, p, home)?;
        let key = wide(id);
        let creating = ch == PREVIEW_CREATE_TAB_CHANNEL;
        let mut tab = if creating {
            TABS.with_borrow_mut(|t| t.retain(|_, tab| tab.parent == hwnd));
            if TABS.with_borrow(|t| t.len() >= 32 || t.contains_key(id)) {
                return Err(bad("Tab already open or limit reached"));
            }
            let profile = p["profileId"].as_str().unwrap_or("default");
            let kind = if id.starts_with("webchat:") {
                "chat"
            } else {
                "preview"
            };
            let digest = Sha256::digest(format!("{kind}/{profile}").as_bytes());
            let folder_name = if profile == "incognito" {
                "private".to_owned()
            } else {
                format!("{digest:x}")
            };
            let path = home.join("browser-profiles").join(folder_name);
            std::fs::create_dir_all(&path).map_err(|_| bad("Cannot initialize browser profile"))?;
            let folder = path.as_os_str().encode_wide().chain([0]).collect();
            static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
            Tab {
                guest: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
                color_scheme: super::theme::scheme(&opts),
                parent: hwnd,
                folder,
                rect: [0; 4],
                dpr: 1.,
                visible: false,
                muted: false,
                zoom: opts["zoomFactor"].as_f64().unwrap_or(1.),
            }
        } else {
            let current = TABS.with_borrow(|t| t.get(id).cloned());
            if current.is_none()
                && matches!(ch, PREVIEW_CLOSE_TAB_CHANNEL | PREVIEW_SET_SHOWN_CHANNEL)
            {
                return Ok(Value::Null);
            }
            current.ok_or_else(|| bad("Unknown visible tab"))?
        };
        if crate::preview_ipc::visible::supports(ch) {
            let operation = crate::preview_ipc::visible::Operation::new(
                home, self.outbound_tx.lock().clone(), ch, p, opts,
            )?;
            return tools::start(operation, tab.guest);
        }
        let action = match ch {
            PREVIEW_SET_ANNOTATION_SEND_ENABLED_CHANNEL => return Ok(Value::Null),
            PREVIEW_SET_AUDIO_MUTED_CHANNEL => {
                tab.muted = opts["audioMuted"] == true;
                9
            }
            PREVIEW_CREATE_TAB_CHANNEL | PREVIEW_NAVIGATE_CHANNEL => 0,
            PREVIEW_SET_SHOWN_CHANNEL => {
                if p["rect"].is_object() {
                    tab.dpr = p["dpr"]
                        .as_f64()
                        .filter(|d| (0.1..=16.).contains(d))
                        .unwrap_or(1.);
                    tab.rect =
                        rect(&p["rect"], tab.dpr).ok_or_else(|| bad("Invalid WebView2 bounds"))?;
                }
                tab.visible = p["shown"]
                    .as_bool()
                    .ok_or_else(|| bad("Missing visibility"))?;
                0
            }
            PREVIEW_GO_BACK_CHANNEL => 1,
            PREVIEW_GO_FORWARD_CHANNEL => 2,
            PREVIEW_REFRESH_CHANNEL | PREVIEW_HARD_RELOAD_CHANNEL => 3,
            PREVIEW_CLOSE_TAB_CHANNEL => 4,
            PREVIEW_STOP_LOADING_CHANNEL => 6,
            PREVIEW_SET_COLOR_SCHEME_CHANNEL => {
                tab.color_scheme = super::theme::scheme(&opts);
                8
            }
            PREVIEW_SET_ZOOM_FACTOR_CHANNEL
            | PREVIEW_ZOOM_IN_CHANNEL
            | PREVIEW_ZOOM_OUT_CHANNEL
            | PREVIEW_RESET_ZOOM_CHANNEL => {
                let safe_zoom = if tab.zoom.is_finite() && tab.zoom > 0.0 { tab.zoom } else { 1.0 };
                let cur_level = (safe_zoom.log(1.2) * 2.0).round() / 2.0;
                tab.zoom = match ch {
                    PREVIEW_ZOOM_IN_CHANNEL => 1.2_f64.powf((cur_level + 0.5).clamp(-5.0, 8.0)),
                    PREVIEW_ZOOM_OUT_CHANNEL => 1.2_f64.powf((cur_level - 0.5).clamp(-5.0, 8.0)),
                    PREVIEW_RESET_ZOOM_CHANNEL => 1.0,
                    _ => opts["zoomFactor"]
                        .as_f64()
                        .filter(|z| z.is_finite() && *z > 0.0)
                        .unwrap_or(1.0),
                }
                .clamp(0.25, 5.);
                7
            }
            _ => return Err(bad("Operation unavailable for embedded WebView2")),
        };
        let epoch = SURFACE_EPOCH.get();
        let url = wide(opts["url"].as_str().unwrap_or(""));
        let [x, y, w, h] = tab.rect;
        unsafe {
            coop_surface_notify(navigation, focus);
            if action < 7 {
                let hr = coop_surface_apply(
                    hwnd as _,
                    key.as_ptr(),
                    tab.folder.as_ptr(),
                    url.as_ptr(),
                    x,
                    y,
                    w,
                    h,
                    tab.visible.into(),
                    action,
                    self.tab_dark(tab.color_scheme).into(),
                );
                if hr < 0 {
                    return Err(bad(&format!("WebView2 surface error {hr:#x}")));
                }
            }
            if action == 9 && coop_surface_mute(key.as_ptr(), tab.muted.into()) < 0 {
                return Err(bad("WebView2 mute failed"));
            }
            if action == 8
                && coop_surface_theme(key.as_ptr(), self.tab_dark(tab.color_scheme).into()) < 0
            {
                return Err(bad("WebView2 theme failed"));
            }
            if (creating || action == 7) && coop_surface_zoom(key.as_ptr(), tab.zoom) < 0 {
                return Err(bad("WebView2 zoom failed"));
            }
        }
        if action == 0 && tab.visible && clip(&key, &tab) < 0 {
            return Err(bad("WebView2 clipping failed"));
        }
        if SURFACE_EPOCH.get() == epoch && self.current_hwnd() == hwnd {
            TABS.with_borrow_mut(|t| {
                if action == 4 {
                    t.remove(id)
                } else {
                    t.insert(id.to_owned(), tab)
                }
            });
        }
        Ok(Value::Null)
    }
}
