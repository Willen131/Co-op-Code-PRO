//! Native Win32 dialogs (IFileOpenDialog/GetOpenFileNameW), ShellExecuteW, clipboard, window controls & locale
//! Validates URL schemes before ShellExecuteW; never panics; clean non-Windows fallbacks

#[cfg(not(windows))]
use std::path::Path;

pub fn is_allowed_external_url(url: &str) -> bool {
    if url.contains(char::is_control) { return false; }
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
        || lower.starts_with("ms-settings:")
        || remote_editor_url(trimmed)
}

fn remote_editor_url(raw: &str) -> bool {
    if raw.contains(['"', '\\', ' ', '#']) { return false; }
    let Ok(url) = reqwest::Url::parse(raw) else { return false; };
    if !url.username().is_empty() || url.password().is_some() || url.port().is_some() { return false; }
    let destination = |prefix: &str| url.query().is_none() && url.path().strip_prefix(prefix)
        .and_then(|s| s.split_once('/')).is_some_and(|(host, _)| !host.is_empty());
    match (url.scheme(), url.host_str()) {
        ("cursor" | "vscode" | "vscode-insiders" | "vscodium", Some("vscode-remote")) => destination("/ssh-remote+"),
        ("zed", Some("ssh")) => destination("/"),
        ("jetbrains", Some("gateway")) if url.path() == "/ssh/environment" => {
            let mut seen = std::collections::HashSet::new();
            url.query_pairs().all(|(key, value)| {
                !value.is_empty() && !value.contains(char::is_control)
                    && matches!(key.as_ref(), "h" | "launchIde" | "ideHint" | "projectHint" | "u")
                    && (key != "launchIde" || value == "true") && seen.insert(key)
            }) && ["h", "launchIde", "ideHint", "projectHint"].iter().all(|k| seen.contains(*k))
        }
        _ => false,
    }
}

#[cfg(windows)]
mod win32 {
    use std::ffi::{OsStr, OsString, c_void};
    use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
    use std::path::Path;

    use super::guards::{
        ClipboardGuard, CoTaskMemGuard, ComInitGuard, ComPtrGuard, GlobalLockGuard, GlobalMemGuard,
        decode_utf16_bounded,
    };

    const CLSCTX_INPROC_SERVER: u32 = 0x1;
    const FOS_PICKFOLDERS: u32 = 0x0000_0020;
    const FOS_FORCEFILESYSTEM: u32 = 0x0000_0040;
    const SIGDN_FILESYSPATH: u32 = 0x8005_8000;
    const SW_SHOWNORMAL: i32 = 1;
    const SW_MAXIMIZE: i32 = 3;
    const SW_MINIMIZE: i32 = 6;
    const SW_RESTORE: i32 = 9;
    const WM_NCLBUTTONDOWN: u32 = 0x00A1;
    const HTCAPTION: usize = 2;
    const CF_UNICODETEXT: u32 = 13;
    const GMEM_MOVEABLE: u32 = 0x0002;
    const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
    const GWL_STYLE: i32 = -16;
    const WS_OVERLAPPEDWINDOW: isize = 0x00CF_0000;
    const WS_MAXIMIZE: isize = 0x0100_0000;
    const WS_POPUP: isize = 0x8000_0000u32 as isize;
    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOMOVE: u32 = 0x0002;
    const SWP_FRAMECHANGED: u32 = 0x0020;
    const SWP_NOOWNERZORDER: u32 = 0x0200;
    const MONITOR_DEFAULTTONEAREST: u32 = 2;
    const OFN_FILEMUSTEXIST: u32 = 0x0000_1000;
    const OFN_PATHMUSTEXIST: u32 = 0x0000_0800;
    const OFN_NOCHANGEDIR: u32 = 0x0000_0008;
    const OFN_ALLOWMULTISELECT: u32 = 0x0000_0200;
    const OFN_EXPLORER: u32 = 0x0008_0000;

    #[repr(C)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    const CLSID_FILE_OPEN_DIALOG: Guid = Guid {
        data1: 0xDC1C_5A9C,
        data2: 0xE88A,
        data3: 0x4DDE,
        data4: [0xA5, 0xA1, 0x60, 0xF8, 0x2A, 0x20, 0xAE, 0xF7],
    };
    const IID_IFILE_OPEN_DIALOG: Guid = Guid {
        data1: 0xD57C_7288,
        data2: 0xD4AD,
        data3: 0x4768,
        data4: [0xBE, 0x02, 0x9D, 0x96, 0x95, 0x32, 0xD9, 0x60],
    };

    #[repr(C)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    struct MonitorInfo {
        cb_size: u32,
        rc_monitor: Rect,
        rc_work: Rect,
        dw_flags: u32,
    }

    #[repr(C)]
    struct OpenFileNameW {
        l_struct_size: u32,
        hwnd_owner: *mut c_void,
        h_instance: *mut c_void,
        lpstr_filter: *const u16,
        lpstr_custom_filter: *mut u16,
        n_max_cust_filter: u32,
        n_filter_index: u32,
        lpstr_file: *mut u16,
        n_max_file: u32,
        lpstr_file_title: *mut u16,
        n_max_file_title: u32,
        lpstr_initial_dir: *const u16,
        lpstr_title: *const u16,
        flags: u32,
        n_file_offset: u16,
        n_file_extension: u16,
        lpstr_def_ext: *const u16,
        l_cust_data: isize,
        lpfn_hook: *const c_void,
        lp_template_name: *const u16,
        pv_reserved: *mut c_void,
        dw_reserved: u32,
        flags_ex: u32,
    }

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoCreateInstance(
            clsid: *const Guid,
            outer: *mut c_void,
            clsctx: u32,
            iid: *const Guid,
            out: *mut *mut c_void,
        ) -> i32;
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteW(
            hwnd: *mut c_void,
            op: *const u16,
            file: *const u16,
            params: *const u16,
            dir: *const u16,
            show: i32,
        ) -> isize;
    }

    #[link(name = "comdlg32")]
    unsafe extern "system" {
        fn GetOpenFileNameW(ofn: *mut OpenFileNameW) -> i32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn ShowWindow(hwnd: *mut c_void, cmd: i32) -> i32;
        fn IsZoomed(hwnd: *mut c_void) -> i32;
        fn ReleaseCapture() -> i32;
        fn SendMessageW(hwnd: *mut c_void, msg: u32, wp: usize, lp: isize) -> isize;
        fn EmptyClipboard() -> i32;
        fn GetClipboardData(format: u32) -> *mut c_void;
        fn SetClipboardData(format: u32, mem: *mut c_void) -> *mut c_void;
        fn GetWindowLongPtrW(hwnd: *mut c_void, index: i32) -> isize;
        fn SetWindowLongPtrW(hwnd: *mut c_void, index: i32, new_long: isize) -> isize;
        fn SetWindowPos(hwnd: *mut c_void, after: *mut c_void, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> i32;
        fn GetWindowRect(hwnd: *mut c_void, rect: *mut Rect) -> i32;
        fn MonitorFromWindow(hwnd: *mut c_void, flags: u32) -> *mut c_void;
        fn GetMonitorInfoW(monitor: *mut c_void, info: *mut MonitorInfo) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
        fn GlobalSize(mem: *mut c_void) -> usize;
        fn lstrlenW(s: *const u16) -> i32;
        fn GetUserDefaultLocaleName(buf: *mut u16, len: i32) -> i32;
    }

    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmSetWindowAttribute(hwnd: *mut c_void, attr: u32, value: *const c_void, size: u32) -> i32;
    }

    fn wide_nul(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain([0]).collect()
    }

    /// Calls COM `IFileOpenDialog` (`FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM`) to pick a directory.
    pub fn pick_folder(owner_hwnd: usize, title: Option<&str>) -> Option<String> {
        type ShowFn = unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32;
        type SetOptionsFn = unsafe extern "system" fn(*mut c_void, u32) -> i32;
        type GetOptionsFn = unsafe extern "system" fn(*mut c_void, *mut u32) -> i32;
        type SetTitleFn = unsafe extern "system" fn(*mut c_void, *const u16) -> i32;
        type GetResultFn = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32;
        type GetDisplayNameFn = unsafe extern "system" fn(*mut c_void, u32, *mut *mut u16) -> i32;

        let _com = ComInitGuard::init_sta()?;
        // SAFETY: STA is initialized and every COM pointer/task memory uses RAII guards.
        unsafe {
            let mut raw_dlg = std::ptr::null_mut();
            let hr = CoCreateInstance(
                &CLSID_FILE_OPEN_DIALOG,
                std::ptr::null_mut(),
                CLSCTX_INPROC_SERVER,
                &IID_IFILE_OPEN_DIALOG,
                &mut raw_dlg,
            );
            if hr < 0 {
                return None;
            }
            let dlg = ComPtrGuard::from_raw(raw_dlg)?;
            let vtbl = *(dlg.as_ptr() as *const *const *const c_void);
            if vtbl.is_null() {
                return None;
            }
            let get_opts: GetOptionsFn = std::mem::transmute(*vtbl.add(10));
            let set_opts: SetOptionsFn = std::mem::transmute(*vtbl.add(9));
            let set_title: SetTitleFn = std::mem::transmute(*vtbl.add(17));
            let show: ShowFn = std::mem::transmute(*vtbl.add(3));
            let get_result: GetResultFn = std::mem::transmute(*vtbl.add(20));

            let mut opts: u32 = 0;
            if get_opts(dlg.as_ptr(), &mut opts) >= 0 {
                let _ = set_opts(dlg.as_ptr(), opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM);
            }
            if let Some(t) = title {
                let wt = wide_nul(t);
                let _ = set_title(dlg.as_ptr(), wt.as_ptr());
            }
            if show(dlg.as_ptr(), owner_hwnd as *mut c_void) < 0 {
                return None;
            }
            let mut raw_item = std::ptr::null_mut();
            if get_result(dlg.as_ptr(), &mut raw_item) < 0 {
                return None;
            }
            let item = ComPtrGuard::from_raw(raw_item)?;
            let item_vtbl = *(item.as_ptr() as *const *const *const c_void);
            if item_vtbl.is_null() {
                return None;
            }
            let get_name: GetDisplayNameFn = std::mem::transmute(*item_vtbl.add(5));
            let mut raw_psz = std::ptr::null_mut();
            if get_name(item.as_ptr(), SIGDN_FILESYSPATH, &mut raw_psz) < 0 {
                return None;
            }
            let psz = CoTaskMemGuard::from_raw(raw_psz)?;
            let len = usize::try_from(lstrlenW(psz.as_ptr())).ok()?;
            let slice = std::slice::from_raw_parts(psz.as_ptr(), len);
            Some(OsString::from_wide(slice).to_string_lossy().into_owned())
        }
    }

    pub fn pick_files(
        owner_hwnd: usize,
        title: Option<&str>,
        filters: &[(&str, &str)],
        multi: bool,
    ) -> Vec<String> {
        let mut filter_w: Vec<u16> = Vec::new();
        for (label, pattern) in filters {
            filter_w.extend(OsStr::new(label).encode_wide());
            filter_w.push(0);
            filter_w.extend(OsStr::new(pattern).encode_wide());
            filter_w.push(0);
        }
        filter_w.push(0);
        let title_w = title.map(wide_nul);
        let mut file_buf = vec![0u16; 32_768];
        let mut flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_EXPLORER;
        if multi {
            flags |= OFN_ALLOWMULTISELECT;
        }
        let mut ofn = OpenFileNameW {
            l_struct_size: std::mem::size_of::<OpenFileNameW>() as u32,
            hwnd_owner: owner_hwnd as *mut c_void,
            h_instance: std::ptr::null_mut(),
            lpstr_filter: if filters.is_empty() { std::ptr::null() } else { filter_w.as_ptr() },
            lpstr_custom_filter: std::ptr::null_mut(),
            n_max_cust_filter: 0,
            n_filter_index: 1,
            lpstr_file: file_buf.as_mut_ptr(),
            n_max_file: file_buf.len() as u32,
            lpstr_file_title: std::ptr::null_mut(),
            n_max_file_title: 0,
            lpstr_initial_dir: std::ptr::null(),
            lpstr_title: title_w.as_ref().map_or(std::ptr::null(), Vec::as_ptr),
            flags,
            n_file_offset: 0,
            n_file_extension: 0,
            lpstr_def_ext: std::ptr::null(),
            l_cust_data: 0,
            lpfn_hook: std::ptr::null(),
            lp_template_name: std::ptr::null(),
            pv_reserved: std::ptr::null_mut(),
            dw_reserved: 0,
            flags_ex: 0,
        };
        // SAFETY: `ofn` fields point to live stack/Vec buffers for the duration of GetOpenFileNameW.
        let ok = unsafe { GetOpenFileNameW(&mut ofn) != 0 };
        if !ok {
            return Vec::new();
        }
        let parts: Vec<String> = file_buf
            .split(|&u| u == 0)
            .take_while(|s| !s.is_empty())
            .map(|s| OsString::from_wide(s).to_string_lossy().into_owned())
            .collect();
        match parts.as_slice() {
            [] => Vec::new(),
            [single] => vec![single.clone()],
            [dir, rest @ ..] => rest
                .iter()
                .map(|name| Path::new(dir).join(name).to_string_lossy().into_owned())
                .collect(),
        }
    }

    pub fn open_external(url: &str) -> bool {
        if !super::is_allowed_external_url(url) {
            return false;
        }
        let op = wide_nul("open");
        let target = wide_nul(url.trim());
        // SAFETY: both pointers are NUL-terminated UTF-16 slices.
        unsafe { ShellExecuteW(std::ptr::null_mut(), op.as_ptr(), target.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL) > 32 }
    }

    pub fn show_in_folder(path: &str) -> bool {
        let trimmed = path.trim();
        let Some(selection) = coop_primitives::paths::explorer_path_argument(trimmed, true) else {
            return false;
        };
        if !Path::new(trimmed).exists() {
            return false;
        }
        let op = wide_nul("open");
        let exe = wide_nul("explorer.exe");
        let params = wide_nul(&selection);
        // SAFETY: all pointers are NUL-terminated UTF-16 slices.
        unsafe { ShellExecuteW(std::ptr::null_mut(), op.as_ptr(), exe.as_ptr(), params.as_ptr(), std::ptr::null(), SW_SHOWNORMAL) > 32 }
    }

    pub fn read_clipboard_text() -> Option<String> {
        let _clip = ClipboardGuard::open()?;
        // SAFETY: clipboard is open via RAII; GlobalSize/2 bounds the UTF-16 slice against missing NUL.
        unsafe {
            let handle = GetClipboardData(CF_UNICODETEXT);
            if handle.is_null() {
                return None;
            }
            let max_units = GlobalSize(handle) / std::mem::size_of::<u16>();
            if max_units == 0 {
                return None;
            }
            let lock = GlobalLockGuard::lock(handle)?;
            let units = std::slice::from_raw_parts(lock.ptr().cast::<u16>(), max_units);
            Some(decode_utf16_bounded(units))
        }
    }

    pub fn write_clipboard_text(text: &str) -> bool {
        let wide = wide_nul(text);
        let bytes = wide.len().saturating_mul(std::mem::size_of::<u16>());
        let Some(_clip) = ClipboardGuard::open() else {
            return false;
        };
        // SAFETY: allocates GMEM_MOVEABLE buffer, copies UTF-16 text, transfers ownership only on success.
        unsafe {
            let _ = EmptyClipboard();
            let Some(mem) = GlobalMemGuard::from_raw(GlobalAlloc(GMEM_MOVEABLE, bytes)) else {
                return false;
            };
            {
                let Some(lock) = GlobalLockGuard::lock(mem.as_ptr()) else {
                    return false;
                };
                std::ptr::copy_nonoverlapping(wide.as_ptr(), lock.ptr().cast::<u16>(), wide.len());
            }
            if !SetClipboardData(CF_UNICODETEXT, mem.as_ptr()).is_null() {
                mem.disarm();
                true
            } else {
                false
            }
        }
    }

    pub fn window_minimize(hwnd: usize) {
        if hwnd == 0 { return; }
        // SAFETY: minimizes live window handle on UI thread.
        unsafe { let _ = ShowWindow(hwnd as *mut c_void, SW_MINIMIZE); }
    }

    pub fn window_toggle_maximize(hwnd: usize) -> bool {
        if hwnd == 0 { return false; }
        // SAFETY: toggles maximized/restored state on live window handle.
        unsafe {
            let h = hwnd as *mut c_void;
            let zoomed = IsZoomed(h) != 0;
            let _ = ShowWindow(h, if zoomed { SW_RESTORE } else { SW_MAXIMIZE });
            !zoomed
        }
    }

    pub fn window_start_drag(hwnd: usize) {
        if hwnd == 0 { return; }
        // SAFETY: releases mouse capture and initiates standard Win32 titlebar drag.
        unsafe {
            let _ = ReleaseCapture();
            let _ = SendMessageW(hwnd as *mut c_void, WM_NCLBUTTONDOWN, HTCAPTION, 0);
        }
    }

    pub fn window_is_maximized(hwnd: usize) -> bool {
        if hwnd == 0 { return false; }
        // SAFETY: reads zoom state of live top-level HWND.
        unsafe { IsZoomed(hwnd as *mut c_void) != 0 }
    }

    pub fn window_is_fullscreen(hwnd: usize) -> bool {
        if hwnd == 0 { return false; }
        // SAFETY: reads window style flags of live top-level HWND.
        unsafe { (GetWindowLongPtrW(hwnd as *mut c_void, GWL_STYLE) & WS_POPUP) != 0 }
    }

    struct SavedFullscreen {
        rect: Option<Rect>,
        was_maximized: bool,
    }

    pub fn window_set_fullscreen(hwnd: usize, fullscreen: bool) {
        if hwnd == 0 { return; }
        static SAVED_STATE: std::sync::Mutex<Option<SavedFullscreen>> = std::sync::Mutex::new(None);
        // SAFETY: toggles borderless fullscreen on the monitor containing `hwnd`.
        unsafe {
            let h = hwnd as *mut c_void;
            let style = GetWindowLongPtrW(h, GWL_STYLE);
            let is_fs = (style & WS_POPUP) != 0;
            if fullscreen {
                if !is_fs {
                    let was_maximized = IsZoomed(h) != 0;
                    let mut cur = Rect { left: 0, top: 0, right: 0, bottom: 0 };
                    let rect = (GetWindowRect(h, &mut cur) != 0).then_some(cur);
                    if let Ok(mut guard) = SAVED_STATE.lock() {
                        *guard = Some(SavedFullscreen { rect, was_maximized });
                    }
                }
                let _ = SetWindowLongPtrW(h, GWL_STYLE, (style & !(WS_OVERLAPPEDWINDOW | WS_MAXIMIZE)) | WS_POPUP);
                let mon = MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST);
                let mut info = MonitorInfo {
                    cb_size: std::mem::size_of::<MonitorInfo>() as u32,
                    rc_monitor: Rect { left: 0, top: 0, right: 0, bottom: 0 },
                    rc_work: Rect { left: 0, top: 0, right: 0, bottom: 0 },
                    dw_flags: 0,
                };
                if GetMonitorInfoW(mon, &mut info) != 0 {
                    let r = info.rc_monitor;
                    let _ = SetWindowPos(h, std::ptr::null_mut(), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOOWNERZORDER | SWP_FRAMECHANGED);
                }
            } else if is_fs {
                let _ = SetWindowLongPtrW(h, GWL_STYLE, (style & !WS_POPUP) | WS_OVERLAPPEDWINDOW);
                let restored = SAVED_STATE.lock().ok().and_then(|mut g| g.take());
                if let Some(saved) = restored {
                    if saved.was_maximized {
                        let _ = ShowWindow(h, SW_MAXIMIZE);
                        let _ = SetWindowPos(h, std::ptr::null_mut(), 0, 0, 0, 0, SWP_NOSIZE | SWP_NOMOVE | SWP_NOOWNERZORDER | SWP_FRAMECHANGED);
                    } else if let Some(r) = saved.rect {
                        let _ = SetWindowPos(h, std::ptr::null_mut(), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOOWNERZORDER | SWP_FRAMECHANGED);
                    } else {
                        let _ = SetWindowPos(h, std::ptr::null_mut(), 0, 0, 0, 0, SWP_NOSIZE | SWP_NOMOVE | SWP_NOOWNERZORDER | SWP_FRAMECHANGED);
                    }
                } else {
                    let _ = SetWindowPos(h, std::ptr::null_mut(), 0, 0, 0, 0, SWP_NOSIZE | SWP_NOMOVE | SWP_NOOWNERZORDER | SWP_FRAMECHANGED);
                }
            }
        }
    }

    pub fn set_immersive_dark_mode(hwnd: usize, dark: bool) {
        if hwnd == 0 { return; }
        let val: i32 = if dark { 1 } else { 0 };
        // SAFETY: sets DWMWA_USE_IMMERSIVE_DARK_MODE on owned window handle.
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd as *mut c_void,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                std::ptr::from_ref(&val).cast(),
                std::mem::size_of::<i32>() as u32,
            );
        }
    }

    pub fn detect_system_locale() -> Option<String> {
        let mut buf = [0u16; 85];
        // SAFETY: stack buffer of LOCALE_NAME_MAX_LENGTH (85) UTF-16 code units.
        let len = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
        if len <= 1 {
            return None;
        }
        Some(OsString::from_wide(&buf[..(len as usize - 1)]).to_string_lossy().into_owned())
    }
}

#[cfg(windows)]
pub use win32::*;

#[cfg(not(windows))]
pub fn pick_folder(_owner_hwnd: usize, _title: Option<&str>) -> Option<String> { None }
#[cfg(not(windows))]
pub fn pick_files(_owner_hwnd: usize, _title: Option<&str>, _filters: &[(&str, &str)], _multi: bool) -> Vec<String> { Vec::new() }
#[cfg(not(windows))]
pub fn open_external(url: &str) -> bool {
    if !is_allowed_external_url(url) { return false; }
    let opener = if cfg!(target_os = "macos") { "/usr/bin/open" } else { "/usr/bin/xdg-open" };
    let Ok(mut child) = std::process::Command::new(opener).arg(url.trim()).spawn() else { return false; };
    std::thread::spawn(move || { let _ = child.wait(); });
    true
}
#[cfg(not(windows))]
pub fn show_in_folder(path: &str) -> bool { Path::new(path).exists() }
#[cfg(not(windows))]
pub fn read_clipboard_text() -> Option<String> { None }
#[cfg(not(windows))]
pub fn write_clipboard_text(_text: &str) -> bool { false }
#[cfg(not(windows))]
pub fn window_minimize(_hwnd: usize) {}
#[cfg(not(windows))]
pub fn window_toggle_maximize(_hwnd: usize) -> bool { false }
#[cfg(not(windows))]
pub fn window_start_drag(_hwnd: usize) {}
#[cfg(not(windows))]
pub fn window_is_maximized(_hwnd: usize) -> bool { false }
#[cfg(not(windows))]
pub fn window_is_fullscreen(_hwnd: usize) -> bool { false }
#[cfg(not(windows))]
pub fn window_set_fullscreen(_hwnd: usize, _fullscreen: bool) {}
#[cfg(not(windows))]
pub fn set_immersive_dark_mode(_hwnd: usize, _dark: bool) {}
#[cfg(not(windows))]
pub fn detect_system_locale() -> Option<String> {
    std::env::var("LANG").ok().and_then(|v| v.split('.').next().map(|s| s.replace('_', "-")))
}
#[cfg(windows)]
#[path = "win32_dialogs/guards.rs"]
mod guards;
#[cfg(windows)]
pub use guards::decode_utf16_bounded;
#[cfg(windows)]
pub mod menu;

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    #[test]
    fn explorer_uses_native_paths_and_one_quoted_argument() {
        let explorer_selection = |path| coop_primitives::paths::explorer_path_argument(path, true);
        assert_eq!(explorer_selection("F:/a,b/test x.txt").as_deref(), Some(r#"/select,"F:\a,b\test x.txt""#));
        assert_eq!(explorer_selection("F:/").as_deref(), Some(r#"/select,"F:\\""#));
        assert!(explorer_selection("//server/share").is_none());
        assert!(explorer_selection("F:/a\"b").is_none());
    }

    #[test]
    fn remote_editor_links_are_limited_to_ssh_routes() {
        use super::is_allowed_external_url as allowed;
        assert!(allowed("vscode://vscode-remote/ssh-remote+dev%40host/repo"));
        assert!(allowed("zed://ssh/host/repo"));
        assert!(allowed("jetbrains://gateway/ssh/environment?h=host&launchIde=true&ideHint=IU&projectHint=%2Frepo"));
        assert!(!allowed("vscode://extension/install"));
        assert!(!allowed("cursor://vscode-remote/ssh-remote+host/x?command=run"));
        assert!(!allowed("zed://ssh/host/\0invalid"));
        assert!(!allowed("jetbrains://gateway/ssh/environment?other=true"));
    }

    #[cfg(windows)]
    #[test]
    fn clipboard_utf16_decoder_stops_at_slice_bound_without_nul() {
        let non_terminated = [b'H' as u16, b'i' as u16, b'!' as u16];
        assert_eq!(super::guards::decode_utf16_bounded(&non_terminated), "Hi!");
        let with_nul = [b'A' as u16, b'B' as u16, 0, b'C' as u16];
        assert_eq!(super::guards::decode_utf16_bounded(&with_nul), "AB");
    }
}
