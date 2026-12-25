//! @layer L4
//! @purpose Smart Windows legacy home detection, home-pointer override & desktop window bounds loading
//! @invariants Strictly read-only SQLite probe; COOP_CODE_HOME always wins; zero unwrap/expect/todo; <= 600 LOC
//! @public-surface HomeEnvSnapshot, HomeSource, HomeResolution, resolve_default_home_dir, resolve_default_home_dir_from, has_real_user_data, load_desktop_window_bounds

use std::fs;
use std::path::{Path, PathBuf};

use coop_sqlite::owner_lock::{preferred_home, probe_db_has_user_data};
use serde::Deserialize;

use crate::tray_window::{WindowBounds, sanitize_window_bounds};

#[cfg(test)]
#[path = "legacy_home_tests.rs"]
mod tests;

pub const HOME_POINTER_FILE: &str = "home-pointer.json";
pub const DESKTOP_SETTINGS_FILE: &str = "desktop-settings.json";
const LEGACY_DIR_NAMES: &[&str] = &["CoopCodeOffline", "Co-op Code"];

#[derive(Debug, Clone, Default)]
pub struct HomeEnvSnapshot {
    pub is_windows: bool,
    pub coop_code_home: Option<PathBuf>,
    pub user_profile: Option<PathBuf>,
    pub home: Option<PathBuf>,
    pub local_app_data: Option<PathBuf>,
    pub app_data: Option<PathBuf>,
}

impl HomeEnvSnapshot {
    pub fn from_process_env() -> Self {
        let var = |key: &str| {
            std::env::var_os(key)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        Self {
            is_windows: cfg!(windows),
            coop_code_home: var("COOP_CODE_HOME"),
            user_profile: var("USERPROFILE"),
            home: var("HOME"),
            local_app_data: var("LOCALAPPDATA"),
            app_data: var("APPDATA"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomeSource {
    EnvVar,
    HomePointer,
    ProDefault,
    LegacyAdopted,
    Fallback,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomeResolution {
    pub path: PathBuf,
    pub source: HomeSource,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HomePointer {
    home_dir: Option<String>,
    mode: Option<String>,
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

/// Resolves the default Co-op Code home directory using the current process environment.
pub fn resolve_default_home_dir() -> PathBuf {
    let resolution = resolve_default_home_dir_from(&HomeEnvSnapshot::from_process_env());
    if resolution.source == HomeSource::LegacyAdopted {
        tracing::info!(home = %resolution.path.display(), "adopted legacy Windows home");
    }
    resolution.path
}

/// Pure, testable home resolution honoring env override, pointer file, and legacy takeover.
pub fn resolve_default_home_dir_from(env: &HomeEnvSnapshot) -> HomeResolution {
    if let Some(ref explicit) = env.coop_code_home {
        return HomeResolution { path: explicit.clone(), source: HomeSource::EnvVar };
    }
    let Some(pro_home) = default_pro_home(env) else {
        let fallback = env
            .local_app_data
            .as_ref()
            .map(|p| p.join("Co-op Code"))
            .unwrap_or_else(|| std::env::temp_dir().join("coop-code"));
        return HomeResolution { path: fallback, source: HomeSource::Fallback };
    };
    if !env.is_windows {
        return HomeResolution { path: pro_home, source: HomeSource::ProDefault };
    }
    if let Some(pointed) = read_home_pointer(&pro_home) {
        return pointed;
    }
    let path = preferred_home(&pro_home, legacy_candidates(env));
    let source = if path == pro_home {
        HomeSource::ProDefault
    } else {
        HomeSource::LegacyAdopted
    };
    HomeResolution { path, source }
}

fn default_pro_home(env: &HomeEnvSnapshot) -> Option<PathBuf> {
    env.user_profile
        .as_ref()
        .or(env.home.as_ref())
        .map(|p| p.join(".coop-code"))
}

fn legacy_candidates(env: &HomeEnvSnapshot) -> Vec<PathBuf> {
    let mut out = Vec::with_capacity(4);
    for name in LEGACY_DIR_NAMES {
        if let Some(ref local) = env.local_app_data {
            out.push(local.join(name));
        }
        if let Some(ref roaming) = env.app_data {
            out.push(roaming.join(name));
        }
    }
    if let Some(profile) = env.user_profile.as_ref().or(env.home.as_ref()) {
        out.push(profile.join(".t3"));
    }
    if let Some(roaming) = &env.app_data {
        out.push(roaming.join("t3code-v2"));
    }
    out
}

#[cfg(windows)]
#[path = "migration_window.rs"]
mod migration_window;

pub fn prepare_startup_home(interactive: bool) -> std::io::Result<PathBuf> {
    let env = HomeEnvSnapshot::from_process_env();
    let selected = resolve_default_home_dir_from(&env);
    if selected.source == HomeSource::LegacyAdopted
        && let Some(target) = default_pro_home(&env)
    {
        #[cfg(windows)]
        if interactive && !target.join("userdata/.migrated-from-legacy-v1.json").is_file() {
            migration_window::run(&selected.path, &target)?;
            return Ok(target);
        }
        #[cfg(not(windows))]
        let _ = interactive;
        coop_sqlite::owner_lock::migrate_profile(&selected.path, &target)?;
        return Ok(target);
    }
    Ok(selected.path)
}

fn read_home_pointer(pro_home: &Path) -> Option<HomeResolution> {
    let raw = fs::read_to_string(pro_home.join(HOME_POINTER_FILE)).ok()?;
    let pointer: HomePointer = serde_json::from_str(&raw).ok()?;
    if pointer.mode.as_deref().is_some_and(|m| m.eq_ignore_ascii_case("isolated")) {
        return Some(HomeResolution { path: pro_home.to_path_buf(), source: HomeSource::HomePointer });
    }
    let home_dir = pointer.home_dir.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())?;
    Some(HomeResolution { path: PathBuf::from(home_dir), source: HomeSource::HomePointer })
}

/// Checks whether a home directory contains real user data using strictly read-only probes.
pub fn has_real_user_data(home_dir: &Path) -> bool {
    let userdata = home_dir.join("userdata");
    probe_db_has_user_data(&userdata) || userdata.join("settings.json").is_file()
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
