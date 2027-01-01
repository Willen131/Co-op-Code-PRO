//! Serialize desktop external MCP configuration and listener lifecycle.
//! Loopback only, durable access changes, ownership checks before Funnel removal.

use super::router::ExternalMcpRouter;
use super::telemetry::{Checks, diagnostic, https_ready, listener_ready};
use super::{ExternalMcpContext, WorkspaceAccess, grants, tools_workspace};
use crate::settings_secrets::persist_json_atomic_safe;
use crate::tailscale_funnel::TailscaleFunnelController;
use crate::{GatewayError, GatewayState, ServeRouteOwnership as Route};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use tokio::net::TcpListener;
use tokio::sync::{Mutex, oneshot};
use tokio::task::{JoinHandle, spawn_blocking};

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
enum Mode {
    #[default]
    Projects,
    Folders,
}

#[derive(Deserialize)]
#[serde(
    tag = "action",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum Command {
    Status,
    Detect,
    ClearLogs,
    RevokeAll,
    RevokeClient { client_id: String },
    Pair { level: String },
    AutoConfigure { port: Option<u16> },
    SetListener { enabled: bool },
    SetAutoClose { enabled: bool },
    SetFunnel { enabled: bool, port: u16 },
    SetWorkspaceMode { mode: Mode },
    AddFolder { path: String },
    RemoveFolder { path: PathBuf },
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct Preferences {
    listener_enabled: bool,
    funnel_enabled: bool,
    funnel_port: u16,
    auto_close_funnel: bool,
    workspace_mode: Mode,
    folders: Vec<PathBuf>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            listener_enabled: false,
            funnel_enabled: false,
            funnel_port: 8443,
            auto_close_funnel: true,
            workspace_mode: Mode::Projects,
            folders: Vec::new(),
        }
    }
}

fn unavailable() -> GatewayError {
    GatewayError::ServiceUnavailable {
        reason: "External MCP control unavailable".into(),
    }
}

fn invalid() -> GatewayError {
    GatewayError::BadRequest {
        reason: "Invalid external MCP access request".into(),
    }
}

fn validate_port(port: u16) -> Result<(), GatewayError> {
    if matches!(port, 8443 | 10000) {
        Ok(())
    } else {
        Err(invalid())
    }
}

impl Preferences {
    async fn load(ctx: Arc<ExternalMcpContext>, file: &Path) -> Result<Self, GatewayError> {
        if ctx.state.desktop_mobile_token.is_none() {
            return Ok(Self {
                listener_enabled: ctx.config.enabled,
                ..Self::default()
            });
        }
        let bytes = match tokio::fs::read(file).await {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => return Err(unavailable()),
        };
        spawn_blocking(move || {
            let mut prefs: Self = match bytes {
                Some(bytes) => serde_json::from_slice(&bytes).map_err(|_| unavailable())?,
                None => Self {
                    listener_enabled: ctx.config.enabled,
                    folders: ctx.config.allowed_roots.clone(),
                    workspace_mode: if ctx.config.allowed_roots.is_empty() {
                        Mode::Projects
                    } else {
                        Mode::Folders
                    },
                    ..Self::default()
                },
            };
            validate_port(prefs.funnel_port)?;
            prefs.folders = prefs
                .folders
                .iter()
                .filter_map(|path| tools_workspace::check_folder(&ctx, path.to_str()?).ok())
                .collect();
            Ok(prefs)
        })
        .await
        .map_err(|_| unavailable())?
    }

    fn publish(&self, ctx: &ExternalMcpContext) {
        *ctx.access.write() = WorkspaceAccess {
            include_folders: matches!(self.workspace_mode, Mode::Folders),
            folders: self.folders.clone(),
        };
    }
}

struct Listener {
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

struct Runtime {
    prefs: Preferences,
    checks: Checks,
    dns: Option<String>,
    listener: Option<Listener>,
}

struct Control {
    ctx: Arc<ExternalMcpContext>,
    file: PathBuf,
    funnel: TailscaleFunnelController,
}

#[path = "lifecycle.rs"]
mod lifecycle;
pub use lifecycle::{Registration, execute, install, shutdown};
impl Control {
    async fn save(&self, rt: &mut Runtime, prefs: Preferences) -> Result<(), GatewayError> {
        let file = self.file.clone();
        let value = serde_json::to_value(&prefs).map_err(|_| unavailable())?;
        spawn_blocking(move || persist_json_atomic_safe(&file, &value))
            .await
            .map_err(|_| unavailable())??;
        prefs.publish(&self.ctx);
        rt.prefs = prefs;
        Ok(())
    }

    async fn start(
        &self,
        rt: &mut Runtime,
        bound: Option<TcpListener>,
    ) -> Result<(), GatewayError> {
        if rt.running() {
            return Ok(());
        }
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, self.ctx.config.port));
        let socket = match bound {
            Some(socket) => socket,
            None => match TcpListener::bind(addr).await {
                Ok(socket) => socket,
                Err(err) => {
                    rt.checks.listener = if err.kind() == std::io::ErrorKind::AddrInUse {
                        "portInUse"
                    } else {
                        "failed"
                    };
                    return Ok(());
                }
            },
        };
        if socket.local_addr().ok() != Some(addr) {
            return Err(invalid());
        }
        let router = ExternalMcpRouter::build(self.ctx.clone());
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(async move {
            let serve = axum::serve(
                socket,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            );
            if let Err(err) = serve
                .with_graceful_shutdown(async move {
                    let _ = stopped.await;
                })
                .await
            {
                tracing::warn!(%err, "External MCP listener failed");
            }
        });
        rt.listener = Some(Listener { stop, task });
        rt.checks.listener = "unchecked";
        Ok(())
    }

    async fn set_listener(&self, rt: &mut Runtime, enabled: bool) -> Result<(), GatewayError> {
        let running = rt.running();
        if enabled {
            if !running && rt.prefs.auto_close_funnel && rt.prefs.funnel_enabled {
                self.disable(rt).await?;
            }
            self.start(rt, None).await?;
            if !rt.running() {
                return Ok(());
            }
        }
        let mut prefs = rt.prefs.clone();
        let cleanup = if !enabled && prefs.funnel_enabled {
            let result = self.remove_owned(prefs.funnel_port).await;
            if result.is_ok() {
                prefs.funnel_enabled = false;
                rt.checks.funnel = "disabled";
            } else {
                rt.checks.funnel = "failed";
            }
            result
        } else {
            Ok(())
        };
        prefs.listener_enabled = enabled;
        if let Err(err) = self.save(rt, prefs).await {
            if !enabled || !running {
                rt.stop().await;
                self.ctx.shell.direct.shutdown(&self.ctx.shell).await?;
            }
            return Err(err);
        }
        if !enabled {
            rt.stop().await;
            self.ctx.shell.direct.shutdown(&self.ctx.shell).await?;
        }
        cleanup
    }

    async fn remove_owned(&self, port: u16) -> Result<(), GatewayError> {
        validate_port(port)?;
        let local = self.ctx.config.port;
        match self.funnel.ownership(port, local).await? {
            Route::None => return Ok(()),
            Route::Ours => self.funnel.disable_funnel(port).await?,
            Route::Other | Route::Public => return Err(unavailable()),
        }
        if self.funnel.ownership(port, local).await? != Route::None {
            return Err(unavailable());
        }
        Ok(())
    }

    async fn disable(&self, rt: &mut Runtime) -> Result<(), GatewayError> {
        if !rt.prefs.funnel_enabled {
            return Ok(());
        }
        let mut prefs = rt.prefs.clone();
        self.remove_owned(prefs.funnel_port).await?;
        prefs.funnel_enabled = false;
        rt.checks.funnel = "disabled";
        rt.checks.https = "disabled";
        self.save(rt, prefs).await
    }

    async fn route(&self, prefs: &Preferences, port: u16) -> Result<Route, GatewayError> {
        let route = self.funnel.ownership(port, self.ctx.config.port).await?;
        // An identical proxy installed outside this controller is still user-managed.
        if route == Route::Ours && !(prefs.funnel_enabled && prefs.funnel_port == port) {
            return Ok(Route::Other);
        }
        Ok(route)
    }

    async fn configure(&self, rt: &mut Runtime, port: u16) -> Result<Route, GatewayError> {
        let local = self.ctx.config.port;
        let route = self.route(&rt.prefs, port).await?;
        if matches!(route, Route::Other | Route::Public) {
            if rt.prefs.funnel_enabled && port != rt.prefs.funnel_port {
                return Err(GatewayError::BadRequest {
                    reason: "Requested Funnel port is in use".into(),
                });
            }
            return Ok(route);
        }
        if rt.prefs.funnel_enabled && port != rt.prefs.funnel_port {
            self.disable(rt).await?;
        }
        if route == Route::None {
            self.funnel.enable_funnel(port, local).await?;
            let installed = self.funnel.ownership(port, local).await;
            if !matches!(installed, Ok(Route::Ours)) {
                self.remove_owned(port).await?;
                return installed;
            }
        }
        let mut prefs = rt.prefs.clone();
        prefs.funnel_enabled = true;
        prefs.funnel_port = port;
        if let Err(err) = self.save(rt, prefs).await {
            if route == Route::None {
                self.remove_owned(port).await?;
            }
            return Err(err);
        }
        Ok(Route::Ours)
    }

    async fn inspect(&self, rt: &mut Runtime, configure: Option<u16>) -> Result<(), GatewayError> {
        let local = self.ctx.config.port;
        let ((), status) =
            tokio::join!(rt.probe_listener(local), self.ctx.state.tailscale.status());
        let prior = (rt.checks.funnel, rt.checks.https);
        rt.dns = rt.checks.update_tailscale(status);
        if rt.checks.tailscale != "ready" {
            return Ok(());
        }
        let route = if let Some(port) = configure {
            if rt.checks.listener != "ready" {
                return Ok(());
            }
            self.configure(rt, port).await
        } else {
            self.route(&rt.prefs, rt.prefs.funnel_port).await
        };
        rt.checks.funnel = match route {
            Ok(Route::None) => "disabled",
            Ok(Route::Other | Route::Public) => "portInUse",
            Ok(Route::Ours) => "ready",
            Err(err @ GatewayError::Tailscale { .. }) => {
                rt.checks.funnel = diagnostic(&err);
                return Ok(());
            }
            Err(err) => {
                if rt.prefs.funnel_enabled {
                    (rt.checks.funnel, rt.checks.https) = prior;
                }
                return Err(err);
            }
        };
        rt.checks.https = if rt.checks.funnel != "ready" || rt.checks.listener != "ready" {
            "disabled"
        } else if let Some(host) = &rt.dns
            && https_ready(host, rt.prefs.funnel_port).await
        {
            "ready"
        } else {
            "failed"
        };
        Ok(())
    }

    async fn workspace(&self, rt: &mut Runtime) -> Result<(), GatewayError> {
        let ctx = self.ctx.clone();
        let available = spawn_blocking(move || tools_workspace::has_workspace(&ctx))
            .await
            .map_err(|_| unavailable())?;
        rt.checks.workspace = if available { "ready" } else { "empty" };
        Ok(())
    }

    async fn change(&self, rt: &mut Runtime, cmd: Command) -> Result<Option<Value>, GatewayError> {
        let ctx = self.ctx.clone();
        let mut prefs = rt.prefs.clone();
        match cmd {
            Command::Status => {}
            Command::ClearLogs => ctx.telemetry.clear(),
            Command::RevokeAll => grants::revoke(ctx, None).await?,
            Command::RevokeClient { client_id } => {
                if client_id.trim().is_empty() {
                    return Err(invalid());
                }
                grants::revoke(ctx, Some(client_id)).await?;
            }
            Command::Pair { level } => {
                if !matches!(
                    level.as_str(),
                    "approval-required"
                        | "auto-accept-edits"
                        | "auto"
                        | "full-access"
                        | "read-only"
                ) {
                    return Err(invalid());
                }
                return spawn_blocking(move || grants::pair(&ctx, &level))
                    .await
                    .map_err(|_| unavailable())?
                    .map(Some);
            }
            Command::SetAutoClose { enabled } => {
                prefs.auto_close_funnel = enabled;
                self.save(rt, prefs).await?;
            }
            Command::SetListener { enabled } => {
                self.set_listener(rt, enabled).await?;
                if enabled {
                    // A dormant listener drops its controller, including the last workspace check.
                    self.workspace(rt).await?;
                    rt.probe_listener(ctx.config.port).await;
                }
            }
            Command::Detect => {
                self.workspace(rt).await?;
                self.inspect(rt, None).await?;
            }
            Command::AutoConfigure { port } => {
                let selected = match port {
                    Some(port) => port,
                    None => prefs.funnel_port,
                };
                validate_port(selected)?;
                self.set_listener(rt, true).await?;
                self.workspace(rt).await?;
                self.inspect(rt, Some(selected)).await?;
            }
            Command::SetFunnel { enabled, port } => {
                validate_port(port)?;
                if enabled {
                    self.inspect(rt, Some(port)).await?;
                } else {
                    if prefs.funnel_port != port {
                        return Err(invalid());
                    }
                    self.disable(rt).await?;
                }
            }
            Command::SetWorkspaceMode { mode } => {
                prefs.workspace_mode = mode;
                self.save(rt, prefs).await?;
                self.workspace(rt).await?;
            }
            Command::AddFolder { path } => {
                let paths = prefs.folders;
                prefs.folders = spawn_blocking(move || {
                    let path = tools_workspace::check_folder(&ctx, &path).map_err(|_| invalid())?;
                    let mut paths = paths;
                    if !paths
                        .iter()
                        .any(|p| crate::workspace_roots::same_path(p, &path))
                    {
                        if paths.len() >= 128 {
                            return Err(invalid());
                        }
                        paths.push(path);
                    }
                    Ok::<_, GatewayError>(paths)
                })
                .await
                .map_err(|_| unavailable())??;
                self.save(rt, prefs).await?;
                self.workspace(rt).await?;
            }
            Command::RemoveFolder { path } => {
                if path.as_os_str().is_empty() {
                    return Err(invalid());
                }
                prefs.folders.retain(|p| p != &path);
                self.save(rt, prefs).await?;
                self.workspace(rt).await?;
            }
        }
        Ok(None)
    }
}

#[path = "listener.rs"]
mod listener;

#[cfg(test)]
#[path = "control_tests.rs"]
mod tests;
