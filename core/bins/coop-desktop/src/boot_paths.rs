//! Exe-relative bundle discovery, WebView2 profile isolation, runtime bootstrap state & loopback OAuth exchange
//! Bundle discovery reuses the selected home. Only --home-dir implies a sandbox keyring.

use std::fmt::Write as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;

use crate::legacy_home::HomeEnvSnapshot;
use crate::remote_push::BUNDLED_LINUX_ELF_NAME;

pub const SERVER_BIN_NAME: &str = if cfg!(windows) { "coop-server.exe" } else { "coop-server" };
pub const PRIMARY_LOCAL_ENVIRONMENT_ID: &str = "primary";

/// Resolves the default home directory without ever falling back to CWD-relative `.coop-code`.
pub fn default_home_dir() -> PathBuf {
    crate::legacy_home::resolve_default_home_dir()
}

/// Resolves the WebView2 `UserDataFolder`:
/// - With `--home-dir` or `COOP_CODE_HOME` (only the CLI flag isolates Keyring), uses `<home_dir>\EBWebView`.
/// - Otherwise on Windows defaults to `%LOCALAPPDATA%\Co-op Code\EBWebView` (never `$INSTDIR`).
pub fn default_webview_user_data_dir(home_dir: &Path, explicit_home: bool) -> PathBuf {
    webview_user_data_dir_from(home_dir, explicit_home, &HomeEnvSnapshot::from_process_env())
}

fn webview_user_data_dir_from(
    home_dir: &Path,
    explicit_home: bool,
    env: &HomeEnvSnapshot,
) -> PathBuf {
    if env.is_windows
        && !explicit_home
        && env.coop_code_home.is_none()
        && let Some(local) = &env.local_app_data
    {
        return local.join("Co-op Code").join("EBWebView");
    }
    home_dir.join("EBWebView")
}

pub fn normalize_home_hash(home_dir: &Path) -> String {
    let canonical = home_dir.canonicalize().unwrap_or_else(|_| home_dir.to_path_buf());
    let raw = canonical.to_string_lossy();
    let trimmed = raw
        .strip_prefix(r"\\?\")
        .unwrap_or(&raw)
        .trim_end_matches(['\\', '/']);
    let key = if cfg!(windows) {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.to_owned()
    };
    let mut out = String::with_capacity(64);
    for b in Sha256::digest(key.as_bytes()) {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub fn sandbox_app_id(home_dir: &Path) -> String {
    let hash = normalize_home_hash(home_dir);
    format!("sandbox-{}", &hash[..8])
}

#[derive(Debug, Clone)]
pub struct ResolvedBundlePaths {
    pub exe_dir: PathBuf,
    pub server_bin: Option<PathBuf>,
    pub assets_dir: Option<PathBuf>,
    pub linux_elf_payload: Option<PathBuf>,
    pub cef_extension_dir: Option<PathBuf>,
    pub home_dir: PathBuf,
    /// True only for --home-dir. COOP_CODE_HOME isolates WebView2 independently.
    pub explicit_home: bool,
    pub webview_profile_dir: PathBuf,
}

impl ResolvedBundlePaths {
    pub fn resolve(
        home_dir: PathBuf,
        explicit_home: bool,
        explicit_server_bin: Option<PathBuf>,
        explicit_assets_dir: Option<PathBuf>,
        env: &HomeEnvSnapshot,
    ) -> Self {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from("."));
        Self::resolve_from(
            &exe_dir,
            home_dir,
            explicit_home,
            explicit_server_bin,
            explicit_assets_dir,
            env,
        )
    }

    pub fn resolve_from(
        exe_dir: &Path,
        home_dir: PathBuf,
        explicit_home: bool,
        explicit_server_bin: Option<PathBuf>,
        explicit_assets_dir: Option<PathBuf>,
        env: &HomeEnvSnapshot,
    ) -> Self {
        let webview_profile_dir = webview_user_data_dir_from(&home_dir, explicit_home, env);
        let server_bin = explicit_server_bin.or_else(|| discover_server_bin(exe_dir));
        let assets_dir = explicit_assets_dir.or_else(|| discover_assets_dir(exe_dir));
        let linux_elf_payload = [
            exe_dir.join("resources").join("payloads").join(BUNDLED_LINUX_ELF_NAME),
            exe_dir.join("payloads").join(BUNDLED_LINUX_ELF_NAME),
        ]
        .into_iter()
        .find(|p| p.is_file());
        let cef_extension_dir = [
            exe_dir.join("extensions").join("embedded-browser-cef"),
            exe_dir.join("resources").join("extensions").join("embedded-browser-cef"),
        ]
        .into_iter()
        .find(|p| p.is_dir());
        Self {
            exe_dir: exe_dir.to_path_buf(),
            server_bin,
            assets_dir,
            linux_elf_payload,
            cef_extension_dir,
            home_dir,
            explicit_home,
            webview_profile_dir,
        }
    }
}

fn discover_server_bin(exe_dir: &Path) -> Option<PathBuf> {
    let candidates = [
        exe_dir.join(SERVER_BIN_NAME),
        exe_dir.join("bin").join(SERVER_BIN_NAME),
    ];
    if let Some(found) = candidates.into_iter().find(|p| p.is_file()) {
        return Some(found);
    }
    #[cfg(debug_assertions)]
    {
        if let Some(parent) = exe_dir.parent() {
            let sibling = parent.join(SERVER_BIN_NAME);
            if sibling.is_file() {
                return Some(sibling);
            }
        }
    }
    None
}

fn discover_assets_dir(exe_dir: &Path) -> Option<PathBuf> {
    let direct = exe_dir.join("resources").join("web");
    if direct.join("index.html").is_file() {
        return Some(direct);
    }
    #[cfg(debug_assertions)]
    {
        for ancestor in exe_dir.ancestors().take(4) {
            let dev_dist = ancestor.join("apps").join("web").join("dist");
            if dev_dist.join("index.html").is_file() {
                return Some(dev_dist);
            }
        }
    }
    None
}

#[derive(Debug, Clone, Default)]
pub struct DesktopRuntimeState {
    pub pid: u32,
    pub host: String,
    pub bound_port: u16,
    pub environment_id: String,
    pub http_base_url: String,
    pub ws_base_url: String,
    pub bootstrap_token: String,
    pub bearer_token: String,
    pub entry_origin: String,
}

impl DesktopRuntimeState {
    pub fn from_started(
        pid: u32,
        host: &str,
        bound_port: u16,
        environment_id: String,
        bootstrap_token: String,
        bearer_token: String,
        entry_origin: String,
    ) -> Self {
        let http_base_url = format!("http://{host}:{bound_port}");
        let ws_base_url = format!("ws://{host}:{bound_port}");
        Self {
            pid,
            host: host.to_owned(),
            bound_port,
            environment_id,
            http_base_url,
            ws_base_url,
            bootstrap_token,
            bearer_token,
            entry_origin,
        }
    }

    pub fn bootstraps_json(&self) -> Vec<Value> {
        if self.bound_port == 0 {
            return Vec::new();
        }
        vec![json!({
            "id": PRIMARY_LOCAL_ENVIRONMENT_ID,
            "label": "Local",
            "httpBaseUrl": self.http_base_url,
            "wsBaseUrl": self.ws_base_url,
            "bootstrapToken": self.bootstrap_token,
        })]
    }
}

/// Exchanges the desktop bootstrap token for a persisted SQLite bearer access token via
/// `POST /oauth/token` (`application/x-www-form-urlencoded`).
pub async fn exchange_desktop_bearer_token(
    addr: SocketAddr,
    bootstrap_token: &str,
    timeout: Duration,
) -> Result<String, String> {
    let body = format!(
        "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Atoken-exchange\
         &subject_token={bootstrap_token}\
         &subject_token_type=urn%3Acoop%3Aparams%3Aoauth%3Atoken-type%3Aenvironment-bootstrap\
         &requested_token_type=urn%3Aietf%3Aparams%3Aoauth%3Atoken-type%3Aaccess_token"
    );
    let fut = async {
        let mut stream = TcpStream::connect(addr)
            .await
            .map_err(|e| format!("connect oauth endpoint {addr}: {e}"))?;
        let req = format!(
            "POST /oauth/token HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream
            .write_all(req.as_bytes())
            .await
            .map_err(|e| format!("write oauth request: {e}"))?;
        let mut raw = Vec::new();
        stream
            .take(32 * 1024)
            .read_to_end(&mut raw)
            .await
            .map_err(|e| format!("read oauth response: {e}"))?;
        let text = String::from_utf8_lossy(&raw);
        let Some((head, resp_body)) = text.split_once("\r\n\r\n") else {
            return Err(String::from("malformed HTTP response from /oauth/token"));
        };
        if !head.starts_with("HTTP/1.1 200") && !head.starts_with("HTTP/1.0 200") {
            return Err(format!("oauth token exchange rejected: {}", head.lines().next().unwrap_or("")));
        }
        let parsed: Value = serde_json::from_str(resp_body.trim())
            .map_err(|e| format!("invalid oauth JSON: {e}"))?;
        parsed
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| String::from("oauth response missing access_token"))
    };
    tokio::time::timeout(timeout, fut)
        .await
        .map_err(|_| String::from("oauth token exchange timed out"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Sandbox(PathBuf);

    impl Sandbox {
        fn new() -> std::io::Result<Self> {
            let base = std::env::temp_dir().canonicalize()?;
            let root = base.join(format!("coop 桌面测试 {:032x}", rand::random::<u128>()));
            fs::create_dir(&root)?;
            Ok(Self(root))
        }

        fn windows_env(&self) -> HomeEnvSnapshot {
            HomeEnvSnapshot {
                is_windows: true,
                coop_code_home: None,
                user_profile: Some(self.0.join("profile")),
                home: Some(self.0.join("home")),
                local_app_data: Some(self.0.join("local")),
                app_data: Some(self.0.join("roaming")),
            }
        }
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn exe_relative_discovery_handles_spaces_and_cjk_paths() -> std::io::Result<()> {
        let sandbox = Sandbox::new()?;
        let env = sandbox.windows_env();
        let root = &sandbox.0;
        let web_dir = root.join("resources").join("web");
        let payload_dir = root.join("resources").join("payloads");
        let cef_dir = root.join("extensions").join("embedded-browser-cef");
        fs::create_dir_all(&web_dir)?;
        fs::create_dir_all(&payload_dir)?;
        fs::create_dir_all(&cef_dir)?;
        fs::write(root.join(SERVER_BIN_NAME), b"bin")?;
        fs::write(web_dir.join("index.html"), b"<html></html>")?;
        fs::write(payload_dir.join(BUNDLED_LINUX_ELF_NAME), b"elf")?;

        let custom_home = root.join("sandbox-home");
        let resolved = ResolvedBundlePaths::resolve_from(
            root, custom_home.clone(), true, None, None, &env,
        );
        assert!(resolved.explicit_home);
        assert_eq!(resolved.home_dir, custom_home);
        assert_eq!(resolved.server_bin.as_deref(), Some(root.join(SERVER_BIN_NAME).as_path()));
        assert_eq!(resolved.assets_dir.as_deref(), Some(web_dir.as_path()));
        assert_eq!(
            resolved.linux_elf_payload.as_deref(),
            Some(payload_dir.join(BUNDLED_LINUX_ELF_NAME).as_path())
        );
        assert_eq!(resolved.cef_extension_dir.as_deref(), Some(cef_dir.as_path()));
        assert_eq!(resolved.webview_profile_dir, custom_home.join("EBWebView"));
        Ok(())
    }

    #[test]
    fn adopted_home_keeps_default_webview_and_keyring_identity() -> std::io::Result<()> {
        let sandbox = Sandbox::new()?;
        let env = sandbox.windows_env();
        let selected = sandbox.0.join("roaming").join("CoopCodeOffline");
        // Keep all four debug asset search ancestors inside the fixture.
        let exe_dir = sandbox.0.join("bundle").join("debug").join("bin");
        let paths = ResolvedBundlePaths::resolve_from(
            &exe_dir, selected.clone(), false, None, None, &env,
        );
        assert_eq!(paths.home_dir, selected);
        assert!(!paths.explicit_home);
        assert_eq!(
            paths.webview_profile_dir,
            sandbox.0.join("local").join("Co-op Code").join("EBWebView")
        );
        Ok(())
    }

    #[test]
    fn env_home_isolates_webview_without_implying_cli_home() -> std::io::Result<()> {
        let sandbox = Sandbox::new()?;
        let selected = sandbox.0.join("env-home");
        let env = HomeEnvSnapshot {
            coop_code_home: Some(selected.clone()),
            ..sandbox.windows_env()
        };
        let exe_dir = sandbox.0.join("bundle").join("debug").join("bin");
        let paths = ResolvedBundlePaths::resolve_from(
            &exe_dir, selected.clone(), false, None, None, &env,
        );
        assert_eq!(paths.home_dir, selected);
        assert!(!paths.explicit_home);
        assert_eq!(paths.webview_profile_dir, selected.join("EBWebView"));
        Ok(())
    }
}
