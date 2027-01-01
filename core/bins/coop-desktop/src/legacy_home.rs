//! Expose shared home selection to the desktop and load saved window bounds
//! Startup uses the selected home in place. Only shared preparation may pin it.

use std::fs;
use std::path::{Path, PathBuf};

pub use coop_sqlite::{
    HOME_POINTER_FILE, HomeEnvSnapshot, HomeResolution, HomeSource, has_real_user_data,
    prepare_default_home_from, resolve_default_home_dir, resolve_default_home_dir_from,
};
use serde::Deserialize;

use crate::tray_window::{WindowBounds, sanitize_window_bounds};

#[cfg(test)]
#[path = "legacy_home_tests.rs"]
mod tests;

pub const DESKTOP_SETTINGS_FILE: &str = "desktop-settings.json";

pub fn prepare_startup_home(env: &HomeEnvSnapshot) -> PathBuf {
    prepare_default_home_from(env).path
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DesktopSettingsFile {
    main_window_bounds: Option<RawWindowBounds>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawWindowBounds {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    #[serde(default)]
    is_maximized: bool,
}

/// Loads saved main window bounds from `<home_dir>/userdata/desktop-settings.json`,
/// rejecting minimized (`-32000`) or degenerate dimensions.
pub fn load_desktop_window_bounds(home_dir: &Path) -> Option<WindowBounds> {
    let path = home_dir.join("userdata").join(DESKTOP_SETTINGS_FILE);
    let raw = fs::read_to_string(path).ok()?;
    let parsed: DesktopSettingsFile = serde_json::from_str(&raw).ok()?;
    let b = parsed.main_window_bounds?;
    let candidate = WindowBounds {
        x: b.x,
        y: b.y,
        width: b.width,
        height: b.height,
        is_maximized: b.is_maximized,
    };
    sanitize_window_bounds(candidate, false, None)
}
