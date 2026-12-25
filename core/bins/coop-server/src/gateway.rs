//! @layer L4
//! @purpose Assemble per-environment HTTP, WebSocket and MCP services.
//! @invariants All transports share one SQLite owner and one shell store.
//! @public-surface build_gateway_state
use super::*;

fn device_hub_origin(raw:&str,own_port:u16)->Option<String>{
    let port=raw.strip_prefix("http://127.0.0.1:")?.trim_end_matches('/').parse::<u16>().ok()?;
    (port!=0 && port!=own_port).then(||format!("http://127.0.0.1:{port}"))
}

#[cfg(test)]
#[test]
fn device_hub_is_a_distinct_loopback_origin(){
    assert_eq!(device_hub_origin("http://127.0.0.1:8888/",8181).as_deref(),Some("http://127.0.0.1:8888"));
    for raw in ["http://127.0.0.1:8181","http://127.0.0.1:0","http://127.0.0.1:80@remote","http://127.0.0.1:80/path","http://0.0.0.0:88"]{
        assert_eq!(device_hub_origin(raw,8181),None);
    }
}

pub(super) fn build_gateway_state(
    opts: &ServeOptions,
    bootstrap: Option<&BootstrapEnvelope>,
    bound_port: u16,
    sqlite: Arc<SqliteKernel>,
    secrets: Arc<ServerSecretStore>,
    pty_pool: PtySessionPool,
) -> Result<(String, Arc<GatewayState>, Arc<coop_server_gateway::ws_rpc_shell_store::ShellStore>), ServerCliError> {
    let signing_key = secrets
        .get_or_create_random(SERVER_SIGNING_KEY_NAME, SERVER_SIGNING_KEY_BYTES)
        .map_err(|err| ServerCliError::Runtime {
            reason: format!("load signing key: {err}"),
        })?;
    let environment_id = home_compat::load_or_create_environment_id(&opts.home_dir, &secrets)?;
    let bootstrap_token = bootstrap.map(|b| b.desktop_bootstrap_token.clone());
    let bootstrap_secret = bootstrap
        .and_then(BootstrapEnvelope::effective_readiness_secret)
        .map(str::to_owned);
    let previous = scoped_cookie_name(bound_port, Some(&environment_id));
    let cookie_name = match opts.mode {
        ServerCliMode::Desktop => scoped_cookie_name(bound_port, None),
        ServerCliMode::Server if coop_server_gateway::is_loopback_hostname(opts.host.trim_matches(['[', ']'])) =>
            scoped_cookie_name(bound_port, Some(&opts.home_dir.join("userdata").to_string_lossy())),
        ServerCliMode::Server => {
            let suffix = previous.rsplit('_').next().unwrap_or_default();
            format!("coop_session_{suffix}")
        }
    };
    let auth = Arc::new(
        AuthService::new(Arc::clone(&sqlite), secrets, cookie_name.clone(), None, bootstrap_token)
            .and_then(|svc| svc.with_previous_cookie(previous).with_bootstrap_secret(bootstrap_secret))
            .map_err(|err| ServerCliError::Gateway { reason: err.to_string() })?,
    );
    let server_mode = match opts.mode {
        ServerCliMode::Desktop => ServerMode::Desktop,
        ServerCliMode::Server => ServerMode::Web,
    };
    let origin_cfg = OriginGuardConfig {
        server_mode,
        bind_host: opts.host.clone(),
        bound_port: Some(bound_port),
        desktop_mobile_access: false,
        ..OriginGuardConfig::default()
    };
    let cwd = std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| opts.home_dir.display().to_string());
    let mobile_files = Arc::new(MobileFilesService::new(MobileFilesConfig::default()));
    let attachments = coop_server_gateway::attachments::AttachmentStore::open(&opts.home_dir)
        .map_err(|err| ServerCliError::Gateway { reason: err.to_string() })?;
    let live_rpc = LiveWsRpcDispatcher::new(
        LiveWsRpcConfig {
            environment_id: environment_id.clone(),
            home_dir: opts.home_dir.clone(),
            cwd,
            server_mode,
            bind_host: opts.host.clone(),
            cookie_name,
        },
        sqlite,
        pty_pool,
    ).with_mobile_files(Arc::clone(&mobile_files)).with_attachments(Arc::new(attachments));
    let shell = live_rpc.shell_store();
    let speech = DefaultVoiceStreamBackend::new(&opts.home_dir, live_rpc.settings_store())
        .map_err(|err| ServerCliError::Gateway { reason: err.to_string() })?;
    let ws_rpc = Arc::new(WsRpcHub::new(Arc::clone(&auth), Arc::new(live_rpc)));
    let ws_voice = Arc::new(VoiceWsState {
        auth: Arc::clone(&auth),
        backend: Arc::new(speech),
    });
    let upstream = std::env::var("COOP_CODE_DEVICE_HUB_ORIGIN").ok()
        .and_then(|origin| device_hub_origin(&origin,bound_port));
    let device_hub = Arc::new(DeviceHubProxy::new(Arc::clone(&auth), upstream));
    let tailscale = Arc::new(TailscaleController::system());
    let mcp_oauth = Arc::new(McpOAuthEngine::new(
        signing_key.expose_secret().to_vec(),
        false,
    ));
    let mcp_endpoint = format!("{}/mcp", format_http_origin(&opts.host, bound_port));
    let mcp_router = Some(Arc::new(McpServerRouter::new(McpSessionRegistry::new(
        environment_id.clone(),
        mcp_endpoint,
    ))));
    let state = Arc::new(GatewayState {
        environment_id: environment_id.clone(),
        server_port: bound_port,
        origin_guard: Arc::new(RwLock::new(origin_cfg)),
        auth,
        ws_rpc,
        ws_voice,
        device_hub,
        mobile_files,
        tailscale,
        mcp_oauth,
        mcp_router,
        desktop_mobile_token: bootstrap.filter(|b| b.desktop_mobile_access)
            .and_then(|b| b.desktop_bootstrap_secret.as_deref())
            .and_then(coop_server_gateway::http_desktop_handlers::desktop_mobile_access_token),
        desktop_readiness_secret: bootstrap
            .and_then(BootstrapEnvelope::effective_readiness_secret)
            .map(str::to_owned),
        mobile_enabled: Arc::new(RwLock::new(false)),
    });
    if let Some(router) = &state.mcp_router {
        coop_server_gateway::mcp_tools::register_services(router, &state, Some(Arc::clone(&shell)));
    }
    Ok((environment_id, state, shell))
}
