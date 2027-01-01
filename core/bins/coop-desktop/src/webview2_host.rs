//! Own the Win32 frame and warm WebView2 environment on the host STA.
//! Close the controller before destroying its HWND. Only serve the local app origin.

use std::ffi::{OsString, c_void};
use std::num::NonZeroUsize;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use coop_ffi_desktop_os::{TitlebarAppearance, TitlebarSubclassGuard};

use super::{TrayWindowError, WindowBounds};

#[path = "webview2_ffi.rs"]
mod ffi;
pub use ffi::WebView;

const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
const WS_CLIPCHILDREN: u32 = 0x0200_0000;
pub(crate) const HOST_WINDOW_STYLE: u32 = WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN;
const SW_HIDE: i32 = 0;
const SW_SHOW: i32 = 5;
const PM_REMOVE: u32 = 0x0001;
const WM_SIZE: u32 = 0x0005;
const WM_ACTIVATE: u32 = 0x0006;
const WM_CLOSE: u32 = 0x0010;
const WM_NCDESTROY: u32 = 0x0082;
const WM_QUIT: u32 = 0x0012;
const WM_ERASEBKGND: u32 = 0x0014;
const WM_SHOWWINDOW: u32 = 0x0018;
const WM_SETTINGCHANGE: u32 = 0x001A;
const WM_POWERBROADCAST: u32 = 0x0218;
const PBT_APMRESUMEAUTOMATIC: usize = 18;
const PBT_APMRESUMESUSPEND: usize = 7;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_RBUTTONDOWN: u32 = 0x0204;
const WM_APP_TRAY_RESTORE: u32 = 0x8001;
const SIZE_MINIMIZED: usize = 1;
const DC_BRUSH: i32 = 18;
const QS_ALLINPUT: u32 = 0x04FF;
const MWMO_INPUTAVAILABLE: u32 = 0x0004;
const WAIT_FAILED: u32 = 0xFFFF_FFFF;
pub const WAIT_INFINITE: u32 = 0xFFFF_FFFF;

static HOST_BG_RGB: AtomicU32 = AtomicU32::new(0x0012_1213);
static SYSTEM_THEME_CHANGED: AtomicBool = AtomicBool::new(false);
#[derive(Default)]
struct Visibility {
    minimized: bool,
    hidden: bool,
    power_resume: bool,
    reported: Option<bool>,
}

impl Visibility {
    fn take_change(&mut self) -> Option<bool> {
        let visible = !self.minimized && !self.hidden;
        (self.reported.replace(visible) != Some(visible)).then_some(visible)
    }
}

thread_local! {
    static WINDOWS: std::cell::RefCell<std::collections::HashMap<usize, Visibility>> =
        std::cell::RefCell::default();
}

pub fn set_host_bg_rgb(argb: u32) {
    HOST_BG_RGB.store(argb & 0x00FF_FFFF, Ordering::Release);
}

pub fn take_system_theme_changed() -> bool {
    SYSTEM_THEME_CHANGED.swap(false, Ordering::AcqRel)
}

pub fn take_window_visibility_changed(hwnd: Option<usize>) -> Option<bool> {
    WINDOWS.with_borrow_mut(|windows| windows.get_mut(&hwnd?)?.take_change())
}

pub(super) fn take_power_resume(hwnd: Option<usize>) -> bool {
    WINDOWS.with_borrow_mut(|windows| {
        hwnd.and_then(|id| windows.get_mut(&id))
            .is_some_and(|state| std::mem::take(&mut state.power_resume))
    })
}

pub(super) fn is_foreground_visible(hwnd: Option<usize>) -> bool {
    WINDOWS.with_borrow(|windows| {
        hwnd.and_then(|id| windows.get(&id))
            .is_some_and(|state| !state.hidden && !state.minimized)
    })
}

#[repr(C)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
struct Msg {
    hwnd: *mut c_void,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    pt: Point,
    lprivate: u32,
}

#[repr(C)]
struct WndClassExW {
    cb_size: u32,
    style: u32,
    lpfn_wnd_proc: unsafe extern "system" fn(*mut c_void, u32, usize, isize) -> isize,
    cb_cls_extra: i32,
    cb_wnd_extra: i32,
    h_instance: *mut c_void,
    h_icon: *mut c_void,
    h_cursor: *mut c_void,
    hbr_background: *mut c_void,
    lpsz_menu_name: *const u16,
    lpsz_class_name: *const u16,
    h_icon_sm: *mut c_void,
}

unsafe extern "system" {
    fn PostThreadMessageW(id: u32, msg: u32, wparam: usize, lparam: isize) -> i32;
    fn GetModuleHandleW(name: *const u16) -> *mut c_void;
    fn LoadImageW(
        instance: *mut c_void,
        name: *const u16,
        kind: u32,
        x: i32,
        y: i32,
        flags: u32,
    ) -> *mut c_void;
    fn SetForegroundWindow(hwnd: *mut c_void) -> i32;
    fn RegisterClassExW(wc: *const WndClassExW) -> u16;
    fn CreateWindowExW(
        ex_style: u32,
        class_name: *const u16,
        window_name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        parent: *mut c_void,
        menu: *mut c_void,
        instance: *mut c_void,
        param: *mut c_void,
    ) -> *mut c_void;
    fn ShowWindow(hwnd: *mut c_void, cmd_show: i32) -> i32;
    fn IsWindowVisible(hwnd: *mut c_void) -> i32;
    fn IsIconic(hwnd: *mut c_void) -> i32;
    fn GetClientRect(hwnd: *mut c_void, rect: *mut Rect) -> i32;
    fn FillRect(hdc: *mut c_void, rect: *const Rect, brush: *mut c_void) -> i32;
    fn GetForegroundWindow() -> *mut c_void;
    fn DestroyWindow(hwnd: *mut c_void) -> i32;
    fn PeekMessageW(msg: *mut Msg, hwnd: *mut c_void, min: u32, max: u32, remove: u32) -> i32;
    fn TranslateMessage(msg: *const Msg) -> i32;
    fn DispatchMessageW(msg: *const Msg) -> isize;
    fn DefWindowProcW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize;
    fn MsgWaitForMultipleObjectsEx(
        count: u32,
        handles: *const *mut c_void,
        millis: u32,
        wake_mask: u32,
        flags: u32,
    ) -> u32;
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn GetStockObject(index: i32) -> *mut c_void;
    fn SetDCBrushColor(hdc: *mut c_void, color: u32) -> u32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateEventW(
        attrs: *const c_void,
        manual_reset: i32,
        initial_state: i32,
        name: *const u16,
    ) -> *mut c_void;
    fn GetCurrentThreadId() -> u32;
    fn SetEvent(handle: *mut c_void) -> i32;
    fn CloseHandle(handle: *mut c_void) -> i32;
}

/// Auto-reset Win32 event shared across threads to wake the STA `MsgWaitForMultipleObjectsEx` loop.
pub struct UiWakeEvent {
    handle: *mut c_void,
    thread_id: u32,
    failed: std::sync::atomic::AtomicBool,
}

// SAFETY: Win32 event kernel HANDLEs are explicitly thread-safe for `SetEvent` and wait calls.
unsafe impl Send for UiWakeEvent {}
// SAFETY: Win32 event kernel HANDLEs are explicitly thread-safe for `SetEvent` and wait calls.
unsafe impl Sync for UiWakeEvent {}

impl UiWakeEvent {
    pub fn new() -> Result<Self, TrayWindowError> {
        // SAFETY: creates an unnamed auto-reset kernel event initially nonsignaled.
        let handle = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if handle.is_null() {
            return Err(TrayWindowError::Lifecycle {
                reason: String::from("CreateEventW failed for UI wake event"),
            });
        }
        // SAFETY: created on the thread which owns the pump.
        Ok(Self {
            handle,
            thread_id: unsafe { GetCurrentThreadId() },
            failed: false.into(),
        })
    }

    pub fn signal(&self) {
        // SAFETY: the event remains owned here. WM_NULL also wakes the creating thread.
        unsafe {
            if SetEvent(self.handle) == 0 {
                self.failed
                    .store(true, std::sync::atomic::Ordering::Release);
                let _ = PostThreadMessageW(self.thread_id, 0, 0, 0);
            }
        }
    }

    pub fn wait_or_message(&self, timeout_ms: u32) -> bool {
        let handles = [self.handle];
        // SAFETY: passes a valid 1-element handle array on the STA thread.
        let res = unsafe {
            MsgWaitForMultipleObjectsEx(
                1,
                handles.as_ptr(),
                timeout_ms,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            )
        };
        res != WAIT_FAILED && !self.failed.load(std::sync::atomic::Ordering::Acquire)
    }
}

impl Drop for UiWakeEvent {
    fn drop(&mut self) {
        // SAFETY: new rejects null and we own this handle.
        unsafe {
            CloseHandle(self.handle);
        }
    }
}

fn erase_background(hwnd: *mut c_void, hdc: *mut c_void) -> bool {
    let rgb = HOST_BG_RGB.load(Ordering::Acquire);
    let bgr = ((rgb & 0xFF) << 16) | (rgb & 0xFF00) | ((rgb >> 16) & 0xFF);
    let mut rect = Rect {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: WM_ERASEBKGND lends us the DC. Restore its color even on FillRect failure.
    unsafe {
        if hdc.is_null() || GetClientRect(hwnd, &mut rect) == 0 {
            return false;
        }
        let brush = GetStockObject(DC_BRUSH);
        if brush.is_null() {
            return false;
        }
        let previous = SetDCBrushColor(hdc, bgr);
        if previous == windows_sys::Win32::Graphics::Gdi::CLR_INVALID {
            return false;
        }
        let painted = FillRect(hdc, &rect, brush);
        let _ = SetDCBrushColor(hdc, previous);
        painted != 0
    }
}

unsafe extern "system" fn host_wnd_proc(
    hwnd: *mut c_void,
    msg: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    if hwnd.is_null() {
        return 0;
    }
    std::panic::catch_unwind(|| match msg {
        WM_CLOSE => {
            super::request_close_to_tray();
            0
        }
        WM_APP_TRAY_RESTORE => {
            super::request_tray_restore();
            0
        }
        WM_ERASEBKGND if erase_background(hwnd, wparam as *mut c_void) => 1,
        WM_POWERBROADCAST if matches!(wparam, PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND) => {
            WINDOWS.with_borrow_mut(|windows| {
                if let Some(state) = windows.get_mut(&(hwnd as usize)) {
                    state.power_resume = true;
                }
            });
            super::signal_ui_wake();
            1
        }
        WM_SETTINGCHANGE => {
            // Broadcast lParam may be a foreign pointer. Re-read the system theme on the STA.
            SYSTEM_THEME_CHANGED.store(true, Ordering::Release);
            super::signal_ui_wake();
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_SIZE | WM_SHOWWINDOW => {
            let changed = WINDOWS.with_borrow_mut(|windows| {
                let Some(state) = windows.get_mut(&(hwnd as usize)) else {
                    return false;
                };
                let old_idle = state.hidden || state.minimized;
                if msg == WM_SIZE {
                    // SIZE_MAXSHOW / SIZE_MAXHIDE describe a different window.
                    if wparam <= 2 {
                        // SAFETY: hwnd is the current window on its owning STA.
                        state.minimized =
                            wparam == SIZE_MINIMIZED || unsafe { IsIconic(hwnd) != 0 };
                    }
                } else {
                    state.hidden = wparam == 0;
                }
                old_idle != (state.hidden || state.minimized)
            });
            if changed {
                super::signal_ui_wake();
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_NCDESTROY => {
            WINDOWS.with_borrow_mut(|windows| windows.remove(&(hwnd as usize)));
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
            crate::win32_dialogs::menu::cancel();
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_ACTIVATE if (wparam & 0xFFFF) == 0 => {
            crate::win32_dialogs::menu::cancel();
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        _ => {
            // SAFETY: delegates unhandled window messages to Win32 default procedure.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    })
    .unwrap_or_else(|_| unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) })
}

pub(super) fn wide_nul(s: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt as _;
    OsString::from(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn ensure_class_registered() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let class_name = wide_nul("CoopCodeNativeHostWindow");
        // SAFETY: queries current process module handle and registers static WndClassExW once.
        unsafe {
            let h_instance = GetModuleHandleW(std::ptr::null());
            let icon = |size| LoadImageW(h_instance, 101usize as *const u16, 1, size, size, 0x8000);
            let wc = WndClassExW {
                cb_size: std::mem::size_of::<WndClassExW>() as u32,
                style: 0,
                lpfn_wnd_proc: host_wnd_proc,
                cb_cls_extra: 0,
                cb_wnd_extra: 0,
                h_instance,
                h_icon: icon(32),
                h_icon_sm: icon(16),
                h_cursor: std::ptr::null_mut(),
                hbr_background: std::ptr::null_mut(),
                lpsz_menu_name: std::ptr::null(),
                lpsz_class_name: class_name.as_ptr(),
            };
            let _ = RegisterClassExW(&wc);
        }
    });
}

pub struct NativeWin32Frame {
    hwnd: NonZeroUsize,
    titlebar_guard: Option<TitlebarSubclassGuard>,
}

impl NativeWin32Frame {
    pub fn create(
        bounds: WindowBounds,
        appearance: TitlebarAppearance,
        visible: bool,
    ) -> Result<Self, TrayWindowError> {
        ensure_class_registered();
        set_host_bg_rgb(appearance.bg_argb);
        let class_name = wide_nul("CoopCodeNativeHostWindow");
        let title = wide_nul("Co-op Code");
        // SAFETY: class is registered in this process; pointers remain valid across CreateWindowExW.
        let raw_hwnd = unsafe {
            let h_instance = GetModuleHandleW(std::ptr::null());
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                title.as_ptr(),
                HOST_WINDOW_STYLE,
                bounds.x,
                bounds.y,
                bounds.width.max(320) as i32,
                bounds.height.max(240) as i32,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                h_instance,
                std::ptr::null_mut(),
            )
        };
        let Some(hwnd) = NonZeroUsize::new(raw_hwnd as usize) else {
            return Err(TrayWindowError::Lifecycle {
                reason: String::from("CreateWindowExW returned null HWND"),
            });
        };
        let guard = match TitlebarSubclassGuard::attach(hwnd, appearance) {
            Ok(g) => g,
            Err(err) => {
                // SAFETY: destroys freshly created HWND on subclass failure.
                unsafe {
                    let _ = DestroyWindow(raw_hwnd);
                }
                return Err(TrayWindowError::Lifecycle {
                    reason: format!("attach Win11 titlebar subclass: {err}"),
                });
            }
        };
        // SAFETY: toggles visibility on owned top-level HWND.
        unsafe {
            let cmd = if !visible {
                SW_HIDE
            } else if bounds.is_maximized {
                3
            } else {
                SW_SHOW
            };
            let _ = ShowWindow(raw_hwnd, cmd);
        }
        // SW_SHOWMAXIMIZED need not send WM_SHOWWINDOW.
        let state = Visibility {
            minimized: unsafe { IsIconic(raw_hwnd) != 0 },
            hidden: unsafe { IsWindowVisible(raw_hwnd) == 0 },
            power_resume: false,
            reported: None,
        };
        WINDOWS.with_borrow_mut(|windows| windows.insert(hwnd.get(), state));
        Ok(Self {
            hwnd,
            titlebar_guard: Some(guard),
        })
    }

    pub const fn hwnd_usize(&self) -> usize {
        self.hwnd.get()
    }

    pub fn activate(&self) {
        const SW_RESTORE: i32 = 9;
        let hwnd = self.hwnd.get() as *mut c_void;
        // SAFETY: the owned window lives on this UI thread; preserve maximized state unless iconic.
        unsafe {
            let cmd = if IsIconic(hwnd) != 0 {
                SW_RESTORE
            } else {
                SW_SHOW
            };
            let _ = ShowWindow(hwnd, cmd);
            let _ = SetForegroundWindow(hwnd);
        }
    }

    pub fn set_zoom(&mut self, zoom: f64) {
        if let Some(guard) = &mut self.titlebar_guard
            && let Err(err) = guard.set_zoom(zoom)
        {
            tracing::debug!(%err, zoom, "failed to sync titlebar zoom");
        }
    }

    pub fn update_appearance(&mut self, appearance: TitlebarAppearance) {
        set_host_bg_rgb(appearance.bg_argb);
        if let Some(guard) = &mut self.titlebar_guard
            && let Err(err) = guard.update_metrics(appearance)
        {
            tracing::debug!(%err, "failed to update titlebar theme metrics");
        }
    }
}

impl Drop for NativeWin32Frame {
    fn drop(&mut self) {
        drop(self.titlebar_guard.take());
        let raw = self.hwnd.get() as *mut c_void;
        // SAFETY: detaches subclass first, then destroys owned top-level HWND on UI thread.
        unsafe {
            let _ = DestroyWindow(raw);
        }
    }
}

pub fn foreground_hwnd() -> usize {
    // SAFETY: no input pointers and the borrowed handle is only compared.
    unsafe { GetForegroundWindow() as usize }
}

pub fn pump_messages() -> bool {
    pump_messages_bounded(64)
}

pub fn pump_messages_bounded(max_msgs: usize) -> bool {
    let mut msg = Msg {
        hwnd: std::ptr::null_mut(),
        message: 0,
        wparam: 0,
        lparam: 0,
        time: 0,
        pt: Point { x: 0, y: 0 },
        lprivate: 0,
    };
    let mut processed = 0usize;
    // SAFETY: drains up to `max_msgs` pending thread messages without blocking.
    unsafe {
        while processed < max_msgs
            && PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0
        {
            if msg.message == WM_QUIT {
                super::request_host_quit();
                return false;
            }
            let _ = TranslateMessage(&msg);
            let _ = DispatchMessageW(&msg);
            processed += 1;
        }
        PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, 0) != 0
    }
}

#[cfg(test)]
#[path = "webview2_host_tests.rs"]
mod tests;
