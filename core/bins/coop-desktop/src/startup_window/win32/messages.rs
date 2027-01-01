//! Dispatch on the splash STA. Close and quit are consumed by the outer startup pump.
use super::*;
use windows_sys::Win32::Foundation::SetLastError;

unsafe fn shared_from_hwnd(hwnd: HWND) -> Option<Rc<SharedWindowState>> {
    // SAFETY: `GWLP_USERDATA` stores an `Rc::into_raw` pointer from WM_NCCREATE until WM_NCDESTROY.
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const SharedWindowState;
    if raw.is_null() {
        None
    } else {
        // SAFETY: the HWND owns a reference until WM_NCDESTROY on this STA.
        // Keep the state alive if a nested message destroys the window.
        unsafe {
            Rc::increment_strong_count(raw);
            Some(Rc::from_raw(raw))
        }
    }
}

pub(super) unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if hwnd.is_null() {
        return 0;
    }
    std::panic::catch_unwind(|| {
        if msg == WM_NCCREATE {
            let cs = lparam as *const CREATESTRUCTW;
            if !cs.is_null() {
                // SAFETY: `lpCreateParams` points to stack-owned `CreateParam` during `CreateWindowExW`.
                let param = unsafe { (*cs).lpCreateParams as *mut CreateParam };
                if !param.is_null()
                    && let Some(shared) = unsafe { (*param).shared.take() }
                {
                    let raw = Rc::into_raw(shared);
                    // SAFETY: a zero return may also be the initial userdata. Only transfer
                    // ownership to WM_NCDESTROY if the write succeeded.
                    unsafe {
                        SetLastError(0);
                        if SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize) == 0
                            && GetLastError() != 0
                        {
                            drop(Rc::from_raw(raw));
                            return 0;
                        }
                    }
                }
            }
            // SAFETY: delegates WM_NCCREATE to Win32 default window procedure.
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        if msg == WM_NCDESTROY {
            // SAFETY: clears GWLP_USERDATA first so no subsequent callback sees a dangling pointer.
            let raw =
                unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) } as *const SharedWindowState;
            let _resources = if raw.is_null() {
                None
            } else {
                // SAFETY: balances the single `Rc::into_raw` stored during WM_NCCREATE.
                let shared = unsafe { Rc::from_raw(raw) };
                shared.destroyed.store(true, Ordering::Release);
                shared.quit_hwnd.store(0, Ordering::Release);
                shared
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .mark_destroyed();
                shared.gdi.take()
            };
            // SAFETY: final default handling for WM_NCDESTROY.
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        // SAFETY: valid while `hwnd` is alive between WM_NCCREATE and WM_NCDESTROY.
        let Some(shared) = (unsafe { shared_from_hwnd(hwnd) }) else {
            // SAFETY: fallback before WM_NCCREATE completes.
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        };
        match msg {
            WM_CLOSE => {
                shared.close_requested.store(true, Ordering::Release);
                coop_desktop::native_host::signal_ui_wake();
                0
            }
            WM_COMMAND => {
                let id = wparam & 0xFFFF;
                let code = (wparam >> 16) & 0xFFFF;
                if id == IDM_QUIT && code == 0 {
                    shared.quit_requested.store(true, Ordering::Release);
                    coop_desktop::native_host::signal_ui_wake();
                    0
                } else {
                    // SAFETY: forwards unrelated command notifications.
                    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
                }
            }
            WM_ERASEBKGND => 1,
            WM_PAINT => {
                if let Some(_guard) = AtomicGuard::try_enter(&shared.in_paint)
                    && let Some(gdi) = shared.resources()
                {
                    paint_window(hwnd, shared.snapshot(), &gdi);
                    0
                } else {
                    // SAFETY: fallback validates the update region if re-entered or uninitialized.
                    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
                }
            }
            WM_DRAWITEM => {
                let ptr = lparam as *const DrawItemStruct;
                if !ptr.is_null() {
                    // SAFETY: `lparam` points to a valid DRAWITEMSTRUCT during WM_DRAWITEM.
                    let dis = unsafe { &*ptr };
                    if dis.ctl_id as usize == IDM_QUIT
                        && let Some(gdi) = shared.resources()
                    {
                        draw_quit_button(dis, shared.snapshot(), &gdi);
                        return 1;
                    }
                }
                // SAFETY: forwards non-matching owner-draw items.
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_DPICHANGED => {
                handle_dpi_changed(hwnd, &shared, wparam, lparam);
                0
            }
            WM_SETTINGCHANGE | WM_THEMECHANGED => {
                handle_theme_sync(hwnd, &shared);
                // SAFETY: lets Win32 complete system-setting broadcast handling.
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            // SAFETY: default processing for all unhandled window messages.
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    })
    .unwrap_or_else(|_| {
        // SAFETY: fallback if a panic were ever caught at the FFI boundary.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    })
}
