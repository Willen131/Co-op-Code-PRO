//! Pending capture storage and shortcut lifecycle.
use crate::{
    host_port::LiveDesktopHostPort,
    ipc_router::IpcError,
};
#[cfg(windows)]
use crate::ipc_router::DesktopHostPort;
use coop_contracts::generated::ipc_channels::*;
#[cfg(windows)]
use coop_ffi_desktop_os::CaptureRect;
use coop_ffi_desktop_os::{
    CAPTURE_MAX_HEIGHT, CAPTURE_MAX_WIDTH, UIA_MAX_NODES, UIA_MAX_UTF8_BYTES,
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::path::Path;
#[cfg(windows)]
use std::{
    num::NonZeroUsize,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

mod storage;
#[cfg(windows)]
mod windows;

#[derive(Default)]
pub(crate) struct SnapShot {
    keys: Mutex<Registration>,
    files: Mutex<()>,
    #[cfg(windows)]
    busy: AtomicBool,
}

#[derive(Default)]
struct Registration {
    active: bool,
    suppressed: bool,
    shortcut: Value,
    message: Option<String>,
    #[cfg(windows)]
    binding: Option<windows::Listener>,
}

#[cfg(windows)]
#[derive(Clone, Copy)]
struct Target {
    hwnd: NonZeroUsize,
    pid: u32,
}

fn valid(key: &Value) -> bool {
    let flags = ["metaKey", "ctrlKey", "altKey", "shiftKey", "modKey"];
    match key.get("kind") {
        Some(v) if v == "both-shift-keys" => true,
        Some(v) if v == "modifier-pair" => matches!(
            key["modifier"].as_str(),
            Some("shift" | "control" | "alt" | "meta")
        ),
        None => {
            key["key"]
                .as_str()
                .is_some_and(|s| (1..=64).contains(&s.encode_utf16().count()))
                && flags.iter().all(|k| key[*k].is_boolean())
                && flags.iter().any(|k| key[*k] == true)
        }
        _ => false,
    }
}
fn shortcut(settings: &Value) -> Value {
    let v = &settings["snapShotShortcut"];
    if valid(v) {
        v.clone()
    } else {
        json!({"kind":"both-shift-keys"})
    }
}

impl Registration {
    fn registered(&self) -> bool {
        #[cfg(windows)]
        {
            self.binding.is_some()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }
    fn configure(&mut self, settings: &Value, force: bool) {
        let key = shortcut(settings);
        let enabled = self.active && settings["snapShotEnabled"] == true && !self.suppressed;
        if !force && key == self.shortcut && self.registered() == enabled {
            return;
        }
        self.shortcut = key;
        self.message = None;
        #[cfg(windows)]
        {
            self.binding.take();
            if enabled {
                match windows::Listener::start(self.shortcut.clone()) {
                    Ok(listener) => self.binding = Some(listener),
                    Err(message) => self.message = Some(message),
                }
            }
        }
    }
    fn check(&self, key: &Value) -> bool {
        if !valid(key) {
            return false;
        }
        #[cfg(windows)]
        {
            (self.registered() && self.shortcut == *key) || windows::available(key)
        }
        #[cfg(not(windows))]
        {
            false
        }
    }
}

impl SnapShot {
    pub(crate) fn configure(&self, settings: &Value) {
        self.keys.lock().configure(settings, false);
    }
    pub(crate) fn state(&self, settings: &Value) -> Value {
        let registration = self.keys.lock();
        let key = shortcut(settings);
        let registered = registration.registered() && registration.shortcut == key;
        #[cfg(windows)]
        let accessible = windows::can_access();
        #[cfg(not(windows))]
        let accessible = false;
        json!({
            "mode":if accessible {"direct"} else {"unavailable"},
            "windows":cfg!(windows),"shortcut":key,"shortcutRegistered":registered,
            "shortcutCanRetry":registration.message.is_some(),"shortcutMessage":registration.message,
            "message":if accessible {Value::Null} else {json!("Window capture is unavailable on this desktop.")},
            "maxWidth":CAPTURE_MAX_WIDTH,"maxHeight":CAPTURE_MAX_HEIGHT,
            "uiaMaxNodes":UIA_MAX_NODES,"uiaMaxUtf8Bytes":UIA_MAX_UTF8_BYTES
        })
    }

    pub(crate) fn invoke(
        &self,
        home: Option<&Path>,
        settings: &Value,
        channel: &str,
        payload: &Value,
    ) -> Result<Value, IpcError> {
        let work = || -> Result<Value, String> {
            let home = || home.ok_or("Missing snapshot home");
            let id = || payload.as_str().ok_or("Missing snapshot id");
            match channel {
                CHECK_SNAP_SHOT_SHORTCUT_CHANNEL => {
                    let available = self.keys.lock().check(payload);
                    Ok(
                        json!({"available":available,"message":if available{Value::Null}else{json!("Shortcut is invalid or unavailable.")}}),
                    )
                }
                SET_SNAP_SHOT_SHORTCUT_SUPPRESSED_CHANNEL => {
                    let mut registration = self.keys.lock();
                    registration.suppressed =
                        payload.as_bool().ok_or("Expected suppression flag")?;
                    registration.configure(settings, false);
                    Ok(Value::Null)
                }
                REQUEST_SNAP_SHOT_PERMISSIONS_CHANNEL if payload.is_boolean() => {
                    if self.state(settings)["mode"] != "direct" {
                        return Err("Input desktop access is unavailable".into());
                    }
                    self.keys.lock().configure(settings, true);
                    Ok(Value::Null)
                }
                SETUP_SNAP_SHOT_CHANNEL if payload == "retry-shortcut" => {
                    self.keys.lock().configure(settings, true);
                    Ok(Value::Null)
                }
                LIST_PENDING_SNAP_SHOTS_CHANNEL => {
                    let _guard = self.files.lock();
                    storage::list(home()?)
                }
                READ_SNAP_SHOT_CHANNEL => {
                    let _guard = self.files.lock();
                    storage::read(home()?, id()?)
                }
                ACKNOWLEDGE_SNAP_SHOT_CHANNEL => {
                    let _guard = self.files.lock();
                    storage::remove(home()?, id()?)
                }
                _ => Err("Snapshot action is not available on this platform".into()),
            }
        };
        work().map_err(|message| IpcError::DesktopOs {
            channel: channel.into(),
            message,
        })
    }

    #[cfg(windows)]
    fn capture(
        &self,
        home: &Path,
        id: &str,
        settings: &Value,
        target: Target,
        region: Option<CaptureRect>,
    ) -> Result<(), String> {
        use coop_ffi_desktop_os::{DesktopCaptureEngine, SnapShotCaptureContract};
        if settings["snapShotEnabled"] != true || self.keys.lock().suppressed {
            return Err("Capture is disabled".into());
        }
        if windows::owner(target.hwnd) != Some(target.pid) {
            return Err("Capture target changed".into());
        }
        let image = DesktopCaptureEngine
            .capture_window(target.hwnd)
            .map_err(|e| e.to_string())?;
        if image.window.process_id.map(|n| n.get()) != Some(target.pid)
            || image.window.window_id != Some(target.hwnd)
        {
            return Err("Capture target changed".into());
        }
        let mut source = json!({"kind":"snap-shot","capturedAt":windows::timestamp(),
            "appName":bounded(&windows::app(target.pid).unwrap_or_else(||"Window".into()),255),
            "windowTitle":bounded(&image.window.title,1000)});
        if region.is_none()
            && settings["snapShotIncludeAccessibility"] == true
            && let Ok(uia) = DesktopCaptureEngine.uia_extract_tree(&image.window)
            && let Ok(nodes) = serde_json::from_str::<Vec<Value>>(uia.tree_json())
        {
            let text = nodes
                .iter()
                .filter_map(|n| n["name"].as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            if !text.is_empty() {
                source["accessibleText"] = json!(bounded(&text, 32000));
                source["accessibility"] = json!({"format":"flat-text","text":source["accessibleText"],"truncated":uia.truncated});
            }
        }
        let _guard = self.files.lock();
        storage::save(home, id, source, &image.png, region)
    }
}

#[cfg(windows)]
fn bounded(s: &str, limit: usize) -> String {
    let mut left = limit;
    s.trim()
        .chars()
        .take_while(|c| {
            if left < c.len_utf16() {
                return false;
            }
            left -= c.len_utf16();
            true
        })
        .collect()
}

impl LiveDesktopHostPort {
    pub(crate) fn snapshot_listener(&self, active: bool) {
        let mut registration = self.snap_shot.keys.lock();
        registration.active = active;
        registration.configure(&self.read_client_settings(), true);
    }
    #[cfg(windows)]
    pub(crate) fn poll_snapshot(self: &Arc<Self>, runtime: &tokio::runtime::Runtime) {
        let Some(target) = self
            .snap_shot
            .keys
            .lock()
            .binding
            .as_ref()
            .and_then(windows::Listener::take)
        else {
            return;
        };
        if self.snap_shot.busy.swap(true, Ordering::AcqRel) {
            return;
        }
        let host = self.clone();
        runtime.spawn_blocking(move || host.deliver_snapshot(target));
    }

    #[cfg(windows)]
    fn deliver_snapshot(&self, target: Target) {
        let host = self;
        let id = format!("{:032x}", rand::random::<u128>());
        let _ = host.emit_event(SNAP_SHOT_EVENT_CHANNEL, &json!({"type":"started","id":id}));
        let ok = host.home_dir().is_some_and(|home| {
            host.snap_shot
                .capture(home, &id, &host.read_client_settings(), target, None)
                .is_ok()
        });
        host.snap_shot.busy.store(false, Ordering::Release);
        if ok {
            let _ = host.invoke_host(REVEAL_WINDOW_CHANNEL, &Value::Null);
        }
        let _ = host.emit_event(
            SNAP_SHOT_EVENT_CHANNEL,
            &json!({"type":if ok{"ready"}else{"failed"},"id":id}),
        );
    }
}
#[cfg(test)]
mod tests;
