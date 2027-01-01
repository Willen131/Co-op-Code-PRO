//! Window sizing and native color preferences.
use super::super::model::{LayoutMetrics, PixelRect, ThemePalette};
use super::{WINDOW_EX_STYLE, WINDOW_STYLE};
use std::ffi::c_void;
use std::ptr;
use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
};
use windows_sys::Win32::UI::HiDpi::AdjustWindowRectExForDpi;

const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
const DWMWA_BORDER_COLOR: u32 = 34;
const DWMWA_CAPTION_COLOR: u32 = 35;
const DWMWA_TEXT_COLOR: u32 = 36;
const DWMWCP_ROUND: u32 = 2;

#[link(name = "dwmapi")]
unsafe extern "system" {
    fn DwmSetWindowAttribute(
        hwnd: HWND,
        attribute: u32,
        value: *const c_void,
        value_size: u32,
    ) -> i32;
}

pub(super) fn system_dark_mode() -> bool {
    coop_desktop::native_host::HostUi::system_dark_mode()
}

pub(super) fn apply_dwm_theme(hwnd: HWND, dark: bool) {
    if hwnd.is_null() {
        return;
    }
    let palette = ThemePalette::for_dark(dark);
    let dark_val: i32 = i32::from(dark);
    let corner: u32 = DWMWCP_ROUND;
    let border: u32 = palette.border;
    let caption: u32 = palette.bg;
    let text: u32 = palette.text_primary;
    // SAFETY: applies standard Win10/Win11 DWM attributes to our owned HWND; unsupported attrs are ignored.
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            ptr::from_ref(&dark_val).cast(),
            std::mem::size_of::<i32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            ptr::from_ref(&corner).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            ptr::from_ref(&border).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CAPTION_COLOR,
            ptr::from_ref(&caption).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TEXT_COLOR,
            ptr::from_ref(&text).cast(),
            std::mem::size_of::<u32>() as u32,
        );
    }
}

pub(super) fn outer_size_for_dpi(dpi: u32) -> (i32, i32) {
    let layout = LayoutMetrics::for_dpi(dpi);
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: layout.client_w,
        bottom: layout.client_h,
    };
    // SAFETY: valid RECT pointer and DPI-scaled frame calculation.
    unsafe {
        let _ = AdjustWindowRectExForDpi(&mut rect, WINDOW_STYLE, 0, WINDOW_EX_STYLE, layout.dpi);
    }
    (
        (rect.right - rect.left).max(1),
        (rect.bottom - rect.top).max(1),
    )
}

pub(super) fn primary_work_area() -> PixelRect {
    // SAFETY: queries the primary monitor work area via MonitorFromPoint + GetMonitorInfoW.
    unsafe {
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        if !mon.is_null() {
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(mon, &mut info) != 0
                && info.rcWork.right > info.rcWork.left
                && info.rcWork.bottom > info.rcWork.top
            {
                return PixelRect {
                    left: info.rcWork.left,
                    top: info.rcWork.top,
                    right: info.rcWork.right,
                    bottom: info.rcWork.bottom,
                };
            }
        }
    }
    PixelRect::new(0, 0, 1280, 720)
}
