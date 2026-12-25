//! @layer L3
//! @purpose Local filesystem and secret-slot authentication probing for provider instances
//! @invariants Read-only probes; never spawns interactive CLIs or logs secret material; <= 600 LOC
//! @public-surface AuthProbe, has_managed_profile, is_managed, managed_codex_runtime, probe_instance_auth, read_instance_cache, resolve_instance_enabled, extract_cached_models

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::provider_rpc::install;
use crate::settings_secrets::{
    provider_auth_slot, provider_config_slot, provider_env_slot, secret_slot_exists,
};

pub(crate) fn has_managed_profile(shadow: &Path) -> bool {
    let path = shadow.join("auth.json");
    if !install::plain(&path, false) || !fs::metadata(&path).is_ok_and(|m| m.len() <= 1024 * 1024) {
        return false;
    }
    let Some(value) = fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
    else {
        return false;
    };
    [&value["tokens"]["access_token"], &value["OPENAI_API_KEY"]]
        .iter()
        .any(|v| v.as_str().is_some_and(|s| !s.trim().is_empty()))
}

pub(super) fn is_managed(entry: &Value) -> bool {
    entry["config"]["setupMode"] == "managed"
        && entry["config"]["binaryPath"]
            .as_str()
            .is_none_or(|s| s.is_empty() || s == "codex")
}

pub fn managed_codex_runtime(home: &Path, settings: &Value) -> Option<(PathBuf, PathBuf)> {
    let entry = &settings["providerInstances"]["codex"];
    if !cfg!(all(windows, target_arch = "x86_64"))
        || entry["enabled"] != true
        || entry["driver"] != "codex"
        || !is_managed(entry)
    {
        return None;
    }
    let binary = install::executable(home)?;
    let mut profile = home.to_owned();
    for part in ["userdata", "providers", "codex", "codex", "shadow"] {
        profile.push(part);
        if !install::plain(&profile, true) {
            return None;
        }
    }
    if !has_managed_profile(&profile) {
        return None;
    }
    Some((binary, profile))
}

fn sha256_hex(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    let mut out = String::with_capacity(64);
    for b in digest {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn dir_has_entries(path: &Path) -> bool {
    fs::read_dir(path).ok().and_then(|mut it| it.next()).is_some()
}

fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

pub(super) fn read_instance_cache(home_dir: &Path, instance_id: &str) -> Option<Value> {
    let path = home_dir.join("caches").join(format!("{instance_id}.json"));
    let raw = fs::read_to_string(path)
        .or_else(|_| {
            fs::read_to_string(
                home_dir
                    .join("userdata/provider-caches")
                    .join(format!("{instance_id}.json")),
            )
        })
        .ok()?;
    serde_json::from_str::<Value>(&raw).ok()
}

pub(super) fn has_any_provider_env_secret(
    secrets_dir: &Path,
    instance_id: &str,
    instance_cfg: Option<&Value>,
) -> bool {
    if let Some(env_arr) = instance_cfg.and_then(|v| v.get("environment")).and_then(Value::as_array) {
        for entry in env_arr {
            if let Some(var_name) = entry.get("name").and_then(Value::as_str)
                && secret_slot_exists(secrets_dir, &provider_env_slot(instance_id, var_name))
            {
                return true;
            }
        }
    }
    let prefix = format!(
        "provider-env-{}-",
        base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, instance_id.as_bytes())
    );
    fs::read_dir(secrets_dir).ok().is_some_and(|rd| {
        rd.flatten().any(|entry| {
            entry.file_name().to_str().is_some_and(|n| n.starts_with(&prefix) && n.ends_with(".bin"))
                && entry.metadata().is_ok_and(|m| m.len() > 0)
        })
    })
}

pub(super) fn has_any_provider_config_secret(secrets_dir: &Path, instance_id: &str, driver: &str) -> bool {
    for field in ["apiKey", "geminiApiKey", "googleApiKey", "serverPassword"] {
        if secret_slot_exists(secrets_dir, &provider_config_slot(instance_id, driver, field, None)) {
            return true;
        }
    }
    false
}

pub(super) fn resolve_instance_enabled(
    instance_id: &str,
    driver: &str,
    instance_cfg: Option<&Value>,
    project_enabled: bool,
) -> bool {
    if project_enabled {
        return true;
    }
    if let Some(cfg) = instance_cfg {
        if let Some(b) = cfg.get("enabled").and_then(Value::as_bool) {
            return b;
        }
        if let Some(b) = cfg.pointer("/config/enabled").and_then(Value::as_bool) {
            return b;
        }
        return true;
    }
    matches!(driver, "codex" | "claudeAgent") || instance_id == "codex" || instance_id == "claudeAgent"
}

pub(super) struct AuthProbe {
    pub installed: bool,
    pub auth_status: &'static str,
    pub runtime_paths: Option<Value>,
    pub uses_api_key: bool,
}

fn auth_state(installed: bool, authenticated: bool) -> &'static str {
    if authenticated {
        "authenticated"
    } else if installed {
        "unauthenticated"
    } else {
        "unknown"
    }
}

pub(super) fn probe_instance_auth(
    home_dir: &Path,
    instance_id: &str,
    driver: &str,
    instance_cfg: Option<&Value>,
    cache: Option<&Value>,
    driver_available: bool,
) -> AuthProbe {
    let state_dir = home_dir.join("userdata");
    let secrets_dir = state_dir.join("secrets");
    let cached_auth = cache
        .and_then(|c| c.pointer("/auth/status").or_else(|| c.pointer("/provider/auth/status")))
        .and_then(Value::as_str);
    let cached_installed = cache
        .and_then(|c| c.get("installed").or_else(|| c.pointer("/provider/installed")))
        .and_then(Value::as_bool);
    let has_env_secret = has_any_provider_env_secret(&secrets_dir, instance_id, instance_cfg);
    let has_cfg_secret = has_any_provider_config_secret(&secrets_dir, instance_id, driver);
    let uses_api_key = has_cfg_secret
        || instance_cfg
            .and_then(|c| c.pointer("/config/apiKey"))
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());

    match driver {
        "antigravity" => {
            let profile_dir = state_dir.join("providers").join("antigravity").join(sha256_hex(instance_id));
            let has_profile = dir_has_entries(&profile_dir.join("antigravity-acp"))
                || dir_has_entries(&profile_dir.join("config"))
                || dir_has_entries(&profile_dir);
            let tool_installed = dir_has_entries(&home_dir.join("tools").join("antigravity-acp"));
            let installed = cached_installed.unwrap_or(false) || tool_installed || has_profile || driver_available;
            let authenticated = has_profile || has_cfg_secret || has_env_secret || cached_auth == Some("authenticated");
            AuthProbe {
                installed,
                auth_status: auth_state(installed, authenticated),
                runtime_paths: Some(json!({"homePath": profile_dir.display().to_string(), "shadowHomePath": null})),
                uses_api_key,
            }
        }
        "codex" => probe_codex(home_dir, &state_dir, &secrets_dir, instance_id, instance_cfg, cached_installed, cached_auth, driver_available, has_env_secret, has_cfg_secret, uses_api_key),
        "claudeAgent" => probe_claude(instance_cfg, cached_installed, cached_auth, driver_available, has_env_secret, has_cfg_secret, uses_api_key),
        "acpRegistry" => probe_acp_registry(home_dir, instance_id, instance_cfg, cache, cached_installed, cached_auth, has_env_secret, has_cfg_secret, uses_api_key),
        _ => {
            let cursor_secret = driver == "cursor"
                && secret_slot_exists(&secrets_dir, &provider_auth_slot("cursor", instance_id));
            let installed = cached_installed.unwrap_or(false) || driver_available || cursor_secret || cache.is_some();
            let authenticated = cursor_secret || has_env_secret || has_cfg_secret || cached_auth == Some("authenticated");
            AuthProbe {
                installed,
                auth_status: if authenticated { "authenticated" } else { "unknown" },
                runtime_paths: None,
                uses_api_key,
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn probe_codex(
    home_dir: &Path,
    state_dir: &Path,
    secrets_dir: &Path,
    instance_id: &str,
    instance_cfg: Option<&Value>,
    cached_installed: Option<bool>,
    cached_auth: Option<&str>,
    driver_available: bool,
    has_env_secret: bool,
    has_cfg_secret: bool,
    uses_api_key: bool,
) -> AuthProbe {
    let shadow_dir = state_dir.join("providers").join("codex").join(instance_id).join("shadow");
    if instance_cfg.is_some_and(is_managed) {
        let installed = install::executable(home_dir).is_some();
        return AuthProbe {
            installed,
            auth_status: if has_managed_profile(&shadow_dir) { "authenticated" } else { "unauthenticated" },
            runtime_paths: Some(json!({"homePath": shadow_dir, "shadowHomePath": shadow_dir})),
            uses_api_key,
        };
    }
    let oauth_secret = secret_slot_exists(secrets_dir, &provider_auth_slot("codex-chatgpt", instance_id));
    let shadow_auth = shadow_dir.join("auth.json").is_file();
    let direct_home = user_home_dir().map(|h| h.join(".codex"));
    let direct_auth = instance_id == "codex"
        && direct_home.as_ref().is_some_and(|d| d.join("auth.json").is_file());
    let installed = cached_installed.unwrap_or(false)
        || driver_available
        || oauth_secret
        || shadow_dir.is_dir()
        || direct_home.as_ref().is_some_and(|d| d.is_dir());
    let authenticated = oauth_secret
        || shadow_auth
        || direct_auth
        || has_env_secret
        || has_cfg_secret
        || cached_auth == Some("authenticated");
    let runtime_paths = if instance_id == "codex" {
        direct_home.map(|h| json!({"homePath": h.display().to_string(), "shadowHomePath": null}))
    } else {
        Some(json!({"homePath": shadow_dir.display().to_string(), "shadowHomePath": shadow_dir.display().to_string()}))
    };
    AuthProbe {
        installed,
        auth_status: auth_state(installed, authenticated),
        runtime_paths,
        uses_api_key,
    }
}

fn probe_claude(
    instance_cfg: Option<&Value>,
    cached_installed: Option<bool>,
    cached_auth: Option<&str>,
    driver_available: bool,
    has_env_secret: bool,
    has_cfg_secret: bool,
    uses_api_key: bool,
) -> AuthProbe {
    let custom_home = instance_cfg
        .and_then(|c| c.pointer("/config/homePath"))
        .and_then(Value::as_str)
        .map(PathBuf::from);
    let claude_dir = custom_home.or_else(|| user_home_dir().map(|h| h.join(".claude")));
    let has_claude_files = claude_dir.as_ref().is_some_and(|d| {
        d.join(".credentials.json").is_file()
            || d.join("credentials.json").is_file()
            || d.join("settings.json").is_file()
            || dir_has_entries(d)
    });
    let installed = cached_installed.unwrap_or(false) || driver_available || has_claude_files;
    let authenticated = has_claude_files || has_env_secret || has_cfg_secret || cached_auth == Some("authenticated");
    AuthProbe {
        installed,
        auth_status: auth_state(installed, authenticated),
        runtime_paths: claude_dir.map(|d| json!({"homePath": d.display().to_string(), "shadowHomePath": null})),
        uses_api_key,
    }
}

#[allow(clippy::too_many_arguments)]
fn probe_acp_registry(
    home_dir: &Path,
    instance_id: &str,
    instance_cfg: Option<&Value>,
    cache: Option<&Value>,
    cached_installed: Option<bool>,
    cached_auth: Option<&str>,
    has_env_secret: bool,
    has_cfg_secret: bool,
    uses_api_key: bool,
) -> AuthProbe {
    let tool_name = instance_id.replace('_', "-");
    let tool_dir_present = dir_has_entries(&home_dir.join("tools").join(&tool_name))
        || dir_has_entries(&home_dir.join("tools").join(instance_id));
    let cmd_path_present = instance_cfg
        .and_then(|c| c.pointer("/config/commandPath"))
        .and_then(Value::as_str)
        .is_some_and(|p| Path::new(p).is_file());
    let installed = cached_installed.unwrap_or(false) || tool_dir_present || cmd_path_present || cache.is_some();
    let authenticated = has_env_secret || has_cfg_secret || cached_auth == Some("authenticated");
    AuthProbe {
        installed,
        auth_status: auth_state(installed, authenticated),
        runtime_paths: None,
        uses_api_key,
    }
}

pub(super) fn extract_cached_models(cache: Option<&Value>, fallback_slugs: &[String]) -> Vec<Value> {
    if let Some(arr) = cache
        .and_then(|c| c.get("models").or_else(|| c.pointer("/provider/models")))
        .and_then(Value::as_array)
        && !arr.is_empty()
    {
        return arr.clone();
    }
    fallback_slugs
        .iter()
        .filter(|m| !m.trim().is_empty())
        .map(|slug| json!({"slug": slug, "name": slug, "isCustom": false, "capabilities": null}))
        .collect()
}
