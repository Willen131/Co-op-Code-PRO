//! Prepare the shared home and maintain server metadata for desktop compatibility
//! Only prepare can pin a legacy home. Keep environment IDs and runtime files under the selected home.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use coop_server_gateway::auth::random_hex;
use coop_server_runtime::ServerSecretStore;
#[cfg(test)]
pub(crate) use coop_sqlite::HomeEnvSnapshot;
use serde_json::json;

use crate::commands::ServerCliError;

#[cfg(test)]
#[path = "home_compat_tests.rs"]
mod tests;

pub const ENVIRONMENT_ID_FILE: &str = "environment-id";
pub const SERVER_RUNTIME_JSON_FILE: &str = "server-runtime.json";
pub const DESKTOP_HOST_SCOPE_FILE: &str = "desktop-host-scope";

#[cfg(test)]
pub(crate) fn resolve_default_home_dir_from(env: &HomeEnvSnapshot) -> PathBuf {
    coop_sqlite::resolve_default_home_dir_from(env).path
}

pub(crate) fn prepare_serve_home_from(env: &coop_sqlite::HomeEnvSnapshot) -> PathBuf {
    coop_sqlite::prepare_default_home_from(env).path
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
