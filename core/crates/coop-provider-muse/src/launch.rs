//! @layer L2
//! @purpose Resolve the Muse CLI and build an isolated serve command.
//! @invariants Read-only never enables trust or disables the sandbox.
//! @public-surface MuseLaunchSpec, serve_args, resolve_executable

use crate::MuseProviderError;
use coop_primitives::RuntimeMode;
use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

pub const STARTUP_TIMEOUT: Duration = Duration::from_secs(20);
pub const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

pub fn serve_args(mode: RuntimeMode, read_only: bool, session_logging: bool) -> Vec<String> {
    let mut args = vec!["serve"];
    if read_only {
        args.extend(["--disable-shell", "--disable-write"]);
        if !session_logging {
            args.push("--no-session-log");
        }
    } else {
        args.push("--trust-workspace");
        if mode == RuntimeMode::FullAccess {
            args.push("--disable-sandbox");
        }
    }
    args.into_iter().map(String::from).collect()
}

fn executable(path: &Path) -> bool {
    let Ok(metadata) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    metadata.is_file()
}

pub fn resolve_executable(binary: &Path) -> Option<PathBuf> {
    let search = |path: PathBuf| {
        if cfg!(windows) && path.extension().is_none() {
            return ["exe", "com", "cmd", "bat"]
                .into_iter()
                .map(|ext| path.with_extension(ext))
                .find(|p| executable(p));
        }
        executable(&path).then_some(path)
    };
    if binary.components().count() > 1 {
        return search(binary.to_owned());
    }
    env::split_paths(&env::var_os("PATH")?).find_map(|dir| search(dir.join(binary)))
}

#[derive(Debug, Clone)]
pub struct MuseLaunchSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub startup_timeout: Duration,
    pub shutdown_timeout: Duration,
}

impl MuseLaunchSpec {
    pub fn new(
        binary: impl AsRef<Path>,
        mode: RuntimeMode,
        read_only: bool,
        session_logging: bool,
    ) -> Result<Self, MuseProviderError> {
        let binary = binary.as_ref();
        let path = resolve_executable(binary).unwrap_or_else(|| binary.to_owned());
        let mut spec = Self {
            program: path,
            args: Vec::new(),
            startup_timeout: STARTUP_TIMEOUT,
            shutdown_timeout: SHUTDOWN_TIMEOUT,
        };
        if cfg!(windows)
            && spec
                .program
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case("cmd") || s.eq_ignore_ascii_case("bat"))
        {
            spec.resolve_shim()?;
        }
        spec.args
            .extend(serve_args(mode, read_only, session_logging));
        Ok(spec)
    }

    pub fn command(&self) -> Command {
        let mut cmd = coop_process_guard::silent_command(&self.program);
        for (key, _) in env::vars_os() {
            if key.eq_ignore_ascii_case("META_API_KEY")
                || key.eq_ignore_ascii_case("MUSE_NO_AUTO_UPDATE")
            {
                cmd.env_remove(key);
            }
        }
        cmd.args(&self.args)
            .env_remove("META_API_KEY")
            .env("MUSE_NO_AUTO_UPDATE", "1");
        cmd
    }

    fn resolve_shim(&mut self) -> Result<(), MuseProviderError> {
        let dir = self
            .program
            .parent()
            .ok_or(MuseProviderError::InvalidState("no shim directory"))?;
        if let Ok(shim) = std::fs::read_to_string(&self.program) {
            for token in shim.split('"') {
                let Some(raw_target) = token
                    .strip_prefix("%dp0%")
                    .or_else(|| token.strip_prefix("%~dp0"))
                else {
                    continue;
                };
                let target = raw_target.trim_start_matches(['\\', '/']);
                let target_path = Path::new(target);
                if target.is_empty() || !target_path.is_relative() {
                    continue;
                }
                let path = dir.join(target_path);
                let lower = target.to_ascii_lowercase();
                if !path.is_file()
                    || path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.eq_ignore_ascii_case("node.exe"))
                {
                    continue;
                }
                if lower.ends_with(".exe") {
                    self.program = path;
                    return Ok(());
                }
                if [".js", ".mjs", ".cjs"]
                    .iter()
                    .any(|ext| lower.ends_with(ext))
                {
                    let node = dir.join("node.exe");
                    self.args.push(path.to_string_lossy().into_owned());
                    self.program = if node.is_file() {
                        node
                    } else {
                        PathBuf::from("node")
                    };
                    return Ok(());
                }
            }
        }
        let path = self
            .program
            .to_str()
            .ok_or(MuseProviderError::InvalidState("invalid shim path"))?;
        if path.chars().any(|c| c.is_control() || "%!\"".contains(c)) {
            return Err(MuseProviderError::InvalidState(
                "unsafe Windows launcher path",
            ));
        }
        self.args.extend(["/d".into(), "/c".into()]);
        if path.contains([' ', '\t']) {
            self.args.extend(["@".into(), path.into()]);
        } else {
            let mut escaped = String::new();
            for c in path.chars() {
                if "()&<>@^|".contains(c) {
                    escaped.push('^');
                }
                escaped.push(c);
            }
            self.args.push(escaped);
        }
        self.program = env::var_os("ComSpec")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                env::var_os("SystemRoot")
                    .map(|root| PathBuf::from(root).join("System32/cmd.exe"))
                    .unwrap_or_else(|| PathBuf::from("cmd.exe"))
            });
        Ok(())
    }
}
