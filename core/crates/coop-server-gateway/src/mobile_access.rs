//! Serialized desktop commands, persisted preferences and the active phone grant.
use crate::mobile_files::{MobileAccessControlRequest, MobileFileRoot, MobileFilesConfig};
use crate::settings_secrets::persist_json_atomic_safe;
use crate::tailscale::{ServeRouteOwnership as Route, TailscaleStderrDiagnostic as Diagnostic};
use crate::{GatewayError, GatewayState, ServerMode};
use coop_contracts::MobileFileMode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

#[path = "mobile_sessions.rs"]
mod sessions;

#[derive(Deserialize)]
#[serde(
    tag = "action",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(super) enum Command {
    Status,
    Detect,
    Enable,
    Disable,
    Pair,
    RevokeAll,
    Shutdown,
    Revoke {
        session_id: String,
    },
    AutoClose {
        enabled: bool,
    },
    Project {
        path: Option<PathBuf>,
    },
    FileMode {
        mode: MobileFileMode,
    },
    AddFolder {
        path: PathBuf,
    },
    RemoveFolder {
        path: PathBuf,
    },
    #[serde(skip)]
    Legacy(MobileAccessControlRequest),
}

pub(super) fn decode(value: Value) -> Result<Command, ()> {
    if value.get("action").is_none() {
        return serde_json::from_value(value)
            .map(Command::Legacy)
            .map_err(|_| ());
    }
    if value["action"] == "project" && value.get("path").is_none() {
        return Err(());
    }
    let cmd = serde_json::from_value(value).map_err(|_| ())?;
    match &cmd {
        Command::Revoke { session_id } if session_id.is_empty() => Err(()),
        Command::AddFolder { path } | Command::RemoveFolder { path }
            if path.as_os_str().is_empty() =>
        {
            Err(())
        }
        _ => Ok(cmd),
    }
}

#[derive(Clone, Deserialize, Serialize)]
struct Mapping {
    origin: String,
    login: String,
    port: u16,
}

impl Mapping {
    fn dns(&self) -> &str {
        self.origin.strip_prefix("https://").unwrap_or_default()
    }
    fn valid(&self) -> bool {
        self.port != 0 && valid_host(self.dns()) && !self.login.trim().is_empty()
    }
}

fn valid_host(host: &str) -> bool {
    let Some(prefix) = host.strip_suffix(".ts.net") else {
        return false;
    };
    let mut parts = prefix.split('.');
    parts.clone().count() == 2
        && parts.all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Preferences {
    enabled: bool,
    auto_close: bool,
    mapping: Option<Mapping>,
    file_mode: MobileFileMode,
    folders: Vec<PathBuf>,
    #[serde(skip)]
    project: Option<PathBuf>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            enabled: false,
            auto_close: true,
            mapping: None,
            file_mode: MobileFileMode::Project,
            folders: Vec::new(),
            project: None,
        }
    }
}

pub(crate) struct MobileControl {
    file: PathBuf,
    prefs: Preferences,
    added_host: Option<String>,
}

pub(super) fn supported(state: &GatewayState) -> bool {
    let guard = state.origin_guard.read();
    guard.server_mode == ServerMode::Desktop
        && guard.bind_host == "127.0.0.1"
        && state.desktop_mobile_token.is_some()
}

fn internal() -> GatewayError {
    GatewayError::Internal {
        reason: "mobile access state unavailable".into(),
    }
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, GatewayError> + Send + 'static,
) -> Result<T, GatewayError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| internal())?
}

fn directory(path: &Path) -> bool {
    #[cfg(windows)]
    if !matches!(path.components().next(), Some(std::path::Component::Prefix(p)) if matches!(p.kind(),std::path::Prefix::Disk(_)))
    {
        return false;
    }
    path.is_absolute()
        && !path.to_string_lossy().starts_with("\\\\")
        && !path.to_string_lossy().starts_with("//")
        && path.ancestors().all(|p| {
            std::fs::symlink_metadata(p)
                .is_ok_and(|m| m.is_dir() && !crate::mobile_files_fs::is_reparse_or_symlink(&m))
        })
}

#[cfg(windows)]
fn global_roots() -> Vec<PathBuf> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
    }
    ('A'..='Z')
        .filter_map(|letter| {
            let path = format!("{letter}:\\");
            let wide: Vec<_> = path.encode_utf16().chain([0]).collect();
            // SAFETY: wide is a live, NUL-terminated drive root.
            matches!(unsafe { GetDriveTypeW(wide.as_ptr()) }, 2 | 3 | 5)
                .then(|| PathBuf::from(path))
        })
        .collect()
}

#[cfg(not(windows))]
fn global_roots() -> Vec<PathBuf> {
    vec![PathBuf::from("/")]
}

impl MobileControl {
    async fn load(state: &GatewayState) -> Result<Self, GatewayError> {
        let file = state
            .auth
            .secrets()
            .dir()
            .parent()
            .ok_or_else(internal)?
            .join("mobile-access.json");
        let mut prefs: Preferences = match tokio::fs::read(&file).await {
            Ok(data) => serde_json::from_slice(&data).map_err(|_| internal())?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Preferences::default(),
            Err(_) => return Err(internal()),
        };
        prefs.mapping = prefs.mapping.filter(Mapping::valid);
        prefs.enabled &= !prefs.auto_close
            && prefs
                .mapping
                .as_ref()
                .is_some_and(|m| m.port == state.server_port);
        let mut control = Self {
            file,
            prefs,
            added_host: None,
        };
        control.update_roots(state).await?;
        control.gate(state);
        Ok(control)
    }

    fn gate(&mut self, state: &GatewayState) {
        let active = self.prefs.mapping.as_ref().filter(|_| self.prefs.enabled);
        let mut guard = state.origin_guard.write();
        if let Some(previous) = self.added_host.take() {
            guard.active_tailnet_hosts.retain(|host| host != &previous);
        }
        guard.desktop_mobile_access = active.is_some();
        guard.paired_mobile_origin = active.map(|m| m.origin.clone());
        guard.paired_mobile_login = active.map(|m| m.login.clone());
        if let Some(m) = active
            && !guard.active_tailnet_hosts.iter().any(|h| h == m.dns())
        {
            self.added_host = Some(m.dns().to_owned());
            guard.active_tailnet_hosts.push(m.dns().to_owned());
        }
        *state.mobile_enabled.write() = active.is_some();
        if active.is_none() {
            state.auth.notify_mobile_disabled();
        }
    }

    async fn save(&self, prefs: &Preferences) -> Result<(), GatewayError> {
        let file = self.file.clone();
        let value = serde_json::to_value(prefs).map_err(|_| internal())?;
        blocking(move || persist_json_atomic_safe(&file, &value)).await
    }

    async fn update_roots(&self, state: &GatewayState) -> Result<(), GatewayError> {
        let files = state.mobile_files.clone();
        let prefs = self.prefs.clone();
        let userdata = self.file.parent().ok_or_else(internal)?.to_path_buf();
        blocking(move || {
            let mut excluded_dirs = files.excluded_dirs();
            let userdata = std::fs::canonicalize(&userdata).unwrap_or(userdata);
            if !excluded_dirs.contains(&userdata) {
                excluded_dirs.push(userdata.clone());
            }
            let mode = prefs.file_mode;
            let mut paths = Vec::new();
            if prefs.enabled {
                match mode {
                    MobileFileMode::Global => paths = global_roots(),
                    MobileFileMode::Project => paths.extend(prefs.project),
                    MobileFileMode::Folders => {
                        paths.extend(prefs.project);
                        paths.extend(prefs.folders);
                    }
                }
            }
            let mut seen = std::collections::HashSet::new();
            let roots = paths
                .into_iter()
                .filter(|p| directory(p) && seen.insert(p.clone()))
                .map(|path| MobileFileRoot {
                    name: path.display().to_string(),
                    path,
                })
                .collect();
            files.update_config(MobileFilesConfig {
                mode,
                roots,
                excluded_dirs,
            });
            Ok(())
        })
        .await
    }

    async fn change(
        &mut self,
        state: &GatewayState,
        cmd: Command,
        view: &mut Value,
    ) -> Result<(), GatewayError> {
        let mut next = self.prefs.clone();
        let mut persist = true;
        let mut update = true;
        match cmd {
            Command::Project { path } => {
                next.project = path;
                persist = false;
            }
            Command::FileMode { mode } => next.file_mode = mode,
            Command::AddFolder { path } => {
                let path = blocking(move || {
                    if directory(&path) {
                        Ok(path)
                    } else {
                        Err(internal())
                    }
                })
                .await?;
                if !next.folders.contains(&path) {
                    next.folders.push(path);
                }
            }
            Command::RemoveFolder { path } => next.folders.retain(|p| p != &path),
            Command::AutoClose { enabled } => {
                next.auto_close = enabled;
                update = false;
            }
            Command::Detect | Command::Enable => {
                self.detect(state, view, matches!(cmd, Command::Enable))
                    .await?;
                return Ok(());
            }
            Command::Shutdown if next.auto_close => return self.disable(state, view).await,
            Command::Disable => return self.disable(state, view).await,
            Command::Legacy(input) => {
                if let Some(mode) = input.file_mode {
                    next.file_mode = mode;
                    self.save(&next).await?;
                    self.prefs = next;
                    self.update_roots(state).await?;
                }
                if input.enabled {
                    self.detect(state, view, true).await?;
                } else {
                    self.disable(state, view).await?;
                }
                return Ok(());
            }
            Command::Status
            | Command::Shutdown
            | Command::Pair
            | Command::Revoke { .. }
            | Command::RevokeAll => return Ok(()),
        }
        if persist {
            self.save(&next).await?;
        }
        self.prefs = next;
        if update {
            self.update_roots(state).await?;
        }
        Ok(())
    }

    async fn detect(
        &mut self,
        state: &GatewayState,
        view: &mut Value,
        enable: bool,
    ) -> Result<(), GatewayError> {
        let st = match state.tailscale.status().await {
            Ok(st) => st,
            Err(err) => {
                view["status"] = json!(match err {
                    GatewayError::Tailscale {
                        diagnostic: Diagnostic::NotInstalled,
                        ..
                    } => "notInstalled",
                    GatewayError::Tailscale {
                        diagnostic: Diagnostic::NotRunning,
                        ..
                    } => "offline",
                    _ => "checkFailed",
                });
                return Ok(());
            }
        };
        let host = st
            .dns_name
            .as_deref()
            .filter(|h| st.magic_dns_enabled && valid_host(h));
        view["origin"] = json!(host.map(|h| format!("https://{h}")));
        let status = if !st.running {
            "offline"
        } else if host.is_none() {
            "magicDns"
        } else if !st.https_capable {
            "https"
        } else if st.login_name.is_none() {
            "identity"
        } else {
            "available"
        };
        view["status"] = json!(status);
        let (Some(host), Some(login)) = (host, st.login_name) else {
            return Ok(());
        };
        if status != "available" {
            return Ok(());
        }
        let mapping = Mapping {
            origin: format!("https://{host}"),
            login,
            port: state.server_port,
        };
        let owned = self
            .prefs
            .mapping
            .as_ref()
            .filter(|m| m.origin == mapping.origin);
        let port = owned.map_or(mapping.port, |m| m.port);
        let route = state.tailscale.serve_ownership(host, port).await;
        match route {
            Ok(Route::Ours) if owned.is_some() => view["mapped"] = json!(true),
            Ok(Route::None) => {}
            other => {
                view["status"] = json!(match other {
                    Ok(Route::Public) => "publicPort",
                    Err(_) => "checkFailed",
                    _ => "portInUse",
                });
                return Ok(());
            }
        }
        if !enable {
            return Ok(());
        }
        let adopted = view["mapped"] == true && port == mapping.port;
        if !adopted && view["mapped"] == true && !cleanup(state, host, port).await {
            view["problem"] = json!("cleanupFailed");
            return Ok(());
        }
        let mut next = self.prefs.clone();
        next.enabled = true;
        next.mapping = Some(mapping);
        let installed = adopted
            || state
                .tailscale
                .install_mobile_route(state.server_port)
                .await
                .is_ok();
        if !installed
            || !matches!(
                state
                    .tailscale
                    .serve_ownership(host, state.server_port)
                    .await,
                Ok(Route::Ours)
            )
            || self.save(&next).await.is_err()
        {
            if !adopted {
                cleanup(state, host, state.server_port).await;
            }
            view["problem"] = json!("serveFailed");
            view["mapped"] = json!(false);
            return Ok(());
        }
        self.prefs = next;
        self.update_roots(state).await?;
        self.gate(state);
        view["mapped"] = json!(true);
        Ok(())
    }

    async fn disable(
        &mut self,
        state: &GatewayState,
        view: &mut Value,
    ) -> Result<(), GatewayError> {
        self.prefs.enabled = false;
        self.gate(state);
        self.update_roots(state).await?;
        let saved = self.save(&self.prefs).await;
        let auth = state.auth.clone();
        let revoked = blocking(move || sessions::revoke_links(&auth)).await;
        if let Some(m) = &self.prefs.mapping {
            if cleanup(state, m.dns(), m.port).await {
                self.prefs.mapping = None;
                self.save(&self.prefs).await?;
            } else {
                view["problem"] = json!("cleanupFailed");
                saved?;
            }
        } else {
            saved?;
        }
        revoked
    }
}

async fn cleanup(state: &GatewayState, host: &str, port: u16) -> bool {
    match state.tailscale.serve_ownership(host, port).await {
        Ok(Route::None) => true,
        Ok(Route::Ours) => {
            state.tailscale.disable_port_443_serve().await.is_ok()
                && matches!(
                    state.tailscale.serve_ownership(host, port).await,
                    Ok(Route::None)
                )
        }
        _ => false,
    }
}

pub async fn restore_mobile_access(state: &GatewayState) -> Result<(), GatewayError> {
    if supported(state) {
        let mut guard = state.mobile_files.control.lock().await;
        if guard.is_none() {
            *guard = Some(MobileControl::load(state).await?);
        }
    }
    Ok(())
}

pub async fn shutdown_mobile_access(state: &GatewayState) -> Result<(), GatewayError> {
    if supported(state) {
        restore_mobile_access(state).await?;
        let mut guard = state.mobile_files.control.lock().await;
        if let Some(control) = guard.as_mut()
            && control.prefs.auto_close
            && control.prefs.mapping.is_some()
        {
            control.disable(state, &mut json!({})).await?;
        }
    }
    Ok(())
}

pub(super) async fn execute(state: &GatewayState, cmd: Command) -> Result<Value, GatewayError> {
    restore_mobile_access(state).await?;
    let mut guard = state.mobile_files.control.lock().await;
    let control = guard.as_mut().ok_or_else(internal)?;
    let mut view = json!({"status":"unchecked","mapped":false});
    let auth = state.auth.clone();
    let op = match cmd {
        Command::Pair | Command::Revoke { .. } | Command::RevokeAll => Some(cmd),
        other => {
            if control.change(state, other, &mut view).await.is_err() {
                view["problem"] = json!("requestFailed");
            }
            None
        }
    };
    let p = &control.prefs;
    let origin = p.mapping.as_ref().map(|m| m.origin.clone());
    if view["status"] == "unchecked" {
        view["origin"] = json!(origin);
        view["mapped"] = json!(p.enabled);
    } else if view.get("origin").is_none() {
        view["origin"] = Value::Null;
    }
    view["enabled"] = json!(p.enabled);
    view["autoClose"] = json!(p.auto_close);
    view["fileMode"] = json!(p.file_mode);
    view["project"] = json!(p.project);
    view["folders"] = json!(p.folders);
    let active = origin.filter(|_| p.enabled);
    let files = state.mobile_files.clone();
    blocking(move || sessions::populate(&files, &auth, op, active, view)).await
}
