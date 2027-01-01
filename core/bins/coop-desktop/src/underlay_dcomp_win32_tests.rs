//! Deterministic Win32 DComp underlay + `WS_CLIPCHILDREN` compatibility tests.
use super::*;
use crate::native_host::NativePlatformWebViewHooks;

const GWL_STYLE: i32 = -16;
const WS_CLIPCHILDREN: u32 = 0x0200_0000;
const WS_CHILD: u32 = 0x4000_0000;
const WS_VISIBLE: u32 = 0x1000_0000;

unsafe extern "system" {
    fn GetWindowLongW(hwnd: *mut c_void, index: i32) -> i32;
    fn GetModuleHandleW(name: *const u16) -> *mut c_void;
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
}

fn wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[test]
fn dcomp_underlay_and_gdi_fallback_remain_intact_with_ws_clipchildren()
-> Result<(), Box<dyn std::error::Error>> {
    let hooks = NativePlatformWebViewHooks::create_initial(
        false,
        None,
        Some("http://coop-code.localhost/#/"),
    )?;
    let hwnd = hooks
        .active_hwnd_usize()
        .ok_or("expected hidden NativeWin32Frame HWND")?;

    // SAFETY: `hooks` owns a valid top-level Win32 HWND on this thread.
    let style = unsafe { GetWindowLongW(hwnd as *mut c_void, GWL_STYLE) as u32 };
    assert_eq!(style & WS_CLIPCHILDREN, WS_CLIPCHILDREN);

    let mut dcomp = Win32DCompState::create(Some(hwnd), None)?;
    assert!(dcomp.dcomp_device.is_some());
    assert!(dcomp._dcomp_target.is_some());
    assert!(dcomp.dcomp_visual.is_some());

    // Localized CEF composition slot with non-zero offset & clip renders without error.
    let slot = IntRect { x: 24, y: 48, width: 320, height: 200 };
    let clip = IntRect { x: 24, y: 48, width: 240, height: 160 };
    dcomp.apply_clip_and_offset(slot, clip);

    let bgra = vec![0xFFu8; 16 * 16 * 4];
    assert!(dcomp.upload_bgra_texture(&bgra, 16, 16, 16 * 4));
    dcomp.clear_content();

    // Even with a full-client child HWND + parent `WS_CLIPCHILDREN`, GDI fallback reaches the slot.
    let static_class = wide_nul("STATIC");
    let empty = wide_nul("");
    // SAFETY: mounts a temporary child HWND to verify `GetDCEx(DCX_CACHE)` fallback blitting.
    let blitted = unsafe {
        let child = CreateWindowExW(
            0,
            static_class.as_ptr(),
            empty.as_ptr(),
            WS_CHILD | WS_VISIBLE,
            0,
            0,
            400,
            300,
            hwnd as *mut c_void,
            std::ptr::null_mut(),
            GetModuleHandleW(std::ptr::null()),
            std::ptr::null_mut(),
        );
        assert!(!child.is_null());
        let ok = blit_bgra_gdi(hwnd, IntRect { x: 0, y: 0, width: 16, height: 16 }, &bgra, 16, 16);
        let _ = DestroyWindow(child);
        ok
    };
    assert!(blitted);
    Ok(())
}
