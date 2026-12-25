//! @layer L4
//! @purpose Win32 native popup context menus with dark-mode gating, bounds/zoom safety, and RAII handles.
//! @invariants Depth <= 8, items <= 256, Build >= 18362 uxtheme gate, non-reentrant popup tracking.
//! @public-surface cancel, cancel_from_message, apply_theme, zoom, show, resolve_client_point

use std::sync::atomic::{AtomicBool, Ordering};
use serde_json::Value;
use windows_sys::Win32::{
    Foundation::{HMODULE, HWND, POINT, RECT},
    Graphics::Gdi::ClientToScreen,
    System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32},
    UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::*},
};

#[path = "menu_model.rs"]
mod model;
pub use model::resolve_client_point;
#[cfg(test)]
#[path = "menu_tests.rs"]
mod tests;

use model::MenuEntry;

static MENU_OPEN: AtomicBool = AtomicBool::new(false);

struct Menu(HMENU);
struct MenuOpenGuard;

impl Drop for MenuOpenGuard {
    fn drop(&mut self) {
        MENU_OPEN.store(false, Ordering::Release);
    }
}

pub(crate) fn cancel() {
    // SAFETY: called on the host UI thread; EndMenu is a safe no-op if no menu is active.
    unsafe { let _ = EndMenu(); }
}

// TrackPopupMenuEx pumps STA callbacks while the outer IPC queue is blocked.
pub(crate) fn cancel_from_message(text: &str) {
    use coop_contracts::generated::ipc_channels::CONTEXT_MENU_CHANNEL;
    if text.contains(CONTEXT_MENU_CHANNEL)
        && let Ok(msg) = serde_json::from_str::<Value>(text)
        && msg["kind"] == "invoke"
        && msg["channel"] == CONTEXT_MENU_CHANNEL
        && (MENU_OPEN.load(Ordering::Acquire)
            || msg["payload"]["items"].as_array().is_some_and(Vec::is_empty))
    {
        cancel();
    }
}

impl Drop for Menu {
    fn drop(&mut self) {
        // SAFETY: only untransferred handles reach Drop.
        unsafe { DestroyMenu(self.0); }
    }
}

impl Menu {
    fn insert(&self, mut info: MENUITEMINFOW) -> Result<(), String> {
        info.cbSize = size_of::<MENUITEMINFOW>() as u32;
        // SAFETY: InsertMenuItem copies the label before returning.
        if unsafe { InsertMenuItemW(self.0, u32::MAX, 1, &info) } == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(())
    }

    fn from_entries(
        entries: &[MenuEntry],
        ids: &mut Vec<Value>,
        keyboard: bool,
    ) -> Result<Self, String> {
        // SAFETY: the handle is checked before use.
        let handle = unsafe { CreatePopupMenu() };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let menu = Menu(handle);
        let mut highlight = keyboard;
        for entry in entries {
            match entry {
                MenuEntry::Separator => {
                    menu.insert(MENUITEMINFOW {
                        fMask: MIIM_FTYPE,
                        fType: MFT_SEPARATOR,
                        ..Default::default()
                    })?;
                }
                MenuEntry::Submenu { label, disabled, children } => {
                    let child = Self::from_entries(children, ids, false)?;
                    let mut wide: Vec<_> = label.replace('&', "&&").encode_utf16().chain([0]).collect();
                    let mut info = MENUITEMINFOW {
                        fMask: MIIM_STRING | MIIM_STATE | MIIM_SUBMENU,
                        dwTypeData: wide.as_mut_ptr(),
                        hSubMenu: child.0,
                        ..Default::default()
                    };
                    if *disabled {
                        info.fState |= MFS_DISABLED;
                    } else if highlight {
                        info.fState |= MFS_HILITE;
                        highlight = false;
                    }
                    menu.insert(info)?;
                    std::mem::forget(child);
                }
                MenuEntry::Item { id, label, disabled, checked } => {
                    let mut wide: Vec<_> = label.replace('&', "&&").encode_utf16().chain([0]).collect();
                    let mut info = MENUITEMINFOW {
                        fMask: MIIM_STRING | MIIM_STATE | MIIM_ID,
                        dwTypeData: wide.as_mut_ptr(),
                        ..Default::default()
                    };
                    if *disabled {
                        info.fState |= MFS_DISABLED;
                    } else if highlight {
                        info.fState |= MFS_HILITE;
                        highlight = false;
                    }
                    if *checked {
                        info.fState |= MFS_CHECKED;
                    }
                    ids.push(id.clone());
                    info.wID = ids.len() as u32;
                    menu.insert(info)?;
                }
            }
        }
        Ok(menu)
    }
}

#[repr(C)]
struct RtlOsVersionInfoW {
    size: u32,
    major: u32,
    minor: u32,
    build: u32,
    platform_id: u32,
    csd_version: [u16; 128],
}

fn is_win10_1903_or_newer() -> bool {
    static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        // SAFETY: loads ntdll from System32 and invokes documented RtlGetVersion.
        unsafe {
            let dll = LoadLibraryExW(
                windows_sys::w!("ntdll.dll"),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            );
            let Some(proc) = (!dll.is_null())
                .then(|| GetProcAddress(dll, c"RtlGetVersion".as_ptr().cast()))
                .flatten()
            else {
                return false;
            };
            let get_ver: unsafe extern "system" fn(*mut RtlOsVersionInfoW) -> i32 =
                std::mem::transmute(proc);
            let mut info = RtlOsVersionInfoW {
                size: size_of::<RtlOsVersionInfoW>() as u32,
                major: 0,
                minor: 0,
                build: 0,
                platform_id: 0,
                csd_version: [0; 128],
            };
            get_ver(&mut info) == 0 && (info.major > 10 || (info.major == 10 && info.build >= 18362))
        }
    })
}

pub(crate) fn apply_theme(window: usize, dark: bool) {
    if !is_win10_1903_or_newer() {
        return;
    }
    static UX: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    // SAFETY: retain system uxtheme.dll; ordinal 135/136/133 signatures verified for Build >= 18362.
    unsafe {
        let dll = *UX.get_or_init(|| {
            LoadLibraryExW(
                windows_sys::w!("uxtheme.dll"),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            ) as usize
        }) as HMODULE;
        if dll.is_null() {
            return;
        }
        if let (Some(mode), Some(flush)) = (GetProcAddress(dll, 135 as _), GetProcAddress(dll, 136 as _)) {
            let set: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(mode);
            let refresh: unsafe extern "system" fn() = std::mem::transmute(flush);
            set(if dark { 2 } else { 3 });
            if window != 0
                && let Some(allow_fn) = GetProcAddress(dll, 133 as _)
            {
                let allow: unsafe extern "system" fn(HWND, i32) -> i32 =
                    std::mem::transmute(allow_fn);
                let _ = allow(window as HWND, i32::from(dark));
            }
            refresh();
        }
    }
}

unsafe extern "C" {
    fn coop_window_zoom(hwnd: HWND, factor: f64) -> f64;
}

pub fn zoom(hwnd: usize, factor: f64) -> f64 {
    // SAFETY: the native implementation checks the UI-thread host before access.
    unsafe { coop_window_zoom(hwnd as HWND, factor) }
}

pub fn show(window: usize, payload: &Value, dark: bool) -> Result<Value, String> {
    let hwnd = window as HWND;
    let items = payload["items"].as_array().ok_or("Missing menu items")?;
    if hwnd.is_null() {
        return Ok(Value::Null);
    }
    if items.is_empty() {
        cancel();
        return Ok(Value::Null);
    }
    let entries = model::normalize_items(items)?;
    let mut ids = Vec::new();
    let menu = Menu::from_entries(&entries, &mut ids, payload["source"] == "keyboard")?;
    if ids.is_empty() {
        return Ok(Value::Null);
    }
    if MENU_OPEN.swap(true, Ordering::AcqRel) {
        cancel();
        return Ok(Value::Null);
    }
    let _open_guard = MenuOpenGuard;
    apply_theme(window, dark);
    let mut pt = POINT::default();
    // SAFETY: the menu and POINT remain live through synchronous tracking.
    unsafe {
        let mut client = RECT::default();
        let client_rect = (GetClientRect(hwnd, &mut client) != 0)
            .then_some((client.left, client.top, client.right, client.bottom));
        let dpi = GetDpiForWindow(hwnd);
        let z = zoom(window, 0.0);
        let located = if let Some((cx, cy)) =
            model::resolve_client_point(&payload["position"], dpi, z, client_rect)
        {
            pt = POINT { x: cx, y: cy };
            if ClientToScreen(hwnd, &mut pt) != 0 { 1 } else { GetCursorPos(&mut pt) }
        } else if GetCursorPos(&mut pt) != 0 {
            1
        } else {
            pt = POINT { x: 0, y: 0 };
            ClientToScreen(hwnd, &mut pt)
        };
        if located == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let _ = SetForegroundWindow(hwnd);
        let selected = TrackPopupMenuEx(
            menu.0,
            TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
            pt.x,
            pt.y,
            hwnd,
            std::ptr::null(),
        );
        PostMessageW(hwnd, WM_NULL, 0, 0);
        Ok(model::resolve_selected_id(selected, &ids))
    }
}
