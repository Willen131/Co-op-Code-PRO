//! Pure Win32/GDI DPI-aware StartupWindow backend with zero polling and re-entrancy guards.

use std::cell::RefCell;
use std::path::Path;
use std::ptr;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::Foundation::{
    ERROR_CLASS_ALREADY_EXISTS, GetLastError, HMODULE, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{InvalidateRect, UpdateWindow};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow,
    GWLP_USERDATA, GetWindowLongPtrW, HMENU, ICON_BIG, ICON_SMALL, IDC_ARROW, LoadCursorW,
    RegisterClassExW, SW_HIDE, SW_SHOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SendMessageW,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_CLOSE, WM_COMMAND,
    WM_DPICHANGED, WM_DRAWITEM, WM_ERASEBKGND, WM_NCCREATE, WM_NCDESTROY, WM_PAINT, WM_SETICON,
    WM_SETTINGCHANGE, WM_THEMECHANGED, WNDCLASSEXW, WS_CAPTION, WS_CHILD, WS_CLIPCHILDREN,
    WS_EX_APPWINDOW, WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};

use super::model::{
    DEFAULT_DPI, IDM_QUIT, LayoutMetrics, PaintSnapshot, StartupSettings, StartupState,
    center_in_work_area, clamp_dpi, quit_button_text, resolve_locale,
};

mod paint;
use paint::{DrawItemStruct, GdiResources, draw_quit_button, paint_window, wide_nul};

const WINDOW_CLASS: &str = "CoopCodeStartupSplashWindow";
const WINDOW_STYLE: u32 = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
const WINDOW_EX_STYLE: u32 = WS_EX_APPWINDOW;
const BS_OWNERDRAW: u32 = 0x0000_000B;

mod frame;
use frame::{apply_dwm_theme, outer_size_for_dpi, primary_work_area, system_dark_mode};

struct AtomicGuard<'a>(&'a AtomicBool);
impl<'a> AtomicGuard<'a> {
    fn try_enter(flag: &'a AtomicBool) -> Option<Self> {
        if flag.swap(true, Ordering::AcqRel) {
            None
        } else {
            Some(Self(flag))
        }
    }
}
impl Drop for AtomicGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct SharedWindowState {
    close_requested: AtomicBool,
    quit_requested: AtomicBool,
    destroyed: AtomicBool,
    in_paint: AtomicBool,
    in_dpi_change: AtomicBool,
    in_show_hide: AtomicBool,
    in_theme_sync: AtomicBool,
    dpi: AtomicU32,
    quit_hwnd: AtomicUsize,
    gdi: RefCell<Option<Rc<GdiResources>>>,
    state: Mutex<StartupState>,
}

struct CreateParam {
    shared: Option<Rc<SharedWindowState>>,
}

impl SharedWindowState {
    fn new(state: StartupState) -> Self {
        Self {
            close_requested: AtomicBool::new(false),
            quit_requested: AtomicBool::new(false),
            destroyed: AtomicBool::new(false),
            in_paint: AtomicBool::new(false),
            in_dpi_change: AtomicBool::new(false),
            in_show_hide: AtomicBool::new(false),
            in_theme_sync: AtomicBool::new(false),
            dpi: AtomicU32::new(DEFAULT_DPI),
            quit_hwnd: AtomicUsize::new(0),
            gdi: RefCell::new(None),
            state: Mutex::new(state),
        }
    }

    // Win32 can dispatch WM_DPICHANGED or WM_NCDESTROY during paint. Pin only
    // the current frame's resources and release the borrow before calling Win32.
    fn resources(&self) -> Option<Rc<GdiResources>> {
        self.gdi.borrow().clone()
    }

    fn snapshot(&self) -> PaintSnapshot {
        let dpi = self.dpi.load(Ordering::Acquire);
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.snapshot(dpi)
    }
}

fn ensure_window_class(instance: HMODULE) -> Result<(), String> {
    static REGISTERED: OnceLock<Result<(), String>> = OnceLock::new();
    REGISTERED
        .get_or_init(|| {
            let class_name = wide_nul(WINDOW_CLASS);
            // SAFETY: registers the splash window class once per process.
            let atom = unsafe {
                let wc = WNDCLASSEXW {
                    cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                    style: CS_HREDRAW | CS_VREDRAW,
                    lpfnWndProc: Some(wnd_proc),
                    cbClsExtra: 0,
                    cbWndExtra: 0,
                    hInstance: instance,
                    hIcon: ptr::null_mut(),
                    hCursor: LoadCursorW(ptr::null_mut(), IDC_ARROW),
                    hbrBackground: ptr::null_mut(),
                    lpszMenuName: ptr::null(),
                    lpszClassName: class_name.as_ptr(),
                    hIconSm: ptr::null_mut(),
                };
                RegisterClassExW(&wc)
            };
            if atom != 0 {
                return Ok(());
            }
            // SAFETY: GetLastError reads this thread's last Win32 error code.
            let err = unsafe { GetLastError() };
            if err == ERROR_CLASS_ALREADY_EXISTS {
                Ok(())
            } else {
                Err(format!("RegisterClassExW failed ({err})"))
            }
        })
        .clone()
}

fn sync_gdi_resources(hwnd: HWND, shared: &SharedWindowState, instance: HMODULE, dpi: u32) {
    let res = Rc::new(GdiResources::create(instance, dpi));
    if shared.destroyed.load(Ordering::Acquire) {
        return;
    }
    // Keep both generations live until WM_SETICON replaces or clears each icon.
    let _previous = shared.gdi.replace(Some(Rc::clone(&res)));
    for (kind, icon) in [
        (ICON_BIG, res.logo_icon.raw()),
        (ICON_SMALL, res.small_icon.raw()),
    ] {
        if !shared.resources().is_some_and(|now| Rc::ptr_eq(&res, &now)) {
            break;
        }
        // SAFETY: this STA owns both the live HWND and its non-shared icons.
        unsafe {
            let _ = SendMessageW(hwnd, WM_SETICON, kind as usize, icon as isize);
        }
    }
}

fn invalidate_window(hwnd: HWND, quit_hwnd: usize) {
    // SAFETY: invalidates owned live HWNDs without erasing background (double-buffered).
    unsafe {
        let _ = InvalidateRect(hwnd, ptr::null(), 0);
        if quit_hwnd != 0 {
            let _ = InvalidateRect(quit_hwnd as HWND, ptr::null(), 0);
        }
    }
}

fn handle_dpi_changed(hwnd: HWND, shared: &SharedWindowState, wparam: WPARAM, lparam: LPARAM) {
    let Some(_guard) = AtomicGuard::try_enter(&shared.in_dpi_change) else {
        return;
    };
    let raw_dpi = ((wparam >> 16) & 0xFFFF) as u32;
    let fallback = (wparam & 0xFFFF) as u32;
    let dpi = clamp_dpi(if raw_dpi != 0 { raw_dpi } else { fallback });
    shared.dpi.store(dpi, Ordering::Release);
    let (outer_w, outer_h) = outer_size_for_dpi(dpi);
    let layout = LayoutMetrics::for_dpi(dpi);
    // SAFETY: `lparam` points to Windows' suggested RECT when non-zero; `hwnd` is live.
    unsafe {
        let instance = GetModuleHandleW(ptr::null());
        sync_gdi_resources(hwnd, shared, instance, dpi);
        if shared.destroyed.load(Ordering::Acquire) {
            return;
        }
        if lparam != 0 {
            let suggested = &*(lparam as *const RECT);
            let _ = SetWindowPos(
                hwnd,
                ptr::null_mut(),
                suggested.left,
                suggested.top,
                outer_w,
                outer_h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        } else {
            let _ = SetWindowPos(
                hwnd,
                ptr::null_mut(),
                0,
                0,
                outer_w,
                outer_h,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOMOVE,
            );
        }
        let quit_hwnd = shared.quit_hwnd.load(Ordering::Acquire);
        if quit_hwnd != 0 {
            let b = layout.quit_button;
            let _ = SetWindowPos(
                quit_hwnd as HWND,
                ptr::null_mut(),
                b.left,
                b.top,
                b.width(),
                b.height(),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        invalidate_window(hwnd, quit_hwnd);
    }
}

fn handle_theme_sync(hwnd: HWND, shared: &SharedWindowState) {
    let Some(_guard) = AtomicGuard::try_enter(&shared.in_theme_sync) else {
        return;
    };
    let sys_dark = system_dark_mode();
    let (changed, is_dark, visible) = {
        let mut st = shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let changed = st.refresh_system_theme(sys_dark);
        (changed, st.is_dark(), st.is_visible())
    };
    if changed {
        apply_dwm_theme(hwnd, is_dark);
        if visible {
            invalidate_window(hwnd, shared.quit_hwnd.load(Ordering::Acquire));
        }
    }
}

mod messages;
use messages::wnd_proc;

pub(super) struct Win32StartupWindow {
    hwnd: usize,
    shared: Rc<SharedWindowState>,
}

impl Win32StartupWindow {
    pub(super) fn new(home: &Path) -> Result<Self, String> {
        // SAFETY: retrieves the current process module handle.
        let instance = unsafe { GetModuleHandleW(ptr::null()) };
        ensure_window_class(instance)?;

        let settings = StartupSettings::load(home);
        let locale = resolve_locale(
            settings.language.as_deref(),
            coop_desktop::win32_dialogs::detect_system_locale().as_deref(),
        );
        let state = StartupState::new(settings.theme_mode, system_dark_mode(), locale);
        let is_dark = state.is_dark();
        let shared = Rc::new(SharedWindowState::new(state));
        let mut param = CreateParam {
            shared: Some(Rc::clone(&shared)),
        };

        let class_name = wide_nul(WINDOW_CLASS);
        let title = wide_nul("Co-op Code");
        let (init_w, init_h) = outer_size_for_dpi(DEFAULT_DPI);
        // SAFETY: creates a hidden splash window on the caller's STA thread; `param` lives through the call.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE,
                class_name.as_ptr(),
                title.as_ptr(),
                WINDOW_STYLE,
                0,
                0,
                init_w,
                init_h,
                ptr::null_mut(),
                ptr::null_mut(),
                instance,
                ptr::from_mut(&mut param).cast(),
            )
        };
        if hwnd.is_null() {
            // SAFETY: reads thread-local last Win32 error.
            let err = unsafe { GetLastError() };
            return Err(format!("CreateWindowExW failed ({err})"));
        }

        // SAFETY: `hwnd` is newly created and owned by this struct.
        let dpi = clamp_dpi(unsafe { GetDpiForWindow(hwnd) });
        shared.dpi.store(dpi, Ordering::Release);
        let (outer_w, outer_h) = outer_size_for_dpi(dpi);
        let (x, y) = center_in_work_area(primary_work_area(), outer_w, outer_h);
        // SAFETY: positions the hidden window centered on the primary monitor work area.
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                ptr::null_mut(),
                x,
                y,
                outer_w,
                outer_h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        apply_dwm_theme(hwnd, is_dark);
        sync_gdi_resources(hwnd, &shared, instance, dpi);
        if shared.destroyed.load(Ordering::Acquire) {
            return Err("Splash window closed during creation".into());
        }

        let layout = LayoutMetrics::for_dpi(dpi);
        let btn_class = wide_nul("BUTTON");
        let btn_text = wide_nul(quit_button_text(locale));
        let b = layout.quit_button;
        // SAFETY: creates owner-drawn child button with ID `IDM_QUIT` (1002) owned by `hwnd`.
        let quit_hwnd = unsafe {
            CreateWindowExW(
                0,
                btn_class.as_ptr(),
                btn_text.as_ptr(),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_OWNERDRAW,
                b.left,
                b.top,
                b.width(),
                b.height(),
                hwnd,
                IDM_QUIT as HMENU,
                instance,
                ptr::null(),
            )
        };
        if !quit_hwnd.is_null() {
            shared
                .quit_hwnd
                .store(quit_hwnd as usize, Ordering::Release);
        }

        Ok(Self {
            hwnd: hwnd as usize,
            shared,
        })
    }

    pub(super) fn update(&mut self, stage: &str, heavy: bool) {
        if self.shared.destroyed.load(Ordering::Acquire) || self.hwnd == 0 {
            return;
        }
        let (changed, visible) = {
            let mut st = self
                .shared
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let changed = st.update(stage, heavy);
            (changed, st.is_visible())
        };
        if changed && visible {
            invalidate_window(
                self.hwnd as HWND,
                self.shared.quit_hwnd.load(Ordering::Acquire),
            );
        }
    }

    pub(super) fn show(&mut self) {
        if self.shared.destroyed.load(Ordering::Acquire) || self.hwnd == 0 {
            return;
        }
        let Some(_guard) = AtomicGuard::try_enter(&self.shared.in_show_hide) else {
            return;
        };
        let became_visible = {
            let mut st = self
                .shared
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.set_visible(true)
        };
        if became_visible {
            let hwnd = self.hwnd as HWND;
            // SAFETY: reveals owned live HWND and paints its initial frame synchronously.
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOW);
                invalidate_window(hwnd, self.shared.quit_hwnd.load(Ordering::Acquire));
                let _ = UpdateWindow(hwnd);
            }
        }
        // SAFETY: an activation may raise an already-visible window on this STA.
        unsafe { SetForegroundWindow(self.hwnd as HWND) };
    }
}

impl Win32StartupWindow {
    pub(super) fn hide(&mut self) {
        if self.shared.destroyed.load(Ordering::Acquire) || self.hwnd == 0 {
            return;
        }
        let Some(_guard) = AtomicGuard::try_enter(&self.shared.in_show_hide) else {
            return;
        };
        let became_hidden = {
            let mut st = self
                .shared
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.set_visible(false)
        };
        if became_hidden {
            // SAFETY: hides owned live HWND.
            unsafe {
                let _ = ShowWindow(self.hwnd as HWND, SW_HIDE);
            }
        }
    }

    pub(super) fn take_close(&mut self) -> bool {
        self.shared.close_requested.swap(false, Ordering::AcqRel)
    }

    pub(super) fn take_quit(&mut self) -> bool {
        self.shared.quit_requested.swap(false, Ordering::AcqRel)
    }

    pub(super) fn destroy(&mut self) {
        if self.shared.destroyed.swap(true, Ordering::AcqRel) {
            return;
        }
        let hwnd = std::mem::replace(&mut self.hwnd, 0);
        if hwnd != 0 {
            // SAFETY: destroys the Win32 window once on its owning STA; WM_NCDESTROY reclaims GWLP_USERDATA.
            unsafe {
                let _ = DestroyWindow(hwnd as HWND);
            }
        }
    }

    #[cfg(test)]
    pub(super) fn hwnd(&self) -> usize {
        self.hwnd
    }

    #[cfg(test)]
    pub(super) fn dpi(&self) -> u32 {
        self.shared.dpi.load(Ordering::Acquire)
    }

    pub(super) fn snapshot(&self) -> PaintSnapshot {
        self.shared.snapshot()
    }

    #[cfg(test)]
    pub(super) fn is_visible(&self) -> bool {
        self.shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_visible()
    }
}

#[test]
fn reentrant_paint_destroy_releases_only_after_last_frame() -> Result<(), Box<dyn std::error::Error>>
{
    use windows_sys::Win32::Graphics::Gdi::{GetObjectType, OBJ_FONT};

    let home = super::tests::TempHome::new("nested-destroy")?;
    let win = super::StartupWindow::new(&home.0)?;
    let hwnd = win.inner.hwnd() as HWND;
    let state = &win.inner.shared;
    let first = state.resources().ok_or("missing initial frame")?;
    let previous = Rc::downgrade(&first);
    // SAFETY: synchronous message to the live test HWND on the owning STA.
    unsafe { SendMessageW(hwnd, WM_DPICHANGED, (144 << 16) | 144, 0) };
    let next = state.resources().ok_or("missing DPI replacement")?;
    assert!(!Rc::ptr_eq(&first, &next));
    // SAFETY: a frame keeps its font alive through replacement.
    assert_eq!(
        unsafe { GetObjectType(first.title_font.raw()) },
        OBJ_FONT as u32
    );
    drop(first);
    assert!(previous.upgrade().is_none());

    let last = Rc::downgrade(&next);
    // SAFETY: destroy the live test HWND on its owning thread.
    assert_ne!(unsafe { DestroyWindow(hwnd) }, 0);
    assert!(state.resources().is_none());
    // SAFETY: the final draw still owns its font through WM_NCDESTROY.
    assert_eq!(
        unsafe { GetObjectType(next.title_font.raw()) },
        OBJ_FONT as u32
    );
    drop(next);
    assert!(last.upgrade().is_none());
    Ok(())
}
