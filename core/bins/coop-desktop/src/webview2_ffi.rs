//! @layer L4
//! @purpose Warm WebView2 controller FFI wrapper with bounded inbound channel and standby tray suspend.
//! @invariants Unsubscribes callbacks before destroy; bounded 1024-item inbound queue; STA-only calls.
//! @public-surface WebView, extract_url_origin

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::NonNull;
use tokio::sync::mpsc;

use super::{NativeWin32Frame, TrayWindowError, wide_nul};
use crate::tray_window::{APP_ORIGIN_WIN32, InRamAssetStore};

const INBOUND_MESSAGE_CAPACITY: usize = 1024;

#[repr(C)]
struct Asset {
    data: *const u8,
    length: usize,
    mime: [u16; 128],
}

type Resolve = unsafe extern "C" fn(*const c_void, *const u16, usize, *mut Asset) -> bool;
type CoopWebMessageCb = unsafe extern "C" fn(*const c_void, *const u8, usize);
type CoopProcessFailedCb = unsafe extern "C" fn(*const c_void, i32);

unsafe extern "C" {
    fn coop_webview_create(
        profile: *const u16,
        assets: *const c_void,
        resolve: Resolve,
        out: *mut *mut c_void,
    ) -> i32;
    fn coop_webview_mount(
        host: *mut c_void,
        hwnd: usize,
        url: *const u16,
        script: *const u16,
    ) -> i32;
    fn coop_webview_set_callbacks(
        host: *mut c_void,
        ctx: *const c_void,
        on_msg: Option<CoopWebMessageCb>,
        on_failed: Option<CoopProcessFailedCb>,
    ) -> i32;
    fn coop_webview_post_message(host: *mut c_void, utf8_json: *const u8, len: usize) -> i32;
    fn coop_webview_navigate(host: *mut c_void, url: *const u16) -> i32;
    fn coop_webview_close(host: *mut c_void);
    fn coop_webview_suspend(host: *mut c_void);
    fn coop_webview_prepare(host: *mut c_void) -> i32;
    fn coop_webview_destroy(host: *mut c_void);
}

struct WebViewCallbacks {
    inbound_tx: mpsc::Sender<String>,
}

unsafe extern "C" fn on_web_message_cb(ctx: *const c_void, utf8_json: *const u8, len: usize) {
    if ctx.is_null() || utf8_json.is_null() || len == 0 {
        return;
    }
    // SAFETY: `ctx` is a live boxed `WebViewCallbacks` unsubscribed before drop; C++ borrows `utf8_json` for this call.
    let cb = unsafe { &*ctx.cast::<WebViewCallbacks>() };
    let slice = unsafe { std::slice::from_raw_parts(utf8_json, len) };
    if let Ok(text) = std::str::from_utf8(slice) {
        crate::win32_dialogs::menu::cancel_from_message(text);
        if cb.inbound_tx.try_send(text.to_owned()).is_err() {
            tracing::warn!("WebView2 inbound message queue full; dropping message");
        }
        crate::native_host::signal_ui_wake();
    }
}

unsafe extern "C" fn on_process_failed_cb(_ctx: *const c_void, kind: i32) {
    tracing::error!(kind, "WebView2 process failed callback fired; scheduling recovery");
    crate::native_host::request_webview_recovery();
}

pub fn extract_url_origin(url: &str) -> String {
    let trimmed = url.trim();
    if let Some(scheme_end) = trimmed.find("://") {
        let after = &trimmed[scheme_end + 3..];
        let auth_end = after.find(['/', '?', '#']).unwrap_or(after.len());
        return trimmed[..scheme_end + 3 + auth_end].to_owned();
    }
    APP_ORIGIN_WIN32.to_owned()
}

unsafe extern "C" fn resolve(
    context: *const c_void,
    url: *const u16,
    len: usize,
    out: *mut Asset,
) -> bool {
    // SAFETY: the STA callback borrows the boxed store until destruction. C++ copies the bytes.
    let store = unsafe { &*context.cast::<InRamAssetStore>() };
    let Ok(url) = String::from_utf16(unsafe { std::slice::from_raw_parts(url, len) }) else {
        return false;
    };
    let Some(path) = url
        .strip_prefix(APP_ORIGIN_WIN32)
        .filter(|path| path.starts_with('/'))
    else {
        return false;
    };
    let Ok(asset) = store.resolve(path) else {
        return false;
    };
    let mut mime = [0; 128];
    for (dest, unit) in mime[..127].iter_mut().zip(asset.mime_type.encode_utf16()) {
        *dest = unit;
    }
    // SAFETY: the resolver receives one writable C++ Asset.
    unsafe {
        out.write(Asset {
            data: asset.bytes.as_ptr(),
            length: asset.bytes.len(),
            mime,
        });
    }
    true
}

pub struct WebView {
    host: NonNull<c_void>,
    _assets: Box<InRamAssetStore>,
    _callbacks: Box<WebViewCallbacks>,
    inbound_rx: mpsc::Receiver<String>,
    active_origin: String,
}

impl WebView {
    pub fn new(profile_dir: &Path, assets: &InRamAssetStore) -> Result<Self, TrayWindowError> {
        let _ = std::fs::create_dir_all(profile_dir);
        let profile: Vec<_> = profile_dir
            .as_os_str()
            .encode_wide()
            .chain([0])
            .collect();
        let assets = Box::new(assets.clone());
        let context = std::ptr::from_ref(assets.as_ref()).cast();
        let mut raw = std::ptr::null_mut();
        // SAFETY: native creation retains only the stable boxed store address and callback.
        let hr = unsafe { coop_webview_create(profile.as_ptr(), context, resolve, &mut raw) };
        let host = NonNull::new(raw).ok_or_else(|| TrayWindowError::Lifecycle {
            reason: format!("create WebView2 environment: HRESULT {hr:#x}"),
        })?;
        let (inbound_tx, inbound_rx) = mpsc::channel(INBOUND_MESSAGE_CAPACITY);
        let callbacks = Box::new(WebViewCallbacks { inbound_tx });
        let cb_ctx = std::ptr::from_ref(callbacks.as_ref()).cast();
        // SAFETY: `callbacks` lives inside `WebView` and is unsubscribed in `Drop` before `coop_webview_destroy`.
        let cb_hr = unsafe {
            coop_webview_set_callbacks(
                host.as_ptr(),
                cb_ctx,
                Some(on_web_message_cb),
                Some(on_process_failed_cb),
            )
        };
        if cb_hr < 0 {
            // SAFETY: destroy freshly created host before returning error.
            unsafe { coop_webview_destroy(host.as_ptr()) };
            return Err(TrayWindowError::Lifecycle {
                reason: format!("register WebView2 callbacks: HRESULT {cb_hr:#x}"),
            });
        }
        Ok(Self {
            host,
            _assets: assets,
            _callbacks: callbacks,
            inbound_rx,
            active_origin: APP_ORIGIN_WIN32.to_owned(),
        })
    }

    pub fn active_origin(&self) -> &str {
        &self.active_origin
    }

    pub fn try_recv_message(&mut self) -> Option<String> {
        self.inbound_rx.try_recv().ok()
    }

    pub fn post_message(&self, utf8_json: &str) -> Result<(), TrayWindowError> {
        if utf8_json.is_empty() {
            return Ok(());
        }
        // SAFETY: called on the creating STA thread; C++ copies UTF-8 bytes during the call.
        let hr = unsafe {
            coop_webview_post_message(self.host.as_ptr(), utf8_json.as_ptr(), utf8_json.len())
        };
        if hr < 0 {
            return Err(TrayWindowError::Lifecycle {
                reason: format!("post WebView2 message: HRESULT {hr:#x}"),
            });
        }
        Ok(())
    }

    pub fn navigate(&mut self, url: &str) -> Result<(), TrayWindowError> {
        let origin = extract_url_origin(url);
        let wide = wide_nul(url);
        // SAFETY: called on the creating STA thread; `wide` is NUL-terminated UTF-16.
        let hr = unsafe { coop_webview_navigate(self.host.as_ptr(), wide.as_ptr()) };
        if hr < 0 {
            return Err(TrayWindowError::Lifecycle {
                reason: format!("navigate WebView2: HRESULT {hr:#x}"),
            });
        }
        self.active_origin = origin;
        Ok(())
    }

    pub fn mount(
        &mut self,
        frame: &NativeWin32Frame,
        url: &str,
        script: &str,
    ) -> Result<(), TrayWindowError> {
        let origin = extract_url_origin(url);
        let url_w = wide_nul(url);
        let guarded_script = format!(
            "if (window === window.top && location.origin === '{origin}') {{ {script} }}"
        );
        let script_w = wide_nul(&guarded_script);
        // SAFETY: the controller is closed before the frame drops. Native code copies both strings.
        let hr = unsafe {
            coop_webview_mount(
                self.host.as_ptr(),
                frame.hwnd_usize(),
                url_w.as_ptr(),
                script_w.as_ptr(),
            )
        };
        if hr < 0 {
            return Err(TrayWindowError::Lifecycle {
                reason: format!("mount WebView2 controller: HRESULT {hr:#x}"),
            });
        }
        self.active_origin = origin;
        tracing::info!(origin = %self.active_origin, "WebView2 controller mounted");
        Ok(())
    }

    pub fn close(&mut self) {
        // SAFETY: the environment outlives its current controller.
        unsafe { coop_webview_close(self.host.as_ptr()) }
    }

    pub fn suspend(&mut self) {
        // SAFETY: closes the main controller while keeping standby/parking alive for warm tray restore.
        unsafe { coop_webview_suspend(self.host.as_ptr()) }
    }

    pub fn prepare(&mut self) -> Result<(), TrayWindowError> {
        // SAFETY: prepares an empty controller on this environment's STA.
        let hr = unsafe { coop_webview_prepare(self.host.as_ptr()) };
        if hr < 0 {
            return Err(TrayWindowError::Lifecycle {
                reason: format!("prepare WebView2 controller: HRESULT {hr:#x}"),
            });
        }
        Ok(())
    }
}

impl Drop for WebView {
    fn drop(&mut self) {
        // SAFETY: unsubscribe callbacks first so `_callbacks` is never invoked during destroy.
        unsafe {
            let _ = coop_webview_set_callbacks(self.host.as_ptr(), std::ptr::null(), None, None);
            coop_webview_destroy(self.host.as_ptr());
        }
    }
}
