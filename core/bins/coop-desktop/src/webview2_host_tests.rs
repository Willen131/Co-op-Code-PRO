//! Deterministic Win32 top-level `WS_CLIPCHILDREN` and background erase tests.
use super::*;
use crate::tray_window::{WIN32_CAPTION_BUTTONS_WIDTH_DIP, build_titlebar_appearance};

#[test]
fn hidden_and_minimized_are_independent_per_window() {
    let mut a = Visibility::default();
    let mut b = Visibility::default();
    assert_eq!(a.take_change(), Some(true));
    a.hidden = true;
    assert_eq!(a.take_change(), Some(false));
    a.minimized = true;
    a.hidden = false;
    assert_eq!(a.take_change(), None);
    assert_eq!(b.take_change(), Some(true));
    a.minimized = false;
    assert_eq!(a.take_change(), Some(true));
    assert_eq!(a.take_change(), None);
}

const GWL_STYLE: i32 = -16;
const WS_CHILD: u32 = 0x4000_0000;
const WS_VISIBLE: u32 = 0x1000_0000;
const NULLREGION: i32 = 1;

unsafe extern "system" {
    fn GetWindowLongW(hwnd: *mut c_void, index: i32) -> i32;
    fn GetDC(hwnd: *mut c_void) -> *mut c_void;
    fn ReleaseDC(hwnd: *mut c_void, hdc: *mut c_void) -> i32;
    fn SendMessageW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize;
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateCompatibleDC(hdc: *mut c_void) -> *mut c_void;
    fn CreateCompatibleBitmap(hdc: *mut c_void, cx: i32, cy: i32) -> *mut c_void;
    fn SelectObject(hdc: *mut c_void, h: *mut c_void) -> *mut c_void;
    fn DeleteObject(h: *mut c_void) -> i32;
    fn DeleteDC(hdc: *mut c_void) -> i32;
    fn SetPixel(hdc: *mut c_void, x: i32, y: i32, color: u32) -> u32;
    fn GetPixel(hdc: *mut c_void, x: i32, y: i32) -> u32;
    fn GetClipBox(hdc: *mut c_void, rect: *mut Rect) -> i32;
}

#[test]
fn host_window_style_includes_ws_clipchildren_and_overlappedwindow() {
    assert_eq!(HOST_WINDOW_STYLE & WS_OVERLAPPEDWINDOW, WS_OVERLAPPEDWINDOW);
    assert_eq!(HOST_WINDOW_STYLE & WS_CLIPCHILDREN, WS_CLIPCHILDREN);
}

#[test]
fn native_win32_frame_sets_ws_clipchildren_clips_child_and_erases_uncovered_bg()
-> Result<(), Box<dyn std::error::Error>> {
    let appearance = build_titlebar_appearance(0x0012_1213, WIN32_CAPTION_BUTTONS_WIDTH_DIP)?;
    let bounds = WindowBounds {
        x: -32_000,
        y: -32_000,
        width: 400,
        height: 300,
        is_maximized: false,
    };
    let frame = NativeWin32Frame::create(bounds, appearance, false)?;
    let hwnd = frame.hwnd_usize() as *mut c_void;

    // SAFETY: broadcast only to the isolated test HWND on its own STA.
    unsafe {
        SendMessageW(hwnd, WM_POWERBROADCAST, 10, 0);
        assert!(!take_power_resume(Some(frame.hwnd_usize())));
        for event in [PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND] {
            assert_eq!(SendMessageW(hwnd, WM_POWERBROADCAST, event, 0), 1);
            assert!(!take_power_resume(None));
            assert!(take_power_resume(Some(frame.hwnd_usize())));
            assert!(!take_power_resume(Some(frame.hwnd_usize())));
        }
    }

    // SAFETY: `frame` owns a valid top-level HWND on this thread.
    let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) as u32 };
    assert_eq!(style & WS_CLIPCHILDREN, WS_CLIPCHILDREN);
    assert_eq!(style & WS_OVERLAPPEDWINDOW, WS_OVERLAPPEDWINDOW);

    // Verify `WM_ERASEBKGND` paints solid `HOST_BG_RGB` over sentinel pixels (no glass bleed).
    let mut client = Rect {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: queries client rect and draws `WM_ERASEBKGND` into a memory bitmap.
    let (erased, pixel_bgr, brush_color) = unsafe {
        assert_ne!(GetClientRect(hwnd, &mut client), 0);
        let screen_dc = GetDC(std::ptr::null_mut());
        let mem_dc = CreateCompatibleDC(screen_dc);
        let bmp = CreateCompatibleBitmap(screen_dc, client.right.max(4), client.bottom.max(4));
        let prev = SelectObject(mem_dc, bmp);
        let _ = SetPixel(mem_dc, 2, 2, 0x00FF_00FF);
        let old_brush = SetDCBrushColor(mem_dc, 0x00AB_CDEF);
        let res = SendMessageW(hwnd, WM_ERASEBKGND, mem_dc as usize, 0);
        let brush_color = SetDCBrushColor(mem_dc, old_brush);
        let px = GetPixel(mem_dc, 2, 2);
        let _ = SelectObject(mem_dc, prev);
        let _ = DeleteObject(bmp);
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(std::ptr::null_mut(), screen_dc);
        (res, px, brush_color)
    };
    assert_eq!(erased, 1);
    assert_eq!(brush_color, 0x00AB_CDEF);
    assert_ne!(pixel_bgr, 0x00FF_00FF);
    let expected_bgr = ((0x13u32) << 16) | ((0x12u32) << 8) | 0x12u32;
    assert_eq!(pixel_bgr, expected_bgr);

    // Mount a full-client child HWND and confirm `GetDC(parent)` clips it out via `WS_CLIPCHILDREN`.
    let static_class = wide_nul("STATIC");
    let empty = wide_nul("");
    // SAFETY: creates a temporary child HWND inside `frame` and inspects parent DC clipping.
    let clip_kind = unsafe {
        let child = CreateWindowExW(
            0,
            static_class.as_ptr(),
            empty.as_ptr(),
            WS_CHILD | WS_VISIBLE,
            0,
            0,
            client.right.max(1),
            client.bottom.max(1),
            hwnd,
            std::ptr::null_mut(),
            GetModuleHandleW(std::ptr::null()),
            std::ptr::null_mut(),
        );
        assert!(!child.is_null());
        let hdc = GetDC(hwnd);
        let mut clip = Rect {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        let kind = GetClipBox(hdc, &mut clip);
        let _ = ReleaseDC(hwnd, hdc);
        let _ = DestroyWindow(child);
        kind
    };
    assert_eq!(clip_kind, NULLREGION);
    Ok(())
}
