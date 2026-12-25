//! @layer L4
//! @purpose Legacy Windows home adoption, durable `userdata/environment-id` parity, and `userdata/{server-runtime.json,desktop-host-scope}` helpers
//! @invariants Strictly read-only SQLite probe; explicit `--home-dir` and `COOP_CODE_HOME` always win; zero unwrap/expect/todo; <= 600 LOC
//! @public-surface HomeEnvSnapshot, resolve_default_home_dir_from, has_real_user_data, load_or_create_environment_id, server_runtime_json_path, desktop_host_scope_path, write_server_runtime_json, ensure_desktop_host_scope

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use coop_server_gateway::auth::random_hex;
use coop_server_runtime::ServerSecretStore;
use coop_sqlite::owner_lock::preferred_home;
#[cfg(test)]
use coop_sqlite::owner_lock::probe_db_has_user_data;
use serde::Deserialize;
use serde_json::json;

use crate::commands::ServerCliError;

#[cfg(test)]
#[path = "home_compat_tests.rs"]
mod tests;

pub const HOME_POINTER_FILE: &str = "home-pointer.json";
pub const ENVIRONMENT_ID_FILE: &str = "environment-id";
pub const SERVER_RUNTIME_JSON_FILE: &str = "server-runtime.json";
pub const DESKTOP_HOST_SCOPE_FILE: &str = "desktop-host-scope";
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HomePointer {
    home_dir: Option<String>,
    mode: Option<String>,
}

pub fn resolve_default_home_dir_from(env: &HomeEnvSnapshot) -> PathBuf {
    if let Some(ref explicit) = env.coop_code_home {
        return explicit.clone();
    }
    let Some(pro_home) = env
        .user_profile
        .as_ref()
        .or(env.home.as_ref())
        .map(|p| p.join(".coop-code"))
    else {
        return PathBuf::from(".coop-code");
    };
    if !env.is_windows {
        return pro_home;
    }
    if let Some(pointed) = read_home_pointer(&pro_home) {
        return pointed;
    }
    let candidates = LEGACY_DIR_NAMES.iter().flat_map(|name| {
        [&env.local_app_data, &env.app_data]
            .into_iter()
            .flatten()
            .map(move |base| base.join(name))
    });
    let candidates = candidates
        .chain(env.user_profile.as_ref().or(env.home.as_ref()).map(|p| p.join(".t3")))
        .chain(env.app_data.as_ref().map(|p| p.join("t3code-v2")));
    preferred_home(&pro_home, candidates)
}

pub fn prepare_serve_home() -> Result<PathBuf, String> {
    let env = HomeEnvSnapshot::from_process_env();
    let selected = resolve_default_home_dir_from(&env);
    if env.is_windows && env.coop_code_home.is_none()
        && let Some(profile) = env.user_profile.as_ref().or(env.home.as_ref())
    {
        let target = profile.join(".coop-code");
        if selected != target && read_home_pointer(&target).is_none() {
            coop_sqlite::owner_lock::migrate_profile(&selected,&target).map_err(|e|format!("Cannot migrate legacy profile: {e}"))?;
            return Ok(target);
        }
    }
    Ok(selected)
}

fn read_home_pointer(pro_home: &Path) -> Option<PathBuf> {
    let raw = fs::read_to_string(pro_home.join(HOME_POINTER_FILE)).ok()?;
    let pointer: HomePointer = serde_json::from_str(&raw).ok()?;
    if pointer
        .mode
        .as_deref()
        .is_some_and(|m| m.eq_ignore_ascii_case("isolated"))
    {
        return Some(pro_home.to_path_buf());
    }
    pointer
        .home_dir
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

#[cfg(test)]
fn has_real_user_data(home_dir: &Path) -> bool {
    let userdata = home_dir.join("userdata");
    probe_db_has_user_data(&userdata) || userdata.join("settings.json").is_file()
}

pub fn server_runtime_json_path(home_dir: &Path) -> PathBuf {
    home_dir.join("userdata").join(SERVER_RUNTIME_JSON_FILE)
}

pub fn desktop_host_scope_path(home_dir: &Path) -> PathBuf {
    home_dir.join("userdata").join(DESKTOP_HOST_SCOPE_FILE)
}

pub fn environment_id_path(home_dir: &Path) -> PathBuf {
    home_dir.join("userdata").join(ENVIRONMENT_ID_FILE)
}

/// Resolves the durable environment ID with legacy parity:
/// 1. Reads `<homeDir>/userdata/environment-id` (UTF-8 trimmed) if present & non-empty.
/// 2. Else if `secrets/coop.environment.id.bin` exists, preserves it as `env-<32hex>`.
/// 3. Else generates a new secret ID and mirrors it to `<homeDir>/userdata/environment-id`.
pub fn load_or_create_environment_id(
    home_dir: &Path,
    secrets: &ServerSecretStore,
) -> Result<String, ServerCliError> {
    let env_id_file = environment_id_path(home_dir);
    if let Ok(raw) = fs::read_to_string(&env_id_file) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_owned());
        }
    }
    if let Some(existing) = secrets.get("coop.environment.id").map_err(|err| {
        ServerCliError::Runtime {
            reason: format!("read durable environment id secret: {err}"),
        }
    })? && !existing.is_empty()
    {
        return Ok(format_env_hex(existing.expose_secret()));
    }
    let created = secrets
        .get_or_create_random("coop.environment.id", 16)
        .map_err(|err| ServerCliError::Runtime {
            reason: format!("create durable environment id: {err}"),
        })?;
    let env_id = format_env_hex(created.expose_secret());
    if let Some(parent) = env_id_file.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&env_id_file, format!("{env_id}\n"));
    Ok(env_id)
}

fn format_env_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(4 + bytes.len() * 2);
    out.push_str("env-");
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

pub fn ensure_desktop_host_scope(home_dir: &Path) -> Result<String, ServerCliError> {
    let path = desktop_host_scope_path(home_dir);
    if let Ok(raw) = fs::read_to_string(&path) {
        let trimmed = raw.trim();
        if trimmed.len() == 32 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(trimmed.to_ascii_lowercase());
        }
    }
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let scope = random_hex(16);
    let _ = fs::write(&path, format!("{scope}\n"));
    Ok(scope)
}

pub fn write_server_runtime_json(
    home_dir: &Path,
    host: &str,
    port: u16,
    environment_id: &str,
    mode: &str,
) {
    let path = server_runtime_json_path(home_dir);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let payload = json!({
        "pid": std::process::id(),
        "host": host,
        "port": port,
        "environmentId": environment_id,
        "mode": mode,
        "serverVersion": env!("CARGO_PKG_VERSION"),
    });
    if let Ok(bytes) = serde_json::to_vec_pretty(&payload) {
        let tmp = path.with_extension("json.tmp");
        if fs::write(&tmp, &bytes).is_ok() && fs::rename(&tmp, &path).is_err() {
            let _ = fs::write(&path, &bytes);
            let _ = fs::remove_file(&tmp);
        }
    }
}
