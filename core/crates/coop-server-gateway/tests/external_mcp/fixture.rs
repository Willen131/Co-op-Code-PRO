//! Shared isolated external MCP integration fixtures
//! No live backend or user state
use coop_mcp::McpOAuthEngine;
use coop_server_gateway::GatewayState;
use coop_server_gateway::auth::{AuthService, random_hex, scoped_cookie_name};
use coop_server_gateway::mobile_files::{MobileFilesConfig, MobileFilesService};
use coop_server_gateway::origin_guard::{OriginGuardConfig, ServerMode};
use coop_server_gateway::tailscale::TailscaleController;
use coop_server_gateway::ws_rpc::{DefaultWsRpcDispatcher, WsRpcHub};
use coop_server_gateway::ws_voice::{DefaultVoiceStreamBackend, DeviceHubProxy, VoiceWsState};
use coop_server_runtime::ServerSecretStore;
use coop_sqlite::SqliteKernel;
use parking_lot::RwLock;
use std::path::PathBuf;
use std::sync::Arc;
pub type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> TestResult<Self> {
        let dir = std::env::temp_dir().join(format!("coop-ext-mcp-{tag}-{}", random_hex(8)));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn build_gateway_state(
    sqlite: Arc<SqliteKernel>,
    dir: &std::path::Path,
    env_id: &str,
    server_port: u16,
) -> TestResult<Arc<GatewayState>> {
    let secrets = Arc::new(ServerSecretStore::new(dir.join("secrets"))?);
    let auth = Arc::new(AuthService::new(
        sqlite,
        secrets,
        scoped_cookie_name(server_port, Some(env_id)),
        None,
        None,
    )?);
    let ws_rpc = Arc::new(WsRpcHub::new(
        Arc::clone(&auth),
        Arc::new(DefaultWsRpcDispatcher),
    ));
    let ws_voice = Arc::new(VoiceWsState {
        auth: Arc::clone(&auth),
        backend: Arc::new(DefaultVoiceStreamBackend::default()),
    });
    Ok(Arc::new(GatewayState {
        environment_id: env_id.to_owned(),
        server_port,
        origin_guard: Arc::new(RwLock::new(OriginGuardConfig {
            server_mode: ServerMode::Desktop,
            ..OriginGuardConfig::default()
        })),
        auth: Arc::clone(&auth),
        ws_rpc,
        ws_voice,
        device_hub: Arc::new(DeviceHubProxy::new(Arc::clone(&auth), None)),
        mobile_files: Arc::new(MobileFilesService::new(MobileFilesConfig::default())),
        tailscale: Arc::new(TailscaleController::system()),
        mcp_oauth: Arc::new(McpOAuthEngine::generate_random(true)),
        mcp_router: None,
        desktop_mobile_token: None,
        desktop_readiness_secret: None,
        mobile_enabled: Arc::new(RwLock::new(false)),
    }))
}
