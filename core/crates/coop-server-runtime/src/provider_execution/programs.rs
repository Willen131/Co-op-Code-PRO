//! Resolve trusted host configuration once, before accepting provider work.
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use std::{
    collections::HashMap,
    env,
    path::{Path, PathBuf},
};

#[derive(Clone)]
pub struct Program {
    pub driver: &'static str,
    pub path: PathBuf,
    pub args: Vec<String>,
    pub auth_method: Option<String>,
    pub environment: Vec<(String, String)>,
}

#[derive(Debug, Clone, Default)]
pub struct ProgramMeta {
    pub home_path: Option<PathBuf>,
    pub shadow_home_path: Option<PathBuf>,
    pub server_url: Option<String>,
    pub api_endpoint: Option<String>,
    pub setup_mode: Option<String>,
}

pub type Programs = HashMap<String, Program>;

fn user_home() -> Option<PathBuf> {
    env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

fn expand_home_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    if let Some(rel) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        return Some(user_home()?.join(rel));
    }
    let path = PathBuf::from(trimmed);
    path.is_absolute().then_some(path)
}

fn resolve_candidate(path: PathBuf) -> Option<PathBuf> {
    if cfg!(windows) {
        if path.extension().is_none() {
            for ext in ["exe", "cmd", "bat"] {
                let mut candidate = path.clone();
                candidate.set_extension(ext);
                if candidate.is_absolute() && candidate.is_file() {
                    return Some(candidate);
                }
            }
            return None;
        }
        let valid_ext = path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
            e.eq_ignore_ascii_case("exe")
                || e.eq_ignore_ascii_case("cmd")
                || e.eq_ignore_ascii_case("bat")
        });
        return (valid_ext && path.is_absolute() && path.is_file()).then_some(path);
    }
    (path.is_absolute() && path.is_file()).then_some(path)
}

fn resolve(name: &str) -> Option<PathBuf> {
    let path = PathBuf::from(name);
    if path.is_absolute() {
        return resolve_candidate(path);
    }
    let home = user_home();
    if let Some(rel) = name.strip_prefix("~/") {
        return resolve_candidate(home?.join(rel));
    }
    if name.is_empty() || name.contains(['/', '\\']) || name == "." || name == ".." {
        return None;
    }
    let mut dirs: Vec<_> = env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .filter(|p| p.is_absolute())
        .collect();
    if let Some(home) = home {
        dirs.extend(
            [
                ".local/bin",
                ".cargo/bin",
                ".opencode/bin",
                ".cursor/bin",
                "AppData/Local/agy/bin",
            ]
            .map(|s| home.join(s)),
        );
    }
    for dir in dirs {
        if let Some(path) = resolve_candidate(dir.join(name)) {
            return Some(path);
        }
        if cfg!(windows) && name == "opencode"
            && let Some(path) = resolve_candidate(dir.join("node_modules/@opencode/cli/bin/opencode.exe"))
        {
            return Some(path);
        }
        if cfg!(all(windows, target_arch = "x86_64")) && name == "codex" {
            let vendor = dir.join("node_modules/@openai/codex/node_modules/@openai/codex-win32-x64/vendor/x86_64-pc-windows-msvc");
            if let Some(path) = resolve_candidate(vendor.join("bin/codex.exe"))
                .or_else(|| resolve_candidate(vendor.join("codex/codex.exe")))
            {
                return Some(path);
            }
        }
    }
    None
}

fn launch_args(value: &Value) -> Option<Vec<String>> {
    if value.is_null() {
        return Some(Vec::new());
    }
    if let Some(args) = value.as_array() {
        return args
            .iter()
            .map(|v| v.as_str().filter(|v| !v.contains('\0')).map(str::to_owned))
            .collect();
    }
    let mut args = vec![];
    let mut arg = String::new();
    let mut quote = None;
    let mut started = false;
    let mut chars = value.as_str()?.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\0' {
            return None;
        }
        if quote.is_none() && ch.is_whitespace() {
            if started {
                args.push(std::mem::take(&mut arg));
                started = false;
            }
            continue;
        }
        started = true;
        if quote == Some(ch) {
            quote = None;
        } else if quote.is_none() && matches!(ch, '\'' | '"') {
            quote = Some(ch);
        } else if ch == '\\' && quote != Some('\'') && chars.peek() == Some(&'"') {
            arg.push(chars.next()?);
        } else {
            arg.push(ch);
        }
    }
    if started {
        args.push(arg);
    }
    quote.is_none().then_some(args)
}

fn secret_env_slot(instance_id: &str, var_name: &str) -> String {
    format!(
        "provider-env-{}-{}",
        URL_SAFE_NO_PAD.encode(instance_id.as_bytes()),
        URL_SAFE_NO_PAD.encode(var_name.as_bytes()),
    )
}

fn instance_hash_hex(id: &str) -> String {
    let digest = Sha256::digest(id.as_bytes());
    let mut out = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn instance_environment(
    id: &str,
    cfg: &Value,
    secrets: Option<&crate::ServerSecretStore>,
) -> Option<Vec<(String, String)>> {
    let mut env = Vec::new();
    if cfg["environment"].is_null() {
        return Some(env);
    }
    for entry in cfg["environment"].as_array()? {
        let name = entry["name"].as_str()?;
        let upper = name.to_ascii_uppercase();
        if !entry["secret"].is_null()
            || name.is_empty()
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || upper.starts_with("COOP_")
            || upper.starts_with("LD_")
            || upper.starts_with("DYLD_")
            || matches!(
                upper.as_str(),
                "PATH"
                    | "PATHEXT"
                    | "SYSTEMROOT"
                    | "WINDIR"
                    | "COMSPEC"
                    | "NODE_OPTIONS"
                    | "NODE_PATH"
                    | "PYTHONPATH"
                    | "BASH_ENV"
                    | "ENV"
                    | "OPENCODE_SERVER_PASSWORD"
                    | "OPENCODE_PASSWORD"
                    | "OPENCODE_CONFIG_CONTENT"
            )
        {
            return None;
        }
        let raw_value = entry["value"].as_str().unwrap_or_default();
        let needs_secret = entry["valueRedacted"] == true
            || (entry["sensitive"] == true && raw_value.is_empty());
        let value = if needs_secret {
            let store = secrets?;
            let slot = secret_env_slot(id, name);
            let bytes = store.get(&slot).ok()??;
            let text = std::str::from_utf8(bytes.expose_secret()).ok()?;
            if text.is_empty() || text.contains('\0') {
                return None;
            }
            text.to_owned()
        } else {
            if entry["value"].as_str().is_none() || raw_value.contains('\0') {
                return None;
            }
            raw_value.to_owned()
        };
        env.push((name.to_owned(), value));
    }
    Some(env)
}

pub fn discover(settings: &Value) -> Programs {
    discover_with_meta(settings, None, None).0
}

pub fn discover_with_secrets(
    settings: &Value,
    secrets: Option<&crate::ServerSecretStore>,
) -> Programs {
    discover_with_meta(settings, secrets, None).0
}

pub fn discover_with_meta(
    settings: &Value,
    secrets: Option<&crate::ServerSecretStore>,
    home_dir: Option<&Path>,
) -> (Programs, HashMap<String, ProgramMeta>) {
    let mut result = Programs::new();
    let mut meta_map = HashMap::new();
    let drivers = crate::built_in_provider_drivers();
    for driver in &drivers {
        let kind = driver.metadata().driver_kind;
        let mut add = |id: &str, cfg: &Value| {
            if cfg["enabled"] == false
                || cfg["config"]["enabled"] == false
                || cfg["driver"].as_str().is_some_and(|v| v != kind)
            {
                return;
            }
            let config = &cfg["config"];
            if id != kind && drivers.iter().any(|d| d.metadata().driver_kind == id) {
                return;
            }
            let setup_mode = config["setupMode"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let server_url = (kind == "opencode")
                .then(|| config["serverUrl"].as_str().map(str::trim).filter(|s| !s.is_empty()))
                .flatten()
                .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
                .map(str::to_owned);
            let api_endpoint = (kind == "cursor")
                .then(|| config["apiEndpoint"].as_str().map(str::trim).filter(|s| !s.is_empty()))
                .flatten()
                .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
                .map(str::to_owned);
            let default = match kind {
                "claudeAgent" => "claude",
                "antigravity" => "agy",
                "kiro" => "kiro-cli",
                "cursor" => "agent",
                "acpRegistry" => "",
                name => name,
            };
            let key = if kind == "acpRegistry" { "commandPath" } else { "binaryPath" };
            let explicit_name = config[key]
                .as_str()
                .map(str::trim)
                .filter(|v| !v.is_empty());
            let path = if setup_mode.as_deref() == Some("managed") {
                let managed = home_dir.and_then(|dir| {
                    let base = dir.join("userdata").join("providers").join(kind);
                    resolve_candidate(base.join("bin").join(default))
                        .or_else(|| resolve_candidate(base.join(default)))
                });
                match managed.or_else(|| explicit_name.and_then(resolve)) {
                    Some(p) => p,
                    None => return,
                }
            } else if let Some(url_path) = server_url
                .as_ref()
                .filter(|_| explicit_name.is_none())
                .and_then(|_| resolve(default).or_else(|| Some(PathBuf::from(default))))
            {
                url_path
            } else {
                match resolve(explicit_name.unwrap_or(default)) {
                    Some(p) => p,
                    None => return,
                }
            };
            let args = match kind {
                "acpRegistry"
                    if config["commandArgs"].is_null() || config["commandArgs"].is_array() =>
                {
                    launch_args(&config["commandArgs"])
                }
                "acpRegistry" => None,
                "pi" => launch_args(&config["launchArgs"]),
                _ => Some(vec![]),
            };
            let Some(args) = args else { return };
            let Some(mut environment) = instance_environment(id, cfg, secrets) else {
                return;
            };
            let mut home_path = config["homePath"]
                .as_str()
                .and_then(expand_home_path);
            let mut shadow_home_path = None;
            if kind == "codex" {
                if let Some(hp) = &home_path
                    && !environment.iter().any(|(k, _)| k.eq_ignore_ascii_case("CODEX_HOME"))
                {
                    environment.push(("CODEX_HOME".into(), hp.to_string_lossy().into_owned()));
                }
                if let Some(dir) = home_dir
                    && (id != "codex" || home_path.is_some())
                {
                    shadow_home_path = Some(
                        dir.join("userdata")
                            .join("providers")
                            .join("codex-shadow")
                            .join(instance_hash_hex(id)),
                    );
                }
            } else if kind == "claudeAgent" {
                if let Some(hp) = &home_path
                    && !environment.iter().any(|(k, _)| k.eq_ignore_ascii_case("CLAUDE_CONFIG_DIR"))
                {
                    environment.push(("CLAUDE_CONFIG_DIR".into(), hp.to_string_lossy().into_owned()));
                }
            } else if kind == "antigravity" && home_path.is_none()
                && let Some(dir) = home_dir
                && id != "antigravity"
            {
                home_path = Some(
                    dir.join("userdata")
                        .join("providers")
                        .join("antigravity")
                        .join(instance_hash_hex(id)),
                );
            }
            if let Some(ep) = &api_endpoint
                && !environment.iter().any(|(k, _)| k.eq_ignore_ascii_case("CURSOR_API_ENDPOINT"))
            {
                environment.push(("CURSOR_API_ENDPOINT".into(), ep.clone()));
            }
            let auth_method = config["authMethodId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            meta_map.insert(
                id.to_owned(),
                ProgramMeta {
                    home_path,
                    shadow_home_path,
                    server_url,
                    api_endpoint,
                    setup_mode,
                },
            );
            result.insert(
                id.to_owned(),
                Program {
                    driver: kind,
                    path,
                    args,
                    auth_method,
                    environment,
                },
            );
        };
        let entries = &settings["providerInstances"];
        add(kind, &entries[kind]);
        for (id, cfg) in entries.as_object().into_iter().flatten() {
            if id != kind && cfg["driver"] == kind {
                add(id, cfg);
            }
        }
    }
    (result, meta_map)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn disabled_managed_and_relative_programs_do_not_fall_back_to_path() {
        let settings = json!({"providerInstances":{"codex":{"enabled":false},"claudeAgent":{"config":{"setupMode":"managed"}},
        "review":{"driver":"codex","config":{"binaryPath":std::env::current_exe().ok()}},
        "writer":{"driver":"claudeAgent","config":{"binaryPath":std::env::current_exe().ok()}},
        "kiro":{"config":{"binaryPath":"./kiro-cli"}},"other":{"driver":"acpRegistry","config":{"commandPath":std::env::current_exe().ok(),"commandArgs":["acp"]}}}});
        let found = discover(&settings);
        assert!(
            !found.contains_key("codex")
                && !found.contains_key("claudeAgent")
                && !found.contains_key("kiro")
        );
        assert_eq!(found["other"].args, ["acp"]);
        assert_eq!(found["review"].driver,"codex");
        assert_eq!(found["writer"].driver,"claudeAgent");
    }
}
