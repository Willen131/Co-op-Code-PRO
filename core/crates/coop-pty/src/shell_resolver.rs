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
    // Windows can inherit per-drive working directories such as "=C:" from cmd.
    // Keep these out of the child block. Explicit overrides still go through validation.
    if key.is_empty() || key.contains('=') {
        return true;
    }
    let upper = key.to_ascii_uppercase();
    if upper.starts_with("COOP_CODE_") || upper.starts_with("VITE_") {
        return true;
    }
    TERMINAL_ENV_BLOCKLIST.contains(&upper.as_str())
}

/// Strips invalid names, `COOP_CODE_*`, `VITE_*`, and `TERMINAL_ENV_BLOCKLIST` (case-insensitive).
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

fn inherited_environment() -> impl Iterator<Item = (String, String)> {
    std::env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
}

pub(crate) fn terminal_environment(overrides: &[(String, String)]) -> BTreeMap<String, String> {
    let mut env = sanitize_terminal_env(inherited_environment());
    // Preserve spelling for tools such as Git Bash that expose a case-sensitive
    // environment, while replacing Windows variables case-insensitively.
    #[cfg(windows)]
    let mut names: BTreeMap<_, _> = env.keys().map(|k| (k.to_uppercase(), k.clone())).collect();
    let mut set = |key: &str, value: &str, replace: bool| {
        #[cfg(windows)]
        let key = names
            .entry(key.to_uppercase())
            .or_insert_with(|| key.to_owned())
            .as_str();
        if replace || !env.contains_key(key) {
            env.insert(key.to_owned(), value.to_owned());
        }
    };
    set("TERM", "xterm-256color", false);
    set("COLORTERM", "truecolor", false);
    set("TERM_PROGRAM", "coop", true);
    for (key, value) in overrides {
        #[cfg(windows)]
        if key.eq_ignore_ascii_case("SystemRoot") || key.eq_ignore_ascii_case("windir") {
            continue;
        }
        set(key, value, true);
    }
    // Strip implicit working-directory searches from the child's PATH too.
    env.retain(|key, value| {
        if key != "PATH" && !(cfg!(windows) && key.eq_ignore_ascii_case("PATH")) {
            return true;
        }
        let dirs = std::env::split_paths(value).filter(|dir| dir.is_absolute());
        let Ok(absolute) = std::env::join_paths(dirs) else {
            return false;
        };
        *value = absolute.to_string_lossy().into_owned();
        !value.is_empty()
    });
    env
}

/// Resolves ordered shell fallback candidates for the current platform and environment.
pub fn resolve_shell_candidates(
    configured: Option<&str>,
    requested: Option<&str>,
) -> Vec<ShellCandidate> {
    let env = inherited_environment().collect();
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
    raw.push(
        requested_cmd
            .as_deref()
            .and_then(|c| candidate_from_command(c, platform)),
    );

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
        raw.push(
            env_shell
                .as_deref()
                .and_then(|c| candidate_from_command(c, platform)),
        );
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
    if let Some(rest) = trimmed
        .strip_prefix('"')
        .or_else(|| trimmed.strip_prefix('\''))
    {
        let quote = trimmed.chars().next()?;
        if let Some(end) = rest.find(quote) {
            let inner = &rest[..end];
            return if inner.is_empty() {
                None
            } else {
                Some(inner.to_string())
            };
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
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned.to_string())
    }
}

fn candidate_from_command(command: &str, platform: ShellPlatform) -> Option<ShellCandidate> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }
    let trimmed = if platform == ShellPlatform::Windows {
        trimmed
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(trimmed)
    } else {
        trimmed
    };
    let name = basename_for_platform(trimmed, platform).to_ascii_lowercase();
    let args = if platform == ShellPlatform::Windows
        && matches!(
            name.as_str(),
            "pwsh.exe" | "powershell.exe" | "pwsh" | "powershell"
        ) {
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
    let sep = if platform == ShellPlatform::Windows {
        ['\\', '/']
    } else {
        ['/', '/']
    };
    command
        .rsplit(|c| c == sep[0] || c == sep[1])
        .find(|part| !part.is_empty())
        .unwrap_or(command)
}

pub(crate) fn env_get_ci<'a>(env: &'a BTreeMap<String, String>, target: &str) -> Option<&'a str> {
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
    format!(
        "{}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe",
        windows_system_root(env)
    )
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

/// Resolve before CreateProcessW so neither an unquoted prefix nor an implicit search
/// in the server working directory can choose a different program.
#[cfg(windows)]
pub(crate) fn windows_executable(
    shell: &str,
    cwd: &Path,
    env: &BTreeMap<String, String>,
) -> std::io::Result<std::path::PathBuf> {
    let exe = Path::new(shell);
    let extensions: Vec<_> = env_get_ci(env, "PATHEXT")
        .unwrap_or(".COM;.EXE;.BAT;.CMD")
        .split(';')
        .map(str::trim)
        .filter(|ext| {
            ext.strip_prefix('.')
                .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()))
        })
        .collect();
    let explicit = exe
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|suffix| {
            extensions
                .iter()
                .any(|ext| ext[1..].eq_ignore_ascii_case(suffix))
                || suffix.eq_ignore_ascii_case("exe")
                || suffix.eq_ignore_ascii_case("com")
        });
    let lookup = |path: std::path::PathBuf| {
        if path.is_file() {
            return Some(path);
        }
        if explicit {
            return None;
        }
        extensions.iter().find_map(|ext| {
            // Append rather than replace: e.g. shell.v2 -> shell.v2.exe.
            let mut file = path.as_os_str().to_owned();
            file.push(ext);
            let candidate = std::path::PathBuf::from(file);
            candidate.is_file().then_some(candidate)
        })
    };

    let resolved = if exe.components().count() > 1 {
        lookup(cwd.join(exe))
    } else {
        std::env::split_paths(env_get_ci(env, "PATH").unwrap_or_default())
            .filter(|dir| dir.is_absolute())
            .find_map(|dir| lookup(dir.join(exe)))
    };
    resolved.ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("shell not found: {shell}"),
        )
    })
}

#[cfg(windows)]
pub(crate) fn uses_msys_runtime(executable: &Path) -> bool {
    let Some(bin) = executable.parent() else {
        return false;
    };
    // Git for Windows also ships a bin\bash.exe launcher for usr\bin\bash.exe.
    bin.join("msys-2.0.dll").is_file()
        || bin.join(r"usr\bin\msys-2.0.dll").is_file()
        || bin
            .parent()
            .is_some_and(|root| root.join(r"usr\bin\msys-2.0.dll").is_file())
}
