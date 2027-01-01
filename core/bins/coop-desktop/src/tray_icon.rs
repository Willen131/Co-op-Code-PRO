//! Real Win32 Shell_NotifyIconW system tray icon on a persistent hidden message window
//! Alive for full process lifetime even when main HWND is destroyed; left-click restores, right-click shows Show/Quit menu

#[cfg(windows)]
pub mod startup;

#[cfg(windows)]
mod win32 {
    use std::ffi::{OsStr, c_void};
    use std::os::windows::ffi::OsStrExt as _;
    use std::sync::Once;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use parking_lot::Mutex;

    use crate::native_host::{request_host_quit, request_tray_restore};

    static TASKBAR_CREATED_MSG: AtomicU32 = AtomicU32::new(0);
    static TRAY_MENU_OPEN: AtomicBool = AtomicBool::new(false);
    static TRAY_DARK_THEME: AtomicBool = AtomicBool::new(true);

    #[derive(Clone)]
    struct TrayReaddState {
        hwnd: usize,
        icon: usize,
        tip: [u16; 128],
        registered_size: Option<u32>,
    }

    static TRAY_READD: Mutex<Option<TrayReaddState>> = Mutex::new(None);

    struct TrayMenuGuard;
    impl Drop for TrayMenuGuard {
        fn drop(&mut self) {
            TRAY_MENU_OPEN.store(false, Ordering::Release);
        }
    }

    pub fn set_tray_dark_theme(dark: bool) {
        TRAY_DARK_THEME.store(dark, Ordering::Release);
    }

    pub const WM_APP_TRAY_ICON: u32 = 0x8003;
    const WM_LBUTTONUP: u32 = 0x0202;
    const WM_LBUTTONDBLCLK: u32 = 0x0203;
    const WM_RBUTTONUP: u32 = 0x0205;
    const WM_CONTEXTMENU: u32 = 0x007B;
    const WM_COMMAND: u32 = 0x0111;
    const WM_TIMER: u32 = 0x0113;
    const WM_NULL: u32 = 0x0000;
    const NIN_SELECT: u32 = 0x0400;

    const NIM_ADD: u32 = 0x0000_0000;
    const NIM_MODIFY: u32 = 0x0000_0001;
    const NIM_DELETE: u32 = 0x0000_0002;
    const NIF_MESSAGE: u32 = 0x0000_0001;
    const NIF_ICON: u32 = 0x0000_0002;
    const NIF_TIP: u32 = 0x0000_0004;
    const IMAGE_ICON: u32 = 1;
    const LR_DEFAULTCOLOR: u32 = 0x0000;
    const LR_DEFAULTSIZE: u32 = 0x0040;
    const LR_SHARED: u32 = 0x8000;
    const IDI_APPLICATION: usize = 32512;
    const MF_STRING: u32 = 0x0000;
    const MF_SEPARATOR: u32 = 0x0800;
    const TPM_RIGHTBUTTON: u32 = 0x0002;
    const TPM_RETURNCMD: u32 = 0x0100;
    const TPM_NONOTIFY: u32 = 0x0080;
    const IDM_TRAY_SHOW: usize = 1001;
    const IDM_TRAY_QUIT: usize = 1002;
    const TRAY_ICON_UID: u32 = 1;

    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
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

    #[repr(C)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    #[repr(C)]
    struct NotifyIconDataW {
        cb_size: u32,
        hwnd: *mut c_void,
        uid: u32,
        u_flags: u32,
        u_callback_message: u32,
        h_icon: *mut c_void,
        sz_tip: [u16; 128],
        dw_state: u32,
        dw_state_mask: u32,
        sz_info: [u16; 256],
        u_timeout_or_version: u32,
        sz_info_title: [u16; 64],
        dw_info_flags: u32,
        guid_item: Guid,
        h_balloon_icon: *mut c_void,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> *mut c_void;
        fn GetLastError() -> u32;
        fn SetLastError(code: u32);
    }

    #[link(name = "user32")]
    unsafe extern "system" {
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
        fn DestroyWindow(hwnd: *mut c_void) -> i32;
        fn DefWindowProcW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize;
        fn LoadImageW(inst: *mut c_void, name: *const u16, kind: u32, x: i32, y: i32, flags: u32) -> *mut c_void;
        fn LoadIconW(inst: *mut c_void, name: *const u16) -> *mut c_void;
        fn DestroyIcon(icon: *mut c_void) -> i32;
        fn CreatePopupMenu() -> *mut c_void;
        fn AppendMenuW(menu: *mut c_void, flags: u32, id: usize, text: *const u16) -> i32;
        fn TrackPopupMenuEx(menu: *mut c_void, flags: u32, x: i32, y: i32, hwnd: *mut c_void, params: *const c_void) -> i32;
        fn DestroyMenu(menu: *mut c_void) -> i32;
        fn GetCursorPos(pt: *mut Point) -> i32;
        fn SetForegroundWindow(hwnd: *mut c_void) -> i32;
        fn PostMessageW(hwnd: *mut c_void, msg: u32, wp: usize, lp: isize) -> i32;
        fn RegisterWindowMessageW(string: *const u16) -> u32;
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn Shell_NotifyIconW(message: u32, data: *const NotifyIconDataW) -> i32;
    }

    fn wide_nul(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain([0]).collect()
    }

    unsafe fn show_tray_context_menu(hwnd: *mut c_void) {
        if TRAY_MENU_OPEN.swap(true, Ordering::AcqRel) {
            return;
        }
        let _menu_guard = TrayMenuGuard;
        crate::win32_dialogs::menu::apply_theme(
            hwnd as usize,
            TRAY_DARK_THEME.load(Ordering::Acquire),
        );
        // SAFETY: called on the STA owning `hwnd`; all Win32 menu handles are destroyed before return.
        unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return;
            }
            let show_label = wide_nul("Show Co-op Code");
            let quit_label = wide_nul("Quit Co-op Code");
            let _ = AppendMenuW(menu, MF_STRING, IDM_TRAY_SHOW, show_label.as_ptr());
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
            let _ = AppendMenuW(menu, MF_STRING, IDM_TRAY_QUIT, quit_label.as_ptr());
            let mut pt = Point { x: 0, y: 0 };
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenuEx(
                menu,
                TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
                pt.x,
                pt.y,
                hwnd,
                std::ptr::null(),
            );
            let _ = PostMessageW(hwnd, WM_NULL, 0, 0);
            let _ = DestroyMenu(menu);
            match cmd as usize {
                IDM_TRAY_SHOW => request_tray_restore(),
                IDM_TRAY_QUIT => request_host_quit(),
                _ => {}
            }
        }
    }

    unsafe extern "system" fn tray_wnd_proc(
        hwnd: *mut c_void,
        msg: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        if hwnd.is_null() { return 0; }
        std::panic::catch_unwind(|| match msg {
            super::startup::WM_ACTIVATION => {
                super::startup::show(hwnd);
                0
            }
            WM_TIMER if wparam == super::startup::DELAY_TIMER => {
                super::startup::show(hwnd);
                0
            }
            WM_APP_TRAY_ICON => {
                let ev = (lparam as u32) & 0xFFFF;
                match ev {
                    WM_LBUTTONUP | WM_LBUTTONDBLCLK | NIN_SELECT => request_tray_restore(),
                    WM_RBUTTONUP | WM_CONTEXTMENU => {
                        // SAFETY: runs on STA thread owning `hwnd`.
                        unsafe { show_tray_context_menu(hwnd) };
                    }
                    _ => {}
                }
                0
            }
            WM_COMMAND => {
                match wparam & 0xFFFF {
                    IDM_TRAY_SHOW => request_tray_restore(),
                    IDM_TRAY_QUIT => request_host_quit(),
                    _ => {}
                }
                0
            }
            other if other != 0 && other == TASKBAR_CREATED_MSG.load(Ordering::Acquire) => {
                let snapshot = TRAY_READD.lock().clone();
                if let Some(state) = snapshot
                    && state.hwnd == hwnd as usize
                {
                    let mut flags = NIF_MESSAGE | NIF_TIP;
                    if state.icon != 0 {
                        flags |= NIF_ICON;
                    }
                    let mut nid = NotifyIconDataW {
                        cb_size: std::mem::size_of::<NotifyIconDataW>() as u32,
                        hwnd,
                        uid: TRAY_ICON_UID,
                        u_flags: flags,
                        u_callback_message: WM_APP_TRAY_ICON,
                        h_icon: state.icon as *mut c_void,
                        sz_tip: state.tip,
                        dw_state: 0,
                        dw_state_mask: 0,
                        sz_info: [0; 256],
                        u_timeout_or_version: 0,
                        sz_info_title: [0; 64],
                        dw_info_flags: 0,
                        guid_item: Guid { data1: 0, data2: 0, data3: 0, data4: [0; 8] },
                        h_balloon_icon: std::ptr::null_mut(),
                    };
                    // SAFETY: runs on STA owning tray HWND after explorer taskbar recreation.
                    let (readded, size) = unsafe { try_add_notify_icon(&mut nid) };
                    if let Some(current) = TRAY_READD.lock().as_mut()
                        && current.hwnd == hwnd as usize
                    {
                        current.registered_size = readded.then_some(size);
                    }
                    tracing::info!(readded, "handled TaskbarCreated tray re-registration");
                }
                0
            }
            // SAFETY: delegates all other messages to Win32 default window proc.
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }).unwrap_or_else(|_| unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) })
    }

    fn ensure_tray_class() {
        static INIT: Once = Once::new();
        INIT.call_once(|| {
            let class_name = wide_nul("CoopCodeTrayHostWindow");
            let taskbar_name = wide_nul("TaskbarCreated");
            // SAFETY: registers static tray window class and TaskbarCreated message once.
            unsafe {
                let msg = RegisterWindowMessageW(taskbar_name.as_ptr());
                TASKBAR_CREATED_MSG.store(msg, Ordering::Release);
                let h_instance = GetModuleHandleW(std::ptr::null());
                let wc = WndClassExW {
                    cb_size: std::mem::size_of::<WndClassExW>() as u32,
                    style: 0,
                    lpfn_wnd_proc: tray_wnd_proc,
                    cb_cls_extra: 0,
                    cb_wnd_extra: 0,
                    h_instance,
                    h_icon: std::ptr::null_mut(),
                    h_cursor: std::ptr::null_mut(),
                    hbr_background: std::ptr::null_mut(),
                    lpsz_menu_name: std::ptr::null(),
                    lpsz_class_name: class_name.as_ptr(),
                    h_icon_sm: std::ptr::null_mut(),
                };
                let _ = RegisterClassExW(&wc);
            }
        });
    }

    pub struct TrayIconHandle {
        hwnd: *mut c_void,
        icon: *mut c_void,
        owns_icon: bool,
        added: bool,
        cb_size: u32,
    }

    const NOTIFYICONDATAW_V3_SIZE: u32 = std::mem::offset_of!(NotifyIconDataW, h_balloon_icon) as u32;
    const NOTIFYICONDATAW_V2_SIZE: u32 = std::mem::offset_of!(NotifyIconDataW, guid_item) as u32;

    unsafe fn load_tray_icon(h_instance: *mut c_void) -> (*mut c_void, bool) {
        // SAFETY: loads embedded icon resource 101 if present, else falls back to system default icon.
        unsafe {
            let loaded = LoadImageW(
                h_instance,
                101usize as *const u16,
                IMAGE_ICON,
                16,
                16,
                LR_DEFAULTCOLOR,
            );
            if !loaded.is_null() {
                return (loaded, true);
            }
            let shared_app = LoadImageW(
                std::ptr::null_mut(),
                IDI_APPLICATION as *const u16,
                IMAGE_ICON,
                16,
                16,
                LR_SHARED | LR_DEFAULTSIZE,
            );
            if !shared_app.is_null() {
                return (shared_app, false);
            }
            (LoadIconW(std::ptr::null_mut(), IDI_APPLICATION as *const u16), false)
        }
    }

    unsafe fn try_add_notify_icon(nid: &mut NotifyIconDataW) -> (bool, u32) {
        let full_size = std::mem::size_of::<NotifyIconDataW>() as u32;
        let sizes = [full_size, NOTIFYICONDATAW_V3_SIZE, NOTIFYICONDATAW_V2_SIZE];
        let mut last_err = 0u32;
        // SAFETY: `nid` is a valid initialized `NotifyIconDataW` owned by this call.
        unsafe {
            for &sz in &sizes {
                nid.cb_size = sz;
                SetLastError(0);
                if Shell_NotifyIconW(NIM_ADD, nid) != 0 {
                    return (true, sz);
                }
                last_err = GetLastError();
                if Shell_NotifyIconW(NIM_MODIFY, nid) != 0 {
                    return (true, sz);
                }
            }
            tracing::warn!(last_error = last_err, "Shell_NotifyIconW registration failed");
        }
        (false, full_size)
    }

    impl TrayIconHandle {
        pub(crate) fn hwnd(&self) -> *mut c_void {
            self.hwnd
        }

        pub fn is_active(&self) -> bool {
            self.is_added()
        }

        pub fn is_added(&self) -> bool {
            TRAY_READD.lock().as_ref().filter(|s| s.hwnd == self.hwnd as usize)
                .map_or(self.added, |s| s.registered_size.is_some())
        }

        pub(crate) fn set_tooltip(&self, tooltip: &str) {
            let mut tip = [0u16; 128];
            for (dst, unit) in tip[..127].iter_mut().zip(tooltip.encode_utf16()) {
                *dst = unit;
            }
            let size = {
                let mut guard = TRAY_READD.lock();
                let Some(state) = guard.as_mut().filter(|s| s.hwnd == self.hwnd as usize) else {
                    return;
                };
                state.tip = tip;
                state.registered_size
            };
            if let Some(cb_size) = size {
                // SAFETY: the shell reads only the initialized fields selected by NIF_TIP.
                let mut nid: NotifyIconDataW = unsafe { std::mem::zeroed() };
                nid.cb_size = cb_size;
                nid.hwnd = self.hwnd;
                nid.uid = TRAY_ICON_UID;
                nid.u_flags = NIF_TIP;
                nid.sz_tip = tip;
                // SAFETY: owned HWND, no locks held across shell re-entry.
                if unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) } == 0 {
                    tracing::debug!("tray tooltip update failed");
                }
            }
        }

        pub fn create(tooltip: &str) -> Result<Self, String> {
            ensure_tray_class();
            let class_name = wide_nul("CoopCodeTrayHostWindow");
            let title = wide_nul("Co-op Code Tray");
            // SAFETY: creates a hidden persistent window and installs a Shell_NotifyIconW entry.
            unsafe {
                let h_instance = GetModuleHandleW(std::ptr::null());
                let hwnd = CreateWindowExW(
                    0,
                    class_name.as_ptr(),
                    title.as_ptr(),
                    0,
                    0,
                    0,
                    0,
                    0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    h_instance,
                    std::ptr::null_mut(),
                );
                if hwnd.is_null() {
                    let err = GetLastError();
                    return Err(format!("CreateWindowExW failed for tray window (err={err})"));
                }
                let (icon, owns_icon) = load_tray_icon(h_instance);
                let mut flags = NIF_MESSAGE | NIF_TIP;
                if !icon.is_null() {
                    flags |= NIF_ICON;
                }
                let mut nid = NotifyIconDataW {
                    cb_size: std::mem::size_of::<NotifyIconDataW>() as u32,
                    hwnd,
                    uid: TRAY_ICON_UID,
                    u_flags: flags,
                    u_callback_message: WM_APP_TRAY_ICON,
                    h_icon: icon,
                    sz_tip: [0; 128],
                    dw_state: 0,
                    dw_state_mask: 0,
                    sz_info: [0; 256],
                    u_timeout_or_version: 0,
                    sz_info_title: [0; 64],
                    dw_info_flags: 0,
                    guid_item: Guid { data1: 0, data2: 0, data3: 0, data4: [0; 8] },
                    h_balloon_icon: std::ptr::null_mut(),
                };
                for (dst, unit) in nid.sz_tip[..127].iter_mut().zip(OsStr::new(tooltip).encode_wide()) {
                    *dst = unit;
                }
                let (added, cb_size) = try_add_notify_icon(&mut nid);
                *TRAY_READD.lock() = Some(TrayReaddState {
                    hwnd: hwnd as usize,
                    icon: icon as usize,
                    tip: nid.sz_tip,
                    registered_size: added.then_some(cb_size),
                });
                Ok(Self { hwnd, icon, owns_icon, added, cb_size })
            }
        }
    }

    impl Drop for TrayIconHandle {
        fn drop(&mut self) {
            {
                let mut guard = TRAY_READD.lock();
                if guard.as_ref().is_some_and(|s| s.hwnd == self.hwnd as usize)
                    && let Some(state) = guard.take()
                {
                    self.added = state.registered_size.is_some();
                    if let Some(size) = state.registered_size {
                        self.cb_size = size;
                    }
                }
            }
            // SAFETY: removes tray icon and destroys persistent hidden window on STA teardown.
            unsafe {
                if self.added {
                    let nid = NotifyIconDataW {
                        cb_size: self.cb_size,
                        hwnd: self.hwnd,
                        uid: TRAY_ICON_UID,
                        u_flags: 0,
                        u_callback_message: 0,
                        h_icon: std::ptr::null_mut(),
                        sz_tip: [0; 128],
                        dw_state: 0,
                        dw_state_mask: 0,
                        sz_info: [0; 256],
                        u_timeout_or_version: 0,
                        sz_info_title: [0; 64],
                        dw_info_flags: 0,
                        guid_item: Guid { data1: 0, data2: 0, data3: 0, data4: [0; 8] },
                        h_balloon_icon: std::ptr::null_mut(),
                    };
                    let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
                }
                if !self.hwnd.is_null() {
                    let _ = DestroyWindow(self.hwnd);
                }
                if self.owns_icon && !self.icon.is_null() {
                    let _ = DestroyIcon(self.icon);
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::{NOTIFYICONDATAW_V2_SIZE, NOTIFYICONDATAW_V3_SIZE, NotifyIconDataW, TrayIconHandle};

        #[test]
        fn notify_icon_data_layout_and_handle_lifecycle() {
            const {
                assert!(std::mem::size_of::<NotifyIconDataW>() as u32 > NOTIFYICONDATAW_V3_SIZE);
                assert!(NOTIFYICONDATAW_V3_SIZE > NOTIFYICONDATAW_V2_SIZE);
            }
            let full = std::mem::size_of::<NotifyIconDataW>() as u32;
            #[cfg(target_pointer_width = "64")]
            {
                assert_eq!(full, 976);
                assert_eq!(NOTIFYICONDATAW_V3_SIZE, 968);
                assert_eq!(NOTIFYICONDATAW_V2_SIZE, 952);
            }
            let handle = TrayIconHandle::create("Co-op Code Test");
            assert!(handle.is_ok(), "tray icon creation failed: {:?}", handle.err());
        }
    }
}

#[cfg(windows)]
pub use win32::{TrayIconHandle, WM_APP_TRAY_ICON, set_tray_dark_theme};

#[cfg(not(windows))]
pub const WM_APP_TRAY_ICON: u32 = 0x8003;

#[cfg(not(windows))]
pub fn set_tray_dark_theme(_dark: bool) {}

#[cfg(not(windows))]
pub struct TrayIconHandle;

#[cfg(not(windows))]
impl TrayIconHandle {
    pub fn is_active(&self) -> bool {
        false
    }

    pub fn create(_tooltip: &str) -> Result<Self, String> {
        Ok(Self)
    }
}
