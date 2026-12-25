use std::io::Read;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::Semaphore;

use crate::error::VcsError;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
pub(crate) const SYNC_TIMEOUT_MS: u64 = 5_000;
const SYNC_MAX_OUTPUT_BYTES: usize = 64 * 1024;
const SYNC_POLL_INTERVAL: Duration = Duration::from_millis(10);

pub(crate) const STRIPPED_GIT_ENV_VARS: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_QUARANTINE_PATH",
];

pub(crate) const DEFAULT_TIMEOUT_MS: u64 = 30_000;
pub(crate) const DEFAULT_MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
pub(crate) const DEFAULT_CONCURRENCY: usize = 8;

#[derive(Debug, Clone)]
pub(crate) struct GitOutput {
    pub(crate) code: Option<i32>,
    pub(crate) stdout: Vec<u8>,
    pub(crate) stderr: Vec<u8>,
}

impl GitOutput {
    pub(crate) fn stdout_str(&self, context: &str) -> Result<&str, VcsError> {
        std::str::from_utf8(&self.stdout).map_err(|_| VcsError::InvalidUtf8 {
            context: context.to_string(),
        })
    }

    pub(crate) fn stderr_lossy(&self) -> String {
        String::from_utf8_lossy(&self.stderr).trim().to_string()
    }
}

#[derive(Clone, Debug)]
pub(crate) struct GitRunner {
    semaphore: Arc<Semaphore>,
    timeout: Duration,
    max_output_bytes: usize,
}

impl Default for GitRunner {
    fn default() -> Self {
        Self::new(DEFAULT_CONCURRENCY, DEFAULT_TIMEOUT_MS, DEFAULT_MAX_OUTPUT_BYTES)
    }
}

impl GitRunner {
    pub(crate) fn new(concurrency: usize, timeout_ms: u64, max_output_bytes: usize) -> Self {
        Self {
            semaphore: Arc::new(Semaphore::new(concurrency.max(1))),
            timeout: Duration::from_millis(timeout_ms),
            max_output_bytes,
        }
    }

    pub(crate) fn apply_sanitized_env_tokio(cmd: &mut Command, extra_env: &[(&str, String)]) {
        for key in STRIPPED_GIT_ENV_VARS {
            cmd.env_remove(key);
        }
        for (key, value) in extra_env {
            cmd.env(key, value);
        }
    }

    pub(crate) fn apply_sanitized_env_std(cmd: &mut std::process::Command) {
        for key in STRIPPED_GIT_ENV_VARS {
            cmd.env_remove(key);
        }
    }

    pub(crate) async fn run_git(
        &self,
        cwd: &Path,
        args: &[String],
        extra_env: &[(&str, String)],
        allow_nonzero: bool,
    ) -> Result<GitOutput, VcsError> {
        let _permit = self
            .semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| VcsError::CheckpointFailed {
                reason: "vcs semaphore closed".to_string(),
            })?;
        let command_label = format!("git {}", args.join(" "));
        let mut cmd = Command::new("git");
        cmd.arg("-C").arg(cwd);
        cmd.args(["-c", "core.fsmonitor=false", "-c", "protocol.ext.allow=never"]);
        cmd.args(["-c", "safe.bareRepository=explicit"]);
        #[cfg(windows)]
        cmd.args(["-c", "core.longpaths=true"]);
        cmd.args(args);
        cmd.stdin(Stdio::null());
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());
        cmd.kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);
        Self::apply_sanitized_env_tokio(&mut cmd, extra_env);

        let mut child = cmd.spawn().map_err(|e| VcsError::io("git", e))?;
        let max_bytes = self.max_output_bytes;
        let timeout = self.timeout;
        let label = command_label.clone();

        let result = tokio::time::timeout(timeout, async {
            read_child_output(&mut child, &label, max_bytes).await
        })
        .await;

        let output = match result {
            Ok(inner) => inner?,
            Err(_) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(VcsError::GitTimeout {
                    command: command_label,
                    timeout_ms: timeout.as_millis() as u64,
                });
            }
        };

        if !allow_nonzero && output.code != Some(0) {
            return Err(VcsError::GitCommandFailed {
                command: command_label,
                code: output.code,
                stderr: output.stderr_lossy(),
            });
        }
        Ok(output)
    }

    pub(crate) async fn is_git_repository(&self, cwd: &Path) -> Result<bool, VcsError> {
        let args = vec!["rev-parse".to_string(), "--is-inside-work-tree".to_string()];
        let out = self.run_git(cwd, &args, &[], true).await?;
        Ok(out.code == Some(0) && out.stdout_str("is-inside-work-tree")?.trim() == "true")
    }

    pub(crate) async fn rev_parse_opt(
        &self,
        cwd: &Path,
        rev: &str,
        extra_env: &[(&str, String)],
    ) -> Result<Option<String>, VcsError> {
        let args = vec![
            "rev-parse".to_string(),
            "--verify".to_string(),
            "--quiet".to_string(),
            rev.to_string(),
        ];
        let out = self.run_git(cwd, &args, extra_env, true).await?;
        if out.code == Some(0) {
            let text = out.stdout_str("rev-parse")?.trim().to_string();
            return Ok(if text.is_empty() { None } else { Some(text) });
        }
        let stderr = out.stderr_lossy();
        if out.code == Some(1) && !stderr.contains("error:") && !stderr.contains("fatal:") {
            return Ok(None);
        }
        if out.code == Some(128) && stderr.is_empty() {
            return Ok(None);
        }
        Err(VcsError::GitCommandFailed {
            command: format!("git rev-parse --verify --quiet {rev}"),
            code: out.code,
            stderr,
        })
    }
}

async fn read_bounded<R: tokio::io::AsyncRead + Unpin>(
    reader: Option<R>,
    max_bytes: usize,
    command: &str,
) -> Result<Vec<u8>, VcsError> {
    let Some(mut reader) = reader else {
        return Ok(Vec::new());
    };
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = reader.read(&mut chunk).await.map_err(|e| VcsError::io(command, e))?;
        if n == 0 {
            break;
        }
        if buf.len().saturating_add(n) > max_bytes {
            return Err(VcsError::OutputLimitExceeded {
                command: command.to_string(),
                max_bytes,
            });
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(buf)
}

async fn read_child_output(
    child: &mut tokio::process::Child,
    command: &str,
    max_bytes: usize,
) -> Result<GitOutput, VcsError> {
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let (stdout_res, stderr_res) = tokio::join!(
        read_bounded(stdout_pipe, max_bytes, command),
        read_bounded(stderr_pipe, max_bytes, command),
    );
    let stdout = match stdout_res {
        Ok(b) => b,
        Err(e) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(e);
        }
    };
    let stderr = match stderr_res {
        Ok(b) => b,
        Err(e) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(e);
        }
    };
    let status = child.wait().await.map_err(|e| VcsError::io(command, e))?;
    Ok(GitOutput {
        code: status.code(),
        stdout,
        stderr,
    })
}

enum ReadSyncError {
    Io(std::io::Error),
    LimitExceeded,
}

fn read_bounded_sync<R: Read>(mut reader: R, max_bytes: usize) -> Result<Vec<u8>, ReadSyncError> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = reader.read(&mut chunk).map_err(ReadSyncError::Io)?;
        if n == 0 {
            break;
        }
        if buf.len().saturating_add(n) > max_bytes {
            return Err(ReadSyncError::LimitExceeded);
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(buf)
}

fn spawn_pipe_reader<R: Read + Send + 'static>(
    pipe: Option<R>,
    max_bytes: usize,
) -> std::thread::JoinHandle<Result<Vec<u8>, ReadSyncError>> {
    std::thread::spawn(move || match pipe {
        Some(reader) => read_bounded_sync(reader, max_bytes),
        None => Ok(Vec::new()),
    })
}

fn run_cmd_sync_with_timeout(
    program: &str,
    cwd: &Path,
    args: &[&str],
    timeout: Duration,
    max_bytes: usize,
    sanitize_git_env: bool,
) -> Result<GitOutput, VcsError> {
    let command_label = format!("{program} {}", args.join(" "));
    let mut cmd = std::process::Command::new(program);
    if sanitize_git_env {
        cmd.arg("-C").arg(cwd);
        cmd.args(["-c", "core.fsmonitor=false", "-c", "protocol.ext.allow=never"]);
        cmd.args(["-c", "safe.bareRepository=explicit"]);
        #[cfg(windows)]
        cmd.args(["-c", "core.longpaths=true"]);
        GitRunner::apply_sanitized_env_std(&mut cmd);
    } else {
        cmd.current_dir(cwd);
    }
    cmd.args(args);
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| VcsError::io(program, e))?;
    let stdout_handle = spawn_pipe_reader(child.stdout.take(), max_bytes);
    let stderr_handle = spawn_pipe_reader(child.stderr.take(), max_bytes);
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    if let Err(_err) = child.kill() {
                        // Process may have exited concurrently with timeout check.
                    }
                    let _ = child.wait();
                    return Err(VcsError::GitTimeout {
                        command: command_label,
                        timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
                    });
                }
                std::thread::sleep(remaining.min(SYNC_POLL_INTERVAL));
            }
            Err(e) => {
                if let Err(_err) = child.kill() {
                    // Best-effort cleanup after try_wait error.
                }
                let _ = child.wait();
                return Err(VcsError::io(&command_label, e));
            }
        }
    };
    let stdout = collect_pipe(stdout_handle, &command_label, max_bytes)?;
    let stderr = collect_pipe(stderr_handle, &command_label, max_bytes)?;
    Ok(GitOutput {
        code: status.code(),
        stdout,
        stderr,
    })
}

fn collect_pipe(
    handle: std::thread::JoinHandle<Result<Vec<u8>, ReadSyncError>>,
    command: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, VcsError> {
    match handle.join() {
        Ok(Ok(bytes)) => Ok(bytes),
        Ok(Err(ReadSyncError::Io(e))) => Err(VcsError::io(command, e)),
        Ok(Err(ReadSyncError::LimitExceeded)) => Err(VcsError::OutputLimitExceeded {
            command: command.to_string(),
            max_bytes,
        }),
        Err(_) => Err(VcsError::CheckpointFailed {
            reason: format!("pipe reader thread panicked for `{command}`"),
        }),
    }
}

pub(crate) fn run_git_sync_rev_parse(cwd: &Path, rev: &str) -> Result<Option<String>, VcsError> {
    let args = ["rev-parse", "--verify", "--quiet", rev];
    let out = run_cmd_sync_with_timeout(
        "git",
        cwd,
        &args,
        Duration::from_millis(SYNC_TIMEOUT_MS),
        SYNC_MAX_OUTPUT_BYTES,
        true,
    )?;
    if out.code == Some(0) {
        let s = out.stdout_str("git rev-parse")?.trim().to_string();
        return Ok(if s.is_empty() { None } else { Some(s) });
    }
    let stderr = out.stderr_lossy();
    if out.code == Some(1) && !stderr.contains("error:") && !stderr.contains("fatal:") {
        return Ok(None);
    }
    Ok(None)
}

pub(crate) fn run_git_sync_symbolic_head(cwd: &Path) -> Option<String> {
    let args = ["rev-parse", "--symbolic-full-name", "HEAD"];
    let out = run_cmd_sync_with_timeout(
        "git",
        cwd,
        &args,
        Duration::from_millis(SYNC_TIMEOUT_MS),
        SYNC_MAX_OUTPUT_BYTES,
        true,
    )
    .ok()?;
    if out.code != Some(0) {
        return None;
    }
    let s = out.stdout_str("git rev-parse").ok()?.trim().to_string();
    if s.is_empty() || s == "HEAD" {
        None
    } else {
        Some(s)
    }
}

pub(crate) fn run_git_sync_git_dirs(
    cwd: &Path,
) -> Result<Option<(std::path::PathBuf, std::path::PathBuf, std::path::PathBuf)>, VcsError> {
    let args = [
        "rev-parse",
        "--path-format=absolute",
        "--show-toplevel",
        "--git-dir",
        "--git-common-dir",
    ];
    let out = run_cmd_sync_with_timeout(
        "git",
        cwd,
        &args,
        Duration::from_millis(SYNC_TIMEOUT_MS),
        SYNC_MAX_OUTPUT_BYTES,
        true,
    )?;
    if out.code != Some(0) {
        return Ok(None);
    }
    let text = out.stdout_str("git rev-parse dirs")?;
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let (Some(top), Some(git_dir)) = (lines.next(), lines.next()) else {
        return Ok(None);
    };
    let common_dir = lines.next().unwrap_or(git_dir);
    Ok(Some((
        std::path::PathBuf::from(top),
        std::path::PathBuf::from(git_dir),
        std::path::PathBuf::from(common_dir),
    )))
}

pub(crate) fn run_git_sync_show_file(
    cwd: &Path,
    git_ref: &str,
    rel_path: &str,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>, VcsError> {
    let spec = format!("{git_ref}:{rel_path}");
    let args = ["show", spec.as_str()];
    let out = run_cmd_sync_with_timeout(
        "git",
        cwd,
        &args,
        Duration::from_millis(SYNC_TIMEOUT_MS),
        max_bytes,
        true,
    )?;
    if out.code == Some(0) {
        return Ok(Some(out.stdout));
    }
    if run_git_sync_rev_parse(cwd, &format!("{git_ref}^{{commit}}"))?.is_some() {
        return Ok(None);
    }
    let stderr = out.stderr_lossy();
    if stderr.to_ascii_lowercase().contains("not a git repository") {
        return Err(VcsError::NotAGitRepository {
            path: cwd.to_path_buf(),
        });
    }
    Err(VcsError::RefNotFound {
        ref_name: git_ref.to_string(),
    })
}

pub(crate) fn format_alternate_entry(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_cmd_sync_enforces_timeout() {
        let cwd = std::env::temp_dir();
        #[cfg(windows)]
        let (prog, args) = ("ping", ["-n", "6", "127.0.0.1"]);
        #[cfg(not(windows))]
        let (prog, args) = ("sleep", ["5"]);
        let res = run_cmd_sync_with_timeout(
            prog,
            &cwd,
            &args,
            Duration::from_millis(80),
            SYNC_MAX_OUTPUT_BYTES,
            false,
        );
        assert!(matches!(res, Err(VcsError::GitTimeout { .. })), "got {res:?}");
    }
}
