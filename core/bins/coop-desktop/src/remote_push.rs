//! @layer L4
//! @purpose Zero-Node WSL (`--bootstrap-fd 0`) and SSH `ControlMaster` headless `coop-server` stdin ELF push controller
//! @invariants No Node.js required on WSL/remote Linux; ELF + SHA-256 verified before staging; shell-injection-safe arguments; zero unwrap/expect
//! @public-surface REMOTE_BOOTSTRAP_FD_ARG, SSH_PASSWORD_PROMPT_CANCELLED_RESULT, ElfArch, WslDistroState, WslDistroInfo, WslNetworkMode, SshTarget, SshControlMasterConfig, RemoteCommandOutput, RemoteCommandRunner, TokioRemoteCommandRunner, RemotePushOutcome, RemotePushController, RemotePushError, parse_wsl_list_verbose_utf16le, resolve_wsl_connect_host, validate_linux_elf_header, compute_elf_sha256_hex, resolve_bundled_linux_elf

use std::fmt::Write as _;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;

pub use coop_contracts::generated::ipc_channels::SSH_PASSWORD_PROMPT_CANCELLED_RESULT;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tokio::io::AsyncWriteExt as _;

use crate::supervisor::DesktopBackendBootstrap;

pub const REMOTE_BOOTSTRAP_FD_ARG: &str = "--bootstrap-fd";
pub const WSL_BOOTSTRAP_FD_INDEX: u32 = 0;
pub const REMOTE_BIN_DIR_REL: &str = ".coop-code/bin";
pub const BUNDLED_LINUX_ELF_NAME: &str = "coop-server-linux-x86_64-musl";
pub const SSH_SERVER_ALIVE_INTERVAL_SECS: u64 = 15;
pub const SSH_SERVER_ALIVE_COUNT_MAX: u32 = 3;
pub const SSH_CONTROL_PERSIST_SECS: u64 = 600;
pub const SSH_REMOTE_PORT_START: u16 = 3773;
pub const SSH_REMOTE_PORT_END: u16 = 3973;

pub const WSLENV_ALLOWLIST: &[&str] = &[
    "OPENAI_API_KEY", "ANTHROPIC_API_KEY", "GEMINI_API_KEY",
    "COOP_CODE_DESKTOP_HOST_SCOPE", "OTEL_EXPORTER_OTLP_ENDPOINT", "OTEL_EXPORTER_OTLP_HEADERS",
];

#[derive(Debug, thiserror::Error)]
pub enum RemotePushError {
    #[error("invalid Linux ELF binary: {reason}")]
    InvalidElf { reason: String },
    #[error("invalid SHA-256 digest: {reason}")]
    InvalidDigest { reason: String },
    #[error("invalid remote argument `{field}`: {reason}")]
    InvalidArgument { field: &'static str, reason: String },
    #[error("invalid UTF-16LE output from wsl.exe")]
    InvalidUtf16Le,
    #[error("{SSH_PASSWORD_PROMPT_CANCELLED_RESULT}")]
    PasswordPromptCancelled,
    #[error("remote command `{program}` failed (exit {exit_code}): {stderr}")]
    CommandFailed { program: String, exit_code: i32, stderr: String },
    #[error("remote bootstrap serialization failed: {0}")]
    Json(#[from] serde_json::Error),
    #[error("io error during {op}: {source}")]
    Io { op: &'static str, #[source] source: io::Error },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ElfArch { X86_64, Aarch64 }

impl ElfArch {
    pub const fn as_label(self) -> &'static str {
        match self { Self::X86_64 => "linux-x64", Self::Aarch64 => "linux-arm64" }
    }
}

/// Validates that `bytes` begins with a 64-bit little-endian Linux ELF header (x86_64 or aarch64).
pub fn validate_linux_elf_header(bytes: &[u8]) -> Result<ElfArch, RemotePushError> {
    if bytes.len() < 20 {
        return Err(RemotePushError::InvalidElf { reason: String::from("payload shorter than 20-byte ELF header") });
    }
    if bytes[0..4] != [0x7f, b'E', b'L', b'F'] {
        return Err(RemotePushError::InvalidElf { reason: String::from("missing 0x7fELF magic") });
    }
    if bytes[4] != 2 || bytes[5] != 1 {
        return Err(RemotePushError::InvalidElf { reason: String::from("expected 64-bit little-endian ELF") });
    }
    match u16::from_le_bytes([bytes[18], bytes[19]]) {
        0x003e => Ok(ElfArch::X86_64),
        0x00b7 => Ok(ElfArch::Aarch64),
        other => Err(RemotePushError::InvalidElf { reason: format!("unsupported ELF e_machine 0x{other:04x}") }),
    }
}

pub fn compute_elf_sha256_hex(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(64);
    for b in Sha256::digest(bytes) {
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

pub fn validate_sha256_hex(sha256: &str) -> Result<(), RemotePushError> {
    if sha256.len() != 64 || !sha256.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(RemotePushError::InvalidDigest { reason: String::from("expected 64 lowercase hex chars") });
    }
    Ok(())
}

pub fn remote_binary_rel_path(sha256: &str) -> Result<String, RemotePushError> {
    validate_sha256_hex(sha256)?;
    Ok(format!("{REMOTE_BIN_DIR_REL}/coop-server-{sha256}"))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WslDistroState { Running, Stopped, Installing, Unknown(String) }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WslDistroInfo { pub name: String, pub state: WslDistroState, pub version: u8, pub is_default: bool }

/// Parses UTF-16LE stdout produced by `wsl.exe --list --verbose` (with or without BOM).
pub fn parse_wsl_list_verbose_utf16le(raw: &[u8]) -> Result<Vec<WslDistroInfo>, RemotePushError> {
    if !raw.len().is_multiple_of(2) {
        return Err(RemotePushError::InvalidUtf16Le);
    }
    let slice = raw.strip_prefix(&[0xff, 0xfe]).unwrap_or(raw);
    let units: Vec<u16> = slice.as_chunks::<2>().0.iter().map(|&p| u16::from_le_bytes(p)).collect();
    let decoded = String::from_utf16(&units).map_err(|_| RemotePushError::InvalidUtf16Le)?;
    let mut distros = Vec::new();
    for line in decoded.lines() {
        let cleaned = line.replace(['\r', '\0'], "");
        let trimmed = cleaned.trim();
        if trimmed.is_empty() { continue; }
        let is_default = trimmed.starts_with('*');
        let tokens: Vec<&str> = trimmed.trim_start_matches('*').split_whitespace().collect();
        if tokens.len() < 3 || (tokens[0].eq_ignore_ascii_case("NAME") && tokens[1].eq_ignore_ascii_case("STATE")) {
            continue;
        }
        let Ok(version) = tokens[tokens.len() - 1].parse::<u8>() else { continue; };
        let name = tokens[..tokens.len() - 2].join(" ");
        if name.is_empty() { continue; }
        let state = match tokens[tokens.len() - 2] {
            s if s.eq_ignore_ascii_case("Running") => WslDistroState::Running,
            s if s.eq_ignore_ascii_case("Stopped") => WslDistroState::Stopped,
            s if s.eq_ignore_ascii_case("Installing") => WslDistroState::Installing,
            other => WslDistroState::Unknown(other.to_owned()),
        };
        distros.push(WslDistroInfo { name, state, version, is_default });
    }
    Ok(distros)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WslNetworkMode { Nat { distro_ip: String }, MirroredLoopback }

/// Resolves connect host for a WSL backend; falls back to `127.0.0.1` when mirrored networking
/// exposes a host-matching IP or when no distro IP is reported.
pub fn resolve_wsl_connect_host(distro_ip: Option<&str>, windows_host_ips: &[String]) -> (String, WslNetworkMode) {
    let Some(ip) = distro_ip.map(str::trim).filter(|s| !s.is_empty()) else {
        return (String::from("127.0.0.1"), WslNetworkMode::MirroredLoopback);
    };
    if ip == "127.0.0.1" || windows_host_ips.iter().any(|h| h.trim() == ip) {
        return (String::from("127.0.0.1"), WslNetworkMode::MirroredLoopback);
    }
    (ip.to_owned(), WslNetworkMode::Nat { distro_ip: ip.to_owned() })
}

/// Builds a `WSLENV` string from the allowlist while explicitly excluding `COOP_CODE_HOME`.
pub fn build_wslenv_value(present_vars: &[&str]) -> String {
    let mut allowed = Vec::new();
    for var in present_vars {
        if *var != "COOP_CODE_HOME" && WSLENV_ALLOWLIST.contains(var) && !allowed.contains(var) {
            allowed.push(*var);
        }
    }
    allowed.join(":")
}

pub fn build_remote_probe_script(sha256: &str) -> Result<String, RemotePushError> {
    let rel = remote_binary_rel_path(sha256)?;
    Ok(format!(
        "target=\"$HOME/{rel}\"; test -x \"$target\" && \"$target\" --version"
    ))
}

/// Streams a static Linux ELF binary from stdin into `$HOME/.coop-code/bin/coop-server-<sha256>`
/// atomically (umask 077, optional sha256sum check, chmod 0700, mv -f). Works with `[automount] enabled=false`.
pub fn build_remote_stdin_push_script(sha256: &str) -> Result<String, RemotePushError> {
    let rel = remote_binary_rel_path(sha256)?;
    Ok(format!(
        "set -e; umask 077; dir=\"$HOME/{REMOTE_BIN_DIR_REL}\"; mkdir -p \"$dir\"; \
         target=\"$HOME/{rel}\"; tmp=\"$target.tmp.$$\"; cat > \"$tmp\"; \
         if command -v sha256sum >/dev/null 2>&1; then \
           got=$(sha256sum \"$tmp\" | awk '{{print $1}}'); \
           [ \"$got\" = \"{sha256}\" ] || {{ rm -f \"$tmp\"; exit 22; }}; \
         fi; \
         chmod 0700 \"$tmp\"; mv -f \"$tmp\" \"$target\""
    ))
}

pub fn build_remote_launch_script(sha256: &str) -> Result<String, RemotePushError> {
    let rel = remote_binary_rel_path(sha256)?;
    Ok(format!(
        "exec \"$HOME/{rel}\" {REMOTE_BOOTSTRAP_FD_ARG} {WSL_BOOTSTRAP_FD_INDEX}"
    ))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshTarget { pub host: String, pub user: Option<String>, pub port: Option<u16>, pub identity_file: Option<PathBuf> }

impl SshTarget {
    pub fn validate(&self) -> Result<(), RemotePushError> {
        validate_ssh_token("host", &self.host)?;
        if let Some(user) = self.user.as_deref() {
            validate_ssh_token("user", user)?;
        }
        Ok(())
    }

    pub fn destination(&self) -> Result<String, RemotePushError> {
        self.validate()?;
        match self.user.as_deref() {
            Some(user) => Ok(format!("{user}@{}", self.host)),
            None => Ok(self.host.clone()),
        }
    }
}

fn validate_ssh_token(field: &'static str, token: &str) -> Result<(), RemotePushError> {
    if token.is_empty() || token.starts_with('-') {
        return Err(RemotePushError::InvalidArgument {
            field,
            reason: String::from("must be non-empty and not start with '-'"),
        });
    }
    if token.bytes().any(|b| b.is_ascii_whitespace() || b == 0) {
        return Err(RemotePushError::InvalidArgument {
            field,
            reason: String::from("contains whitespace or NUL"),
        });
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshControlMasterConfig { pub control_path: PathBuf, pub control_persist_secs: u64, pub server_alive_interval_secs: u64, pub server_alive_count_max: u32 }

impl SshControlMasterConfig {
    pub fn new(control_path: PathBuf) -> Self {
        Self { control_path, control_persist_secs: SSH_CONTROL_PERSIST_SECS, server_alive_interval_secs: SSH_SERVER_ALIVE_INTERVAL_SECS, server_alive_count_max: SSH_SERVER_ALIVE_COUNT_MAX }
    }
}

/// Converts a resolved desktop SSH password prompt response into either the password or
/// `RemotePushError::PasswordPromptCancelled` carrying `SSH_PASSWORD_PROMPT_CANCELLED_RESULT`.
pub fn resolve_ssh_password_prompt_result(response: Option<&str>) -> Result<String, RemotePushError> {
    match response {
        None | Some(SSH_PASSWORD_PROMPT_CANCELLED_RESULT) => Err(RemotePushError::PasswordPromptCancelled),
        Some(secret) => Ok(secret.to_owned()),
    }
}

pub fn build_ssh_control_master_args(
    target: &SshTarget,
    cfg: &SshControlMasterConfig,
) -> Result<Vec<String>, RemotePushError> {
    let dest = target.destination()?;
    let mut args: Vec<String> = [
        "-o", "BatchMode=no", "-o", "RemoteCommand=none", "-o", "RequestTTY=no",
        "-o", "ControlMaster=auto",
    ].into_iter().map(String::from).collect();
    args.extend([
        String::from("-o"), format!("ControlPersist={}s", cfg.control_persist_secs),
        String::from("-o"), format!("ControlPath={}", cfg.control_path.display()),
        String::from("-o"), format!("ServerAliveInterval={}", cfg.server_alive_interval_secs),
        String::from("-o"), format!("ServerAliveCountMax={}", cfg.server_alive_count_max),
    ]);
    if let Some(port) = target.port {
        args.extend([String::from("-p"), port.to_string()]);
    }
    if let Some(identity) = target.identity_file.as_ref() {
        args.extend([String::from("-i"), identity.to_string_lossy().into_owned()]);
    }
    args.extend([String::from("--"), dest]);
    Ok(args)
}

pub fn build_ssh_control_reuse_args(
    target: &SshTarget,
    control_path: &Path,
) -> Result<Vec<String>, RemotePushError> {
    let dest = target.destination()?;
    Ok(vec![
        String::from("-F"), String::from("none"),
        String::from("-o"), String::from("ControlMaster=no"),
        String::from("-o"), format!("ControlPath={}", control_path.display()),
        String::from("-o"), String::from("ProxyCommand=false"),
        String::from("--"), dest,
    ])
}

pub fn build_ssh_port_forward_args(
    target: &SshTarget,
    control_path: &Path,
    local_port: u16,
    remote_port: u16,
) -> Result<Vec<String>, RemotePushError> {
    let mut args = vec![String::from("-N"), String::from("-L"), format!("127.0.0.1:{local_port}:127.0.0.1:{remote_port}")];
    args.extend(build_ssh_control_reuse_args(target, control_path)?);
    Ok(args)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteCommandOutput { pub exit_code: i32, pub stdout: Vec<u8>, pub stderr: Vec<u8> }

pub type BoxRemoteFuture<'a> =
    Pin<Box<dyn Future<Output = Result<RemoteCommandOutput, RemotePushError>> + Send + 'a>>;

pub trait RemoteCommandRunner: Send + Sync {
    fn run<'a>(
        &'a self,
        program: &'a str,
        args: &'a [String],
        stdin_bytes: Option<&'a [u8]>,
    ) -> BoxRemoteFuture<'a>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct TokioRemoteCommandRunner;

impl RemoteCommandRunner for TokioRemoteCommandRunner {
    fn run<'a>(
        &'a self,
        program: &'a str,
        args: &'a [String],
        stdin_bytes: Option<&'a [u8]>,
    ) -> BoxRemoteFuture<'a> {
        Box::pin(async move {
            let mut cmd = coop_process_guard::silent_tokio_command(program);
            cmd.args(args)
                .stdin(if stdin_bytes.is_some() { Stdio::piped() } else { Stdio::null() })
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            let mut child = cmd.spawn().map_err(|source| RemotePushError::Io { op: "spawn remote", source })?;
            if let (Some(payload), Some(mut stdin)) = (stdin_bytes, child.stdin.take()) {
                stdin.write_all(payload).await.map_err(|source| RemotePushError::Io { op: "write stdin", source })?;
                stdin.shutdown().await.map_err(|source| RemotePushError::Io { op: "close stdin", source })?;
            }
            let output = child.wait_with_output().await.map_err(|source| RemotePushError::Io { op: "wait remote", source })?;
            Ok(RemoteCommandOutput {
                exit_code: output.status.code().unwrap_or(1),
                stdout: output.stdout,
                stderr: output.stderr,
            })
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemotePushOutcome { pub arch: ElfArch, pub sha256: String, pub remote_rel_path: String, pub pushed_binary: bool }

#[derive(Clone)]
pub struct RemotePushController { runner: Arc<dyn RemoteCommandRunner> }

impl Default for RemotePushController {
    fn default() -> Self { Self { runner: Arc::new(TokioRemoteCommandRunner) } }
}

impl RemotePushController {
    pub fn with_runner(runner: Arc<dyn RemoteCommandRunner>) -> Self { Self { runner } }

    pub async fn list_wsl_distros(&self) -> Result<Vec<WslDistroInfo>, RemotePushError> {
        let args = vec![String::from("--list"), String::from("--verbose")];
        let out = tokio::time::timeout(std::time::Duration::from_secs(8), self.runner.run("wsl.exe", &args, None))
            .await.map_err(|_| RemotePushError::Io { op: "list WSL distributions", source: io::ErrorKind::TimedOut.into() })??;
        ensure_ok("wsl.exe", &out)?;
        let utf16;
        let bytes = if out.stdout.starts_with(&[0xff, 0xfe]) || out.stdout.contains(&0) {
            &out.stdout
        } else {
            let text = std::str::from_utf8(&out.stdout).map_err(|_| RemotePushError::InvalidUtf16Le)?;
            utf16 = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
            &utf16
        };
        let mut distros = parse_wsl_list_verbose_utf16le(bytes)?;
        distros.retain(|d| matches!(d.version, 1 | 2));
        Ok(distros)
    }

    /// Probes `$HOME/.coop-code/bin/coop-server-<sha256>` in WSL, streams the static Linux ELF
    /// via stdin on cache miss, and launches `coop-server --bootstrap-fd 0` with NDJSON on stdin.
    pub async fn push_and_launch_wsl(
        &self,
        distro: &str,
        elf_bytes: &[u8],
        bootstrap: &DesktopBackendBootstrap,
    ) -> Result<RemotePushOutcome, RemotePushError> {
        validate_ssh_token("wsl_distro", distro)?;
        self.push_and_launch_via(
            "wsl.exe",
            elf_bytes,
            bootstrap,
            |script| Ok(wsl_sh_args(distro, script, false)),
            |script| Ok(wsl_sh_args(distro, script, true)),
        ).await
    }

    /// Reuses an SSH `ControlMaster` socket to stage `coop-server-<sha256>` over stdin on miss
    /// and launch `coop-server --bootstrap-fd 0` without Node.js on the remote host.
    pub async fn push_and_launch_ssh(
        &self,
        target: &SshTarget,
        control_path: &Path,
        elf_bytes: &[u8],
        bootstrap: &DesktopBackendBootstrap,
    ) -> Result<RemotePushOutcome, RemotePushError> {
        let make = |script: &str| -> Result<Vec<String>, RemotePushError> {
            let mut args = build_ssh_control_reuse_args(target, control_path)?;
            args.push(script.to_owned());
            Ok(args)
        };
        self.push_and_launch_via("ssh", elf_bytes, bootstrap, make, make).await
    }

    async fn push_and_launch_via<F1, F2>(
        &self,
        program: &str,
        elf_bytes: &[u8],
        bootstrap: &DesktopBackendBootstrap,
        build_stage_args: F1,
        build_launch_args: F2,
    ) -> Result<RemotePushOutcome, RemotePushError>
    where
        F1: Fn(&str) -> Result<Vec<String>, RemotePushError>,
        F2: Fn(&str) -> Result<Vec<String>, RemotePushError>,
    {
        let arch = validate_linux_elf_header(elf_bytes)?;
        let sha256 = compute_elf_sha256_hex(elf_bytes);
        let remote_rel_path = remote_binary_rel_path(&sha256)?;
        let probe_args = build_stage_args(&build_remote_probe_script(&sha256)?)?;
        let probe = self.runner.run(program, &probe_args, None).await?;
        let pushed_binary = if probe.exit_code != 0 {
            let push_args = build_stage_args(&build_remote_stdin_push_script(&sha256)?)?;
            let push = self.runner.run(program, &push_args, Some(elf_bytes)).await?;
            ensure_ok(program, &push)?;
            true
        } else {
            false
        };
        let ndjson = format!("{}\n", serde_json::to_string(bootstrap)?);
        let launch_args = build_launch_args(&build_remote_launch_script(&sha256)?)?;
        let launch = self.runner.run(program, &launch_args, Some(ndjson.as_bytes())).await?;
        ensure_ok(program, &launch)?;
        Ok(RemotePushOutcome { arch, sha256, remote_rel_path, pushed_binary })
    }
}

pub fn resolve_bundled_linux_elf(explicit: Option<&Path>) -> Option<PathBuf> {
    let env_val = std::env::var_os("COOP_LINUX_SERVER_ELF").filter(|v| !v.is_empty()).map(PathBuf::from);
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf));
    let cwd = std::env::current_dir().ok();
    resolve_bundled_linux_elf_in(explicit, env_val.as_deref(), exe_dir.as_deref(), cwd.as_deref())
}

fn resolve_bundled_linux_elf_in(explicit: Option<&Path>, env_path: Option<&Path>, exe_dir: Option<&Path>, cwd: Option<&Path>) -> Option<PathBuf> {
    let candidates = [
        explicit.map(Path::to_path_buf),
        env_path.map(Path::to_path_buf),
        exe_dir.map(|d| d.join("resources").join("payloads").join(BUNDLED_LINUX_ELF_NAME)),
        exe_dir.map(|d| d.join("payloads").join(BUNDLED_LINUX_ELF_NAME)),
        cwd.map(|d| d.join("dist").join("payloads").join(BUNDLED_LINUX_ELF_NAME)),
    ];
    candidates.into_iter().flatten().find(|p| p.is_file())
}

fn wsl_sh_args(distro: &str, script: &str, cd_home: bool) -> Vec<String> {
    let mut args = vec![String::from("-d"), distro.to_owned()];
    if cd_home { args.extend([String::from("--cd"), String::from("~")]); }
    args.extend([String::from("--exec"), String::from("sh"), String::from("-c"), script.to_owned()]);
    args
}

fn ensure_ok(program: &str, out: &RemoteCommandOutput) -> Result<(), RemotePushError> {
    if out.exit_code == 0 { return Ok(()); }
    Err(RemotePushError::CommandFailed {
        program: program.to_owned(),
        exit_code: out.exit_code,
        stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use parking_lot::Mutex;

    fn utf16le_with_bom(text: &str) -> Vec<u8> {
        let mut out = vec![0xff, 0xfe];
        for unit in text.encode_utf16() { out.extend_from_slice(&unit.to_le_bytes()); }
        out
    }

    fn fake_linux_elf(machine: u16) -> Vec<u8> {
        let mut bytes = vec![0u8; 64];
        bytes[0..6].copy_from_slice(&[0x7f, b'E', b'L', b'F', 2, 1]);
        bytes[18..20].copy_from_slice(&machine.to_le_bytes());
        bytes
    }

    type RecordedCall = (String, Vec<String>, Option<Vec<u8>>);

    struct MockRunner {
        calls: Mutex<Vec<RecordedCall>>,
        responses: Mutex<Vec<RemoteCommandOutput>>,
    }

    impl RemoteCommandRunner for MockRunner {
        fn run<'a>(&'a self, program: &'a str, args: &'a [String], stdin_bytes: Option<&'a [u8]>) -> BoxRemoteFuture<'a> {
            self.calls.lock().push((program.to_owned(), args.to_vec(), stdin_bytes.map(<[u8]>::to_vec)));
            let resp = self.responses.lock().remove(0);
            Box::pin(async move { Ok(resp) })
        }
    }

    fn sample_bootstrap() -> DesktopBackendBootstrap {
        DesktopBackendBootstrap {
            mode: String::from("desktop"), no_browser: true, port: 3774,
            allow_port_fallback: false, static_assets_dir: None,
            coop_home: PathBuf::from("/home/dev/.coop-code"), host: String::from("0.0.0.0"),
            desktop_bootstrap_token: String::from("tok"), desktop_bootstrap_secret: "aa".repeat(32),
            desktop_readiness_secret: None,
            desktop_mobile_access: true, tailscale_serve_enabled: false,
            tailscale_serve_port: None, resource_monitor_path: None, otlp_traces_url: None, otlp_metrics_url: None,
        }
    }

    #[test]
    fn resolves_bundled_linux_elf_in_priority_order_and_validates_payload() -> Result<(), RemotePushError> {
        let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let payload = workspace_root.join("dist").join("payloads").join(BUNDLED_LINUX_ELF_NAME);
        let nonexistent = Path::new("nonexistent-coop-server-elf-path");
        let resolved_cwd = resolve_bundled_linux_elf_in(Some(nonexistent), Some(nonexistent), Some(nonexistent), Some(&workspace_root));
        if payload.is_file() {
            assert_eq!(resolved_cwd.as_deref(), Some(payload.as_path()));
            assert_eq!(resolve_bundled_linux_elf(Some(&payload)).as_deref(), Some(payload.as_path()));
            let bytes = std::fs::read(&payload).map_err(|source| RemotePushError::Io { op: "read payload", source })?;
            assert_eq!(validate_linux_elf_header(&bytes)?, ElfArch::X86_64);
        } else {
            assert!(resolved_cwd.is_none());
        }
        assert!(resolve_bundled_linux_elf_in(Some(nonexistent), None, None, None).is_none());
        Ok(())
    }

    #[test]
    fn parses_wsl_list_verbose_utf16le_and_loopback_mode() -> Result<(), RemotePushError> {
        let raw = utf16le_with_bom("  NAME                   STATE           VERSION\r\n* Ubuntu 24.04           Running         2\r\n  Debian                 Stopped         2\r\n");
        let distros = parse_wsl_list_verbose_utf16le(&raw)?;
        assert_eq!(distros.len(), 2);
        assert!(distros[0].is_default && distros[0].name == "Ubuntu 24.04" && distros[0].state == WslDistroState::Running);
        assert_eq!(distros[1].state, WslDistroState::Stopped);
        let (host, mode) = resolve_wsl_connect_host(Some("192.168.1.50"), &[String::from("192.168.1.50")]);
        assert_eq!((host.as_str(), mode), ("127.0.0.1", WslNetworkMode::MirroredLoopback));
        assert_eq!(build_wslenv_value(&["COOP_CODE_HOME", "OPENAI_API_KEY", "UNKNOWN"]), "OPENAI_API_KEY");
        Ok(())
    }

    #[test]
    fn ssh_args_sentinel_and_elf_validation() -> Result<(), RemotePushError> {
        assert_eq!(validate_linux_elf_header(&fake_linux_elf(0x003e))?, ElfArch::X86_64);
        assert_eq!(validate_linux_elf_header(&fake_linux_elf(0x00b7))?, ElfArch::Aarch64);
        assert!(validate_linux_elf_header(b"not-an-elf").is_err());
        assert!(matches!(resolve_ssh_password_prompt_result(Some(SSH_PASSWORD_PROMPT_CANCELLED_RESULT)), Err(RemotePushError::PasswordPromptCancelled)));
        let target = SshTarget { host: String::from("dev.example"), user: Some(String::from("alice")), port: Some(2222), identity_file: None };
        let args = build_ssh_control_master_args(&target, &SshControlMasterConfig::new(PathBuf::from("/tmp/cm.sock")))?;
        assert!(args.iter().any(|a| a == "ServerAliveInterval=15") && args.iter().any(|a| a == "ControlMaster=auto"));
        let bad = SshTarget { host: String::from("-oProxyCommand=evil"), user: None, port: None, identity_file: None };
        assert!(bad.validate().is_err());
        Ok(())
    }

    #[tokio::test]
    async fn wsl_and_ssh_push_on_miss_and_launch_bootstrap_fd_zero() -> Result<(), RemotePushError> {
        let elf = fake_linux_elf(0x003e);
        let ok = RemoteCommandOutput { exit_code: 0, stdout: vec![], stderr: vec![] };
        let miss = RemoteCommandOutput { exit_code: 1, stdout: vec![], stderr: vec![] };
        let runner = Arc::new(MockRunner {
            calls: Mutex::new(Vec::new()),
            responses: Mutex::new(vec![miss, ok.clone(), ok.clone(), ok.clone(), ok]),
        });
        let ctrl = RemotePushController::with_runner(runner.clone());
        let wsl_res = ctrl.push_and_launch_wsl("Ubuntu", &elf, &sample_bootstrap()).await?;
        assert!(wsl_res.pushed_binary && wsl_res.remote_rel_path.starts_with(".coop-code/bin/coop-server-"));
        let target = SshTarget { host: String::from("box.internal"), user: Some(String::from("ops")), port: None, identity_file: None };
        let ssh_res = ctrl.push_and_launch_ssh(&target, Path::new("/tmp/s"), &elf, &sample_bootstrap()).await?;
        assert!(!ssh_res.pushed_binary);
        let calls = runner.calls.lock();
        assert_eq!(calls.len(), 5);
        assert!(calls[2].1.last().is_some_and(|s| s.contains("--bootstrap-fd 0")));
        assert!(calls[1].2.as_deref() == Some(elf.as_slice()));
        Ok(())
    }
}
