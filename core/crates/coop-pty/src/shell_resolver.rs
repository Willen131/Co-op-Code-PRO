//! Ordered shell fallback resolution and terminal environment sanitization.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

/// PowerShell console UTF-8 encoding bootstrap (matches `Manager.ts:596`).
pub const POWERSHELL_UTF8_SETUP: &str =
    "[Console]::OutputEncoding = $OutputEncoding = [System.Text.UTF8Encoding]::new()";

/// Environment keys stripped before spawning a terminal (`Manager.ts:122`).
pub const TERMINAL_ENV_BLOCKLIST: &[&str] = &[
    "PORT",
    "ELECTRON_RENDERER_PORT",
    "ELECTRON_RUN_AS_NODE",
    "TMUX",
    "TMUX_PANE",
    "STY",
    "WINDOW",
    "ZELLIJ",
    "ZELLIJ_SESSION_NAME",
    "ZELLIJ_PANE_ID",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellPlatform {
    Windows,
    MacOs,
    Unix,
}

impl ShellPlatform {
    pub fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Unix
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellCandidate {
    pub shell: String,
    pub args: Vec<String>,
}

impl ShellCandidate {
    pub fn new(shell: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            shell: shell.into(),
            args,
        }
    }

    fn dedup_key(&self) -> String {
        if self.args.is_empty() {
            self.shell.clone()
        } else {
            format!("{} {}", self.shell, self.args.join(" "))
        }
    }
}

/// Returns `true` when `key` must be stripped from inherited terminal environments.
pub fn is_excluded_terminal_env_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    if upper.starts_with("COOP_CODE_") || upper.starts_with("VITE_") {
        return true;
    }
    TERMINAL_ENV_BLOCKLIST.contains(&upper.as_str())
}

/// Strips `COOP_CODE_*`, `VITE_*`, and `TERMINAL_ENV_BLOCKLIST` (case-insensitive).
pub fn sanitize_terminal_env<I, K, V>(base_env: I) -> BTreeMap<String, String>
where
    I: IntoIterator<Item = (K, V)>,
    K: Into<String>,
    V: Into<String>,
{
    let mut out = BTreeMap::new();
    for (key, value) in base_env {
        let key = key.into();
        if !is_excluded_terminal_env_key(&key) {
            out.insert(key, value.into());
        }
    }
    out
}

/// Resolves ordered shell fallback candidates for the current platform and environment.
pub fn resolve_shell_candidates(
    configured: Option<&str>,
    requested: Option<&str>,
) -> Vec<ShellCandidate> {
    let env: BTreeMap<String, String> = std::env::vars().collect();
    resolve_shell_candidates_for_platform(configured, requested, ShellPlatform::current(), &env)
}

/// Resolves ordered shell fallback candidates for an explicit platform and env snapshot.
pub fn resolve_shell_candidates_for_platform(
    configured: Option<&str>,
    requested: Option<&str>,
    platform: ShellPlatform,
    env: &BTreeMap<String, String>,
) -> Vec<ShellCandidate> {
    let mut raw: Vec<Option<ShellCandidate>> = Vec::new();
    let configured_cmd = configured.map(str::trim).filter(|s| !s.is_empty());
    let requested_cmd = requested.and_then(|s| normalize_shell_command(s, platform));

    raw.push(configured_cmd.and_then(|c| candidate_from_command(c, platform)));
    raw.push(requested_cmd.as_deref().and_then(|c| candidate_from_command(c, platform)));

    if platform == ShellPlatform::Windows {
        let win_ps = windows_powershell_path(env);
        let comspec = env_get_ci(env, "ComSpec");
        let win_cmd = windows_cmd_path(env);
        for cmd in [
            Some("pwsh.exe"),
            Some(win_ps.as_str()),
            Some("powershell.exe"),
            comspec,
            Some(win_cmd.as_str()),
            Some("cmd.exe"),
        ] {
            raw.push(cmd.and_then(|c| candidate_from_command(c, platform)));
        }
    } else {
        let env_shell = env_get_ci(env, "SHELL").and_then(|s| normalize_shell_command(s, platform));
        raw.push(env_shell.as_deref().and_then(|c| candidate_from_command(c, platform)));
        for cmd in ["/bin/zsh", "/bin/bash", "/bin/sh", "zsh", "bash", "sh"] {
            raw.push(candidate_from_command(cmd, platform));
        }
    }

    unique_candidates(raw)
}

fn normalize_shell_command(value: &str, platform: ShellPlatform) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    if platform == ShellPlatform::Windows {
        return Some(trimmed.to_string());
    }
    if let Some(rest) = trimmed.strip_prefix('"').or_else(|| trimmed.strip_prefix('\'')) {
        let quote = trimmed.chars().next()?;
        if let Some(end) = rest.find(quote) {
            let inner = &rest[..end];
            return if inner.is_empty() { None } else { Some(inner.to_string()) };
        }
    }
    if trimmed.starts_with('/') && trimmed.chars().any(char::is_whitespace) {
        if Path::new(trimmed).is_file() {
            return Some(trimmed.to_string());
        }
        for (idx, ch) in trimmed.char_indices().rev() {
            if ch.is_whitespace() {
                let candidate = trimmed[..idx].trim_end();
                if !candidate.is_empty() && Path::new(candidate).is_file() {
                    return Some(candidate.to_string());
                }
            }
        }
    }
    let first = trimmed.split(" -").next().unwrap_or(trimmed);
    let cleaned = first.trim_matches(|c| c == '"' || c == '\'').trim();
    if cleaned.is_empty() { None } else { Some(cleaned.to_string()) }
}

fn candidate_from_command(command: &str, platform: ShellPlatform) -> Option<ShellCandidate> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }
    let name = basename_for_platform(trimmed, platform).to_ascii_lowercase();
    let args = if platform == ShellPlatform::Windows
        && (name == "pwsh.exe" || name == "powershell.exe")
    {
        vec![
            "-NoLogo".to_string(),
            "-NoExit".to_string(),
            "-Command".to_string(),
            POWERSHELL_UTF8_SETUP.to_string(),
        ]
    } else if platform == ShellPlatform::Windows && (name == "bash.exe" || name == "bash") {
        vec!["--login".to_string(), "-i".to_string()]
    } else if platform != ShellPlatform::Windows && name == "zsh" {
        vec!["-o".to_string(), "nopromptsp".to_string()]
    } else if platform == ShellPlatform::MacOs && name == "bash" {
        vec!["-l".to_string()]
    } else if platform == ShellPlatform::Unix && name == "bash" {
        vec!["--login".to_string(), "-i".to_string()]
    } else {
        Vec::new()
    };
    Some(ShellCandidate::new(trimmed, args))
}

fn basename_for_platform(command: &str, platform: ShellPlatform) -> &str {
    let sep = if platform == ShellPlatform::Windows { ['\\', '/'] } else { ['/', '/'] };
    command
        .rsplit(|c| c == sep[0] || c == sep[1])
        .find(|part| !part.is_empty())
        .unwrap_or(command)
}

fn env_get_ci<'a>(env: &'a BTreeMap<String, String>, target: &str) -> Option<&'a str> {
    env.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(target))
        .map(|(_, v)| v.as_str())
        .filter(|v| !v.trim().is_empty())
}

fn windows_system_root(env: &BTreeMap<String, String>) -> String {
    env_get_ci(env, "SystemRoot")
        .or_else(|| env_get_ci(env, "windir"))
        .unwrap_or("C:\\Windows")
        .trim_end_matches(['\\', '/'])
        .to_string()
}

fn windows_powershell_path(env: &BTreeMap<String, String>) -> String {
    format!("{}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe", windows_system_root(env))
}

fn windows_cmd_path(env: &BTreeMap<String, String>) -> String {
    format!("{}\\System32\\cmd.exe", windows_system_root(env))
}

fn unique_candidates(candidates: Vec<Option<ShellCandidate>>) -> Vec<ShellCandidate> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for candidate in candidates.into_iter().flatten() {
        let key = candidate.dedup_key();
        if seen.insert(key) {
            out.push(candidate);
        }
    }
    out
}
