//! Warm WebView2 controller FFI wrapper with bounded inbound channel and standby tray suspend.
//! Unsubscribes callbacks before destroy; bounded 1024-item inbound queue; STA-only calls.

use std::cell::Cell;
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::NonNull;
use tokio::sync::mpsc;

use super::{NativeWin32Frame, TrayWindowError, wide_nul};
use crate::tray_window::{APP_ORIGIN_WIN32, InRamAssetStore};

const INBOUND_MESSAGE_CAPACITY: usize = 1024;
const SUSPEND_DELAY_MS: u32 = 30_000;

type Emit = unsafe extern "C" fn(*mut c_void, u16, *const u16, usize, *const u8, usize) -> bool;
type Resolve = unsafe extern "C" fn(
    *const c_void,
    *const u16,
    usize,
    *const u16,
    usize,
    *mut c_void,
    Option<Emit>,
) -> bool;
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
    fn coop_webview_configure_idle(
        host: *mut c_void,
        delay_ms: u32,
        notify: unsafe extern "C" fn(*const c_void, i32),
    ) -> i32;
    fn coop_webview_navigate(host: *mut c_void, url: *const u16) -> i32;
    fn coop_webview_close(host: *mut c_void);
    fn coop_webview_suspend(host: *mut c_void);
    fn coop_webview_begin_prepare(host: *mut c_void) -> i32;
    fn coop_webview_prepare(host: *mut c_void) -> i32;
    fn coop_webview_destroy(host: *mut c_void);
}

struct WebViewCallbacks {
    inbound_tx: mpsc::Sender<String>,
    ready: Cell<bool>,
    resumed: Cell<bool>,
    browser_failed: Cell<bool>,
}

unsafe extern "C" fn on_lifecycle(ctx: *const c_void, event: i32) {
    let _ = std::panic::catch_unwind(|| {
        if ctx.is_null() || !ctx.cast::<WebViewCallbacks>().is_aligned() {
            return;
        }
        // SAFETY: only the owning STA calls this callback, before unsubscription.
        let callbacks = unsafe { &*ctx.cast::<WebViewCallbacks>() };
        match event {
            0 => callbacks.ready.set(false),
            1 => callbacks.ready.set(true),
            2 => callbacks.resumed.set(true),
            _ => return,
        }
        crate::native_host::signal_ui_wake();
    });
}

unsafe extern "C" fn on_web_message_cb(ctx: *const c_void, utf8_json: *const u8, len: usize) {
    let _ = std::panic::catch_unwind(|| {
        if ctx.is_null()
            || !ctx.cast::<WebViewCallbacks>().is_aligned()
            || utf8_json.is_null()
            || !(1..=16 * 1024 * 1024).contains(&len)
        {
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
    });
}

unsafe extern "C" fn on_process_failed_cb(ctx: *const c_void, kind: i32) {
    if ctx.is_null() || !ctx.cast::<WebViewCallbacks>().is_aligned() {
        return;
    }
    let _ = std::panic::catch_unwind(|| {
        if kind == 0 {
            // A tray-only host has no HWND, so the UI loop may consume the
            // wake without a refresh. Retire its standby before the next mount.
            // SAFETY: this STA owns the boxed context until unsubscription.
            let callbacks = unsafe { &*ctx.cast::<WebViewCallbacks>() };
            callbacks.browser_failed.set(true);
            callbacks.ready.set(false);
        }
        crate::native_host::recovery::request(kind);
    });
}

pub fn extract_url_origin(url: &str) -> String {
    let trimmed = url.trim();
    if let Some(scheme_end) = trimmed.find("://") {
        let after = &trimmed[scheme_end + 3..];
        let auth_end = after.find(['/', '?', '#']).unwrap_or(after.len());
        let origin = &trimmed[..scheme_end + 3 + auth_end];
        if origin.starts_with("http://")
            && let Some(host) = origin.strip_suffix(":80")
        {
            return host.to_owned();
        }
        return origin.to_owned();
    }
    APP_ORIGIN_WIN32.to_owned()
}

unsafe fn resource_text(ptr: *const u16, len: usize) -> Option<String> {
    if ptr.is_null() || !ptr.is_aligned() || !(1..=32_768).contains(&len) {
        return None;
    }
    // SAFETY: WebView2 lends len readable UTF-16 units for the duration of resolve.
    let units = unsafe { std::slice::from_raw_parts(ptr, len) };
    let text = String::from_utf16(units).ok()?;
    (!text.contains(['\0', '\r', '\n'])).then_some(text)
}

unsafe extern "C" fn resolve(
    store: *const c_void,
    url: *const u16,
    url_len: usize,
    range: *const u16,
    range_len: usize,
    ctx: *mut c_void,
    emit: Option<Emit>,
) -> bool {
    std::panic::catch_unwind(|| {
        let Some(emit) = emit else { return false };
        let store = store.cast::<InRamAssetStore>();
        if store.is_null() || !store.is_aligned() || ctx.is_null() {
            return false;
        }
        // SAFETY: the STA caller owns both input buffers until this callback returns.
        let Some(url) = (unsafe { resource_text(url, url_len) }) else {
            return false;
        };
        let Some(path) = url
            .strip_prefix(APP_ORIGIN_WIN32)
            .filter(|path| path.starts_with('/'))
        else {
            return false;
        };
        let range = if range_len == 0 {
            None
        } else {
            // SAFETY: a present Range uses the same counted UTF-16 convention as the URL.
            let Some(value) = (unsafe { resource_text(range, range_len) }) else {
                return false;
            };
            Some(value)
        };
        // SAFETY: WebView owns the boxed store until after native teardown on this STA.
        let store = unsafe { &*store };
        let response = store.borrow_response(path, range.as_deref());
        let mut headers = Vec::new();
        for (name, value) in &response.headers {
            headers.extend(name.encode_utf16());
            headers.extend(": ".encode_utf16());
            headers.extend(value.encode_utf16());
            headers.extend("\r\n".encode_utf16());
        }
        let body = if response.body.is_empty() {
            std::ptr::null()
        } else {
            response.body.as_ptr()
        };
        // SAFETY: emit copies both buffers into the caller's live reply before returning.
        unsafe {
            emit(
                ctx,
                response.status,
                headers.as_ptr(),
                headers.len(),
                body,
                response.body.len(),
            )
        }
    })
    .unwrap_or(false)
}

pub struct WebView {
    host: Option<NonNull<c_void>>,
    profile_dir: std::path::PathBuf,
    assets: Box<InRamAssetStore>,
    callbacks: Box<WebViewCallbacks>,
    inbound_rx: mpsc::Receiver<String>,
    active_origin: String,
}

impl WebView {
    pub fn new(profile_dir: &Path, assets: &InRamAssetStore) -> Result<Self, TrayWindowError> {
        let _ = std::fs::create_dir_all(profile_dir);
        let profile: Vec<_> = profile_dir.as_os_str().encode_wide().chain([0]).collect();
        let assets = Box::new(assets.clone());
        let context = std::ptr::from_ref(assets.as_ref()).cast();
        let mut raw = std::ptr::null_mut();
        // SAFETY: native creation retains only the stable boxed store address and callback.
        let hr = unsafe { coop_webview_create(profile.as_ptr(), context, resolve, &mut raw) };
        let host = NonNull::new(raw).ok_or_else(|| TrayWindowError::Lifecycle {
            reason: format!("create WebView2 environment: HRESULT {hr:#x}"),
        })?;
        let (inbound_tx, inbound_rx) = mpsc::channel(INBOUND_MESSAGE_CAPACITY);
        let callbacks = Box::new(WebViewCallbacks {
            inbound_tx,
            ready: Cell::new(false),
            resumed: Cell::new(false),
            browser_failed: Cell::new(false),
        });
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
        let cb_hr = if cb_hr < 0 {
            cb_hr
        } else {
            // SAFETY: uses the same context and unsubscription as the message callbacks.
            unsafe { coop_webview_configure_idle(host.as_ptr(), SUSPEND_DELAY_MS, on_lifecycle) }
        };
        if cb_hr < 0 {
            // SAFETY: destroy freshly created host before returning error.
            unsafe { coop_webview_destroy(host.as_ptr()) };
            return Err(TrayWindowError::Lifecycle {
                reason: format!("register WebView2 callbacks: HRESULT {cb_hr:#x}"),
            });
        }
        Ok(Self {
            host: Some(host),
            profile_dir: profile_dir.to_owned(),
            assets,
            callbacks,
            inbound_rx,
            active_origin: APP_ORIGIN_WIN32.to_owned(),
        })
    }

    pub fn active_origin(&self) -> &str {
        &self.active_origin
    }

    pub fn document_ready(&self) -> bool {
        self.callbacks.ready.get()
    }

    pub fn take_suspend_resume(&self) -> bool {
        self.callbacks.resumed.replace(false)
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
            coop_webview_post_message(self.host_ptr(), utf8_json.as_ptr(), utf8_json.len())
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
        if self.active_origin != origin {
            return Err(TrayWindowError::Lifecycle {
                reason: "WebView2 origin change requires a fresh document script".into(),
            });
        }
        let wide = wide_nul(url);
        // SAFETY: called on the creating STA thread; `wide` is NUL-terminated UTF-16.
        let hr = unsafe { coop_webview_navigate(self.host_ptr(), wide.as_ptr()) };
        if hr < 0 {
            return Err(TrayWindowError::Lifecycle {
                reason: format!("navigate WebView2: HRESULT {hr:#x}"),
            });
        }
        Ok(())
    }

    pub fn mount(
        &mut self,
        frame: &NativeWin32Frame,
        url: &str,
        script: &str,
    ) -> Result<(), TrayWindowError> {
        let origin = extract_url_origin(url);
        self.ensure_environment()?;
        let url_w = wide_nul(url);
        let guarded_script =
            format!("if (window === window.top && location.origin === '{origin}') {{ {script} }}");
        let script_w = wide_nul(&guarded_script);
        self.callbacks.ready.set(false);
        self.callbacks.resumed.set(false);
        // SAFETY: the controller is closed before the frame drops. Native code copies both strings.
        let hr = unsafe {
            coop_webview_mount(
                self.host_ptr(),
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

    pub fn reset_controller(&mut self, browser_failed: bool) -> Result<(), TrayWindowError> {
        if browser_failed {
            self.release_environment();
        } else {
            self.close();
        }
        self.ensure_environment()
    }

    fn host_ptr(&self) -> *mut c_void {
        self.host.map_or(std::ptr::null_mut(), NonNull::as_ptr)
    }

    fn ensure_environment(&mut self) -> Result<(), TrayWindowError> {
        if self.callbacks.browser_failed.get() {
            self.release_environment();
        }
        if self.host.is_none() {
            *self = Self::new(&self.profile_dir, &self.assets)?;
        }
        Ok(())
    }

    pub fn close(&mut self) {
        // SAFETY: the environment outlives its current controller.
        unsafe { coop_webview_close(self.host_ptr()) }
        // Never attribute messages from the retired document to a replacement origin.
        while self.inbound_rx.try_recv().is_ok() {}
    }

    pub fn suspend(&mut self) {
        // SAFETY: closes the main controller while keeping standby/parking alive for warm tray restore.
        unsafe { coop_webview_suspend(self.host_ptr()) }
        while self.inbound_rx.try_recv().is_ok() {}
    }

    pub(crate) fn begin_prepare(&mut self) -> Result<(), TrayWindowError> {
        // SAFETY: this STA owns the host. No document, boot script or origin is
        // supplied until mount joins the pending controller after authentication.
        let hr = unsafe { coop_webview_begin_prepare(self.host_ptr()) };
        if hr < 0 {
            return Err(TrayWindowError::Lifecycle {
                reason: format!("start WebView2 controller: HRESULT {hr:#x}"),
            });
        }
        Ok(())
    }

    pub fn prepare(&mut self) -> Result<(), TrayWindowError> {
        self.ensure_environment()?;
        // SAFETY: prepares an empty controller on this environment's STA.
        let hr = unsafe { coop_webview_prepare(self.host_ptr()) };
        if hr < 0 {
            return Err(TrayWindowError::Lifecycle {
                reason: format!("prepare WebView2 controller: HRESULT {hr:#x}"),
            });
        }
        Ok(())
    }

    fn release_environment(&mut self) {
        let Some(host) = self.host.take() else { return };
        // SAFETY: take retires the sole STA handle. Both boxed contexts remain live
        // until native teardown has unsubscribed and closed all controllers.
        unsafe {
            let _ = coop_webview_set_callbacks(host.as_ptr(), std::ptr::null(), None, None);
            coop_webview_destroy(host.as_ptr());
        }
        self.callbacks.ready.set(false);
        self.callbacks.resumed.set(false);
        self.callbacks.browser_failed.set(false);
        self.active_origin.clear();
        self.inbound_rx.close();
        while self.inbound_rx.try_recv().is_ok() {}
    }
}

impl Drop for WebView {
    fn drop(&mut self) {
        self.release_environment();
    }
}

#[cfg(test)]
#[path = "webview2_ffi/tests.rs"]
mod tests;
