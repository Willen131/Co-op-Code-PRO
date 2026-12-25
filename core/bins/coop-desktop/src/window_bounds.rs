//! @layer L4
//! @purpose Default 1700x1200 (2560x1440) window sizing & persistent user bounds in userdata/desktop-settings.json
//! @invariants Zero unwrap/expect/todo; atomic temp+rename writes; preserves unknown settings keys; <= 160 LOC
//! @public-surface DEFAULT_WIDE_WINDOW_WIDTH, DEFAULT_WIDE_WINDOW_HEIGHT, compute_default_window_bounds_for_work_area, compute_default_window_bounds, resolve_initial_window_bounds, capture_hwnd_window_bounds, save_desktop_window_bounds

use std::fs;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Map, Value, json};

use crate::legacy_home::{DESKTOP_SETTINGS_FILE, load_desktop_window_bounds};
use crate::tray_window::{WindowBounds, sanitize_window_bounds};

pub const DEFAULT_WIDE_WINDOW_WIDTH: u32 = 1700;
pub const DEFAULT_WIDE_WINDOW_HEIGHT: u32 = 1200;
const MIN_DEFAULT_WIDTH: u32 = 960;
const MIN_DEFAULT_HEIGHT: u32 = 640;
const WORK_AREA_MARGIN: i32 = 48;

static SAVE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Computes default centered window bounds for a given monitor work area.
/// On a 2560x1440 display (work area ~2560x1392), returns exactly 1700x1200 centered.
pub fn compute_default_window_bounds_for_work_area(
    work_x: i32,
    work_y: i32,
    work_w: i32,
    work_h: i32,
) -> WindowBounds {
    let avail_w = work_w.max(MIN_DEFAULT_WIDTH as i32);
    let avail_h = work_h.max(MIN_DEFAULT_HEIGHT as i32);
    let width = if avail_w >= DEFAULT_WIDE_WINDOW_WIDTH as i32 {
        DEFAULT_WIDE_WINDOW_WIDTH
    } else {
        (avail_w - WORK_AREA_MARGIN).max(MIN_DEFAULT_WIDTH as i32) as u32
    };
    let height = if avail_h >= DEFAULT_WIDE_WINDOW_HEIGHT as i32 {
        DEFAULT_WIDE_WINDOW_HEIGHT
    } else {
        (avail_h - WORK_AREA_MARGIN).max(MIN_DEFAULT_HEIGHT as i32) as u32
    };
    let x = work_x + ((avail_w - width as i32) / 2).max(0);
    let y = work_y + ((avail_h - height as i32) / 2).max(0);
    WindowBounds { x, y, width, height, is_maximized: false }
}

pub fn compute_default_window_bounds() -> WindowBounds {
    #[cfg(windows)]
    {
        if let Some((wx, wy, ww, wh)) = primary_work_area_win32() {
            return compute_default_window_bounds_for_work_area(wx, wy, ww, wh);
        }
    }
    WindowBounds {
        x: 120,
        y: 80,
        width: DEFAULT_WIDE_WINDOW_WIDTH,
        height: DEFAULT_WIDE_WINDOW_HEIGHT,
        is_maximized: false,
    }
}

/// Returns saved user window bounds when present and valid; otherwise computes smart default bounds.
pub fn resolve_initial_window_bounds(home_dir: &Path) -> WindowBounds {
    load_desktop_window_bounds(home_dir).unwrap_or_else(compute_default_window_bounds)
}

pub fn load_zoom(home:&Path)->Option<f64>{
    crate::host_port::read_client_settings_file(&home.join("userdata/window-zoom.json"))["zoomFactor"].as_f64().filter(|v|(0.5..=3.0).contains(v))
}

pub fn save_zoom(home:&Path,factor:f64)->Result<(),String>{
    crate::host_port::write_client_settings_atomic(&home.join("userdata/window-zoom.json"),&json!({"zoomFactor":factor}))
}

/// Atomically persists the user's window bounds into `<home_dir>/userdata/desktop-settings.json`,
/// preserving any other keys already present in the file.
pub fn save_desktop_window_bounds(home_dir: &Path, bounds: WindowBounds) -> io::Result<()> {
    let Some(clean) = sanitize_window_bounds(bounds, false, None) else {
        return Ok(());
    };
    let userdata = home_dir.join("userdata");
    fs::create_dir_all(&userdata)?;
    let path = userdata.join(DESKTOP_SETTINGS_FILE);
    let mut root: Map<String, Value> = fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    root.insert(
        String::from("mainWindowBounds"),
        json!({
            "x": clean.x,
            "y": clean.y,
            "width": clean.width,
            "height": clean.height,
            "isMaximized": clean.is_maximized,
        }),
    );
    root.insert(String::from("mainWindowBoundsVersion"), json!(1));
    let bytes = serde_json::to_vec_pretty(&Value::Object(root))
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    let seq = SAVE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = userdata.join(format!("{DESKTOP_SETTINGS_FILE}.{}.{seq}.tmp", std::process::id()));
    fs::write(&tmp, bytes)?;
    match fs::rename(&tmp, &path) {
        Ok(()) => Ok(()),
        Err(err) => {
            let _ = fs::remove_file(&tmp);
            Err(err)
        }
    }
}

/// Captures the normal (restored) bounds and maximized state of an active Win32 HWND.
pub fn capture_hwnd_window_bounds(hwnd: usize) -> Option<WindowBounds> {
    if hwnd == 0 {
        return None;
    }
    #[cfg(windows)]
    {
        capture_hwnd_bounds_win32(hwnd)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Captures bounds from `hwnd` and atomically persists them to `<home_dir>/userdata/desktop-settings.json`.
pub fn persist_hwnd_bounds(home_dir: Option<&Path>, hwnd: Option<usize>) -> Option<WindowBounds> {
    let bounds = capture_hwnd_window_bounds(hwnd?)?;
    if let Some(dir) = home_dir
        && let Err(err) = save_desktop_window_bounds(dir, bounds)
    {
        tracing::warn!(%err, "failed to persist user window bounds");
    }
    Some(bounds)
}

#[cfg(windows)]
fn primary_work_area_win32() -> Option<(i32, i32, i32, i32)> {
    const SPI_GETWORKAREA: u32 = 0x0030;
    #[repr(C)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SystemParametersInfoW(action: u32, param: u32, pv: *mut Rect, win_ini: u32) -> i32;
    }
    let mut rc = Rect { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: valid writable RECT pointer for SPI_GETWORKAREA.
    let ok = unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut rc, 0) };
    if ok == 0 || rc.right <= rc.left || rc.bottom <= rc.top {
        return None;
    }
    Some((rc.left, rc.top, rc.right - rc.left, rc.bottom - rc.top))
}

#[cfg(any(windows, test))]
fn placement_is_maximized(show_cmd: u32, flags: u32) -> bool {
    const SW_SHOWMINIMIZED: u32 = 2;
    const SW_SHOWMAXIMIZED: u32 = 3;
    const WPF_RESTORETOMAXIMIZED: u32 = 0x0002;
    show_cmd == SW_SHOWMAXIMIZED
        || (show_cmd == SW_SHOWMINIMIZED && (flags & WPF_RESTORETOMAXIMIZED) != 0)
}

#[cfg(windows)]
fn capture_hwnd_bounds_win32(hwnd: usize) -> Option<WindowBounds> {
    use std::ffi::c_void;
    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }
    #[repr(C)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }
    #[repr(C)]
    struct WindowPlacement {
        length: u32,
        flags: u32,
        show_cmd: u32,
        min_pos: Point,
        max_pos: Point,
        normal_pos: Rect,
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetWindowPlacement(hwnd: *mut c_void, lpwndpl: *mut WindowPlacement) -> i32;
    }
    let mut wp = WindowPlacement {
        length: std::mem::size_of::<WindowPlacement>() as u32,
        flags: 0,
        show_cmd: 0,
        min_pos: Point { x: 0, y: 0 },
        max_pos: Point { x: 0, y: 0 },
        normal_pos: Rect { left: 0, top: 0, right: 0, bottom: 0 },
    };
    // SAFETY: valid initialized WINDOWPLACEMENT struct and live HWND from host.
    if unsafe { GetWindowPlacement(hwnd as *mut c_void, &mut wp) } == 0 {
        return None;
    }
    let w = wp.normal_pos.right - wp.normal_pos.left;
    let h = wp.normal_pos.bottom - wp.normal_pos.top;
    if w <= 0 || h <= 0 {
        return None;
    }
    sanitize_window_bounds(
        WindowBounds {
            x: wp.normal_pos.left,
            y: wp.normal_pos.top,
            width: w as u32,
            height: h as u32,
            is_maximized: placement_is_maximized(wp.show_cmd, wp.flags),
        },
        false,
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_bounds_use_1700x1200_on_2560x1440_and_clamp_smaller_displays() {
        let qhd = compute_default_window_bounds_for_work_area(0, 0, 2560, 1392);
        assert_eq!((qhd.width, qhd.height, qhd.is_maximized), (1700, 1200, false));
        assert_eq!((qhd.x, qhd.y), (430, 96));

        let fhd = compute_default_window_bounds_for_work_area(0, 0, 1920, 1032);
        assert_eq!((fhd.width, fhd.height), (1700, 984));
    }

    #[test]
    fn user_resized_bounds_persist_and_override_default_on_next_launch() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("coop-bounds-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let custom = WindowBounds { x: 210, y: 95, width: 1520, height: 980, is_maximized: false };
        save_desktop_window_bounds(&dir, custom)?;
        save_zoom(&dir,1.25).map_err(io::Error::other)?;
        let mut snapshot=crate::tray_window::BootSnapshot::for_platform(crate::tray_window::HostPlatform::Win32);
        snapshot.zoom_factor=load_zoom(&dir);
        assert_eq!(snapshot.to_bridge_snapshot().zoom_factor,1.25);
        assert_eq!(resolve_initial_window_bounds(&dir), custom);
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn minimized_maximized_window_preserves_maximized_flag() {
        assert!(placement_is_maximized(3, 0));
        assert!(placement_is_maximized(2, 0x0002));
        assert!(!placement_is_maximized(2, 0));
        assert!(!placement_is_maximized(1, 0x0002));
    }
}
