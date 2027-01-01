//! Resolve desktop bootstrap options and bind gateway and external MCP listeners.
//! External MCP always uses IPv4 loopback and never falls back to another port.
use super::*;
use coop_server_gateway::external_mcp::{ExternalMcpConfig, ExternalMcpContext, control};
use coop_server_gateway::ws_rpc_shell_store::ShellStore;

pub(super) struct ExternalMcpBinding {
    listener: Option<TcpListener>,
    config: ExternalMcpConfig,
}

impl ExternalMcpBinding {
    pub(super) async fn bind(
        requested: Option<u16>,
        token: Option<OsString>,
        desktop: bool,
    ) -> Result<Option<Self>, ServerCliError> {
        Self::resolve(
            requested,
            token,
            desktop,
            std::env::var_os("COOP_EXTERNAL_MCP_PORT"),
        )
        .await
    }

    async fn resolve(
        requested: Option<u16>,
        token: Option<OsString>,
        desktop: bool,
        configured: Option<OsString>,
    ) -> Result<Option<Self>, ServerCliError> {
        if let Some(port) = requested {
            return Self::bind_port(port, true, token).await.map(Some);
        }
        let automatic = match configured {
            Some(value) => match value.to_str().and_then(|s| s.trim().parse::<u16>().ok()) {
                Some(0) => return Ok(None),
                Some(port) => Some(port),
                None => {
                    tracing::warn!("invalid COOP_EXTERNAL_MCP_PORT, external MCP disabled");
                    return Ok(None);
                }
            },
            None => None,
        };
        if desktop {
            // Desktop preferences, including a saved disable, are authoritative.
            // Keep the configuration available for the authenticated settings API.
            let mut config = Self::config(token)?;
            if let Some(port) = automatic {
                config.enabled = true;
                config.port = port;
            }
            return Ok(Some(Self {
                listener: None,
                config,
            }));
        }
        match automatic {
            Some(port) => Self::bind_port(port, false, token).await.map(Some),
            None => Ok(None),
        }
    }

    fn config(token: Option<OsString>) -> Result<ExternalMcpConfig, ServerCliError> {
        let static_bearer_token = token
            .map(|raw| {
                raw.into_string().map_err(|_| ServerCliError::Bootstrap {
                    reason: "COOP_EXTERNAL_MCP_TOKEN must be valid UTF-8".into(),
                })
            })
            .transpose()?
            .filter(|value| !value.trim().is_empty());
        let allowed_roots =
            std::env::var_os("COOP_EXTERNAL_MCP_ROOTS").map_or_else(Vec::new, |raw| {
                std::env::split_paths(&raw)
                    .filter(|path| !path.as_os_str().is_empty())
                    .collect()
            });
        Ok(ExternalMcpConfig {
            static_bearer_token,
            allowed_roots,
            ..Default::default()
        })
    }

    async fn bind_port(
        port: u16,
        explicit: bool,
        token: Option<OsString>,
    ) -> Result<Self, ServerCliError> {
        let mut config = Self::config(token)?;
        let addr = SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, port));
        let listener = match TcpListener::bind(addr).await {
            Ok(listener) => Some(listener),
            Err(err) if !explicit => {
                tracing::warn!(%addr, %err, "automatic external MCP binding unavailable");
                None
            }
            Err(err) => {
                return Err(ServerCliError::Bootstrap {
                    reason: format!("cannot bind --external-mcp-port at {addr}: {err}"),
                });
            }
        };
        let port = match &listener {
            Some(listener) => listener
                .local_addr()
                .map_err(|source| ServerCliError::Io {
                    op: "read external MCP address",
                    source,
                })?
                .port(),
            None => port,
        };
        config.port = port;
        config.enabled = true;
        Ok(Self { listener, config })
    }

    pub(super) async fn install(
        self,
        env_id: String,
        state: Arc<GatewayState>,
        shell: Arc<ShellStore>,
    ) -> Option<Arc<control::Registration>> {
        if self.listener.is_none()
            && (state.origin_guard.read().server_mode != ServerMode::Desktop
                || (!self.config.enabled && state.desktop_mobile_token.is_none()))
        {
            return None;
        }
        let ctx = Arc::new(ExternalMcpContext {
            env_id,
            state,
            shell,
            diet: Default::default(),
            config: Arc::new(self.config),
            access: Default::default(),
            telemetry: Default::default(),
        });
        match control::install(ctx, self.listener).await {
            Ok(registration) => Some(registration),
            Err(err) => {
                tracing::warn!(%err, "could not configure external MCP");
                None
            }
        }
    }
}

pub(super) fn apply_bootstrap(opts: &mut ServeOptions, env: &BootstrapEnvelope) {
    if !env.host.trim().is_empty() {
        opts.host = env.host.clone();
    }
    opts.port = env.port;
    if env.allow_port_fallback {
        opts.allow_port_fallback = true;
    }
    if let Some(ref dir) = env.static_assets_dir
        && !dir.trim().is_empty()
    {
        opts.static_assets_dir = Some(PathBuf::from(dir.trim()));
    }
    if let Some(ref home) = env.coop_home
        && !home.as_os_str().is_empty()
    {
        opts.home_dir = home.clone();
    }
    if env.mode.eq_ignore_ascii_case("desktop") {
        opts.mode = ServerCliMode::Desktop;
    } else if env.mode.eq_ignore_ascii_case("server") {
        opts.mode = ServerCliMode::Server;
    }
    if env.tailscale_serve_enabled {
        opts.share = true;
    }
}

pub(crate) async fn bind_listener(
    ip: IpAddr,
    port: u16,
    allow_port_fallback: bool,
) -> Result<(TcpListener, u16), ServerCliError> {
    let bind_addr = SocketAddr::new(ip, port);
    let listener = match TcpListener::bind(bind_addr).await {
        Ok(listener) => listener,
        Err(err) if err.kind() == io::ErrorKind::AddrInUse && allow_port_fallback && port != 0 => {
            tracing::warn!(
                host = %ip,
                requested_port = port,
                "requested port is in use; falling back to ephemeral port 0"
            );
            TcpListener::bind(SocketAddr::new(ip, 0))
                .await
                .map_err(|fallback_err| ServerCliError::Io {
                    op: "bind fallback tcp listener",
                    source: fallback_err,
                })?
        }
        Err(err) => {
            return Err(ServerCliError::Io {
                op: "bind tcp listener",
                source: err,
            });
        }
    };
    let bound_port = listener
        .local_addr()
        .map_err(|err| ServerCliError::Io {
            op: "read bound address",
            source: err,
        })?
        .port();
    Ok((listener, bound_port))
}

pub(super) fn checked_bind_ip(opts: &ServeOptions) -> Result<IpAddr, ServerCliError> {
    let ip = parse_bind_ip(&opts.host).map_err(|reason| ServerCliError::Bootstrap { reason })?;
    if (opts.bootstrap_fd.is_some() || opts.mode == ServerCliMode::Desktop)
        && ip != IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
    {
        return Err(ServerCliError::Bootstrap {
            reason: "desktop supervision requires 127.0.0.1".into(),
        });
    }
    Ok(ip)
}

#[test]
fn desktop_binding_is_exact_and_server_can_opt_in_to_lan() -> Result<(), String> {
    let CliCommand::Serve(mut opts) = parse_args(&["serve", "--host", "0.0.0.0"])? else {
        return Err("expected serve".into());
    };
    assert!(checked_bind_ip(&opts).is_ok());
    opts.bootstrap_fd = Some(crate::cli::BootstrapFd::Stdin);
    assert!(checked_bind_ip(&opts).is_err());
    opts.bootstrap_fd = None;
    opts.mode = ServerCliMode::Desktop;
    for invalid in ["::1", "127.0.0.2", "0.0.0.0"] {
        opts.host = invalid.into();
        assert!(checked_bind_ip(&opts).is_err());
    }
    opts.host = "127.0.0.1".into();
    assert!(checked_bind_ip(&opts).is_ok());
    Ok(())
}

#[tokio::test]
async fn desktop_default_is_dormant_and_server_requires_explicit_enablement() -> Result<(), String>
{
    let desktop = ExternalMcpBinding::resolve(None, None, true, None)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("desktop settings unavailable")?;
    assert!(!desktop.config.enabled);
    assert_eq!(desktop.config.port, 3774);
    assert!(desktop.listener.is_none());
    for (desktop, value) in [
        (false, None),
        (true, Some("0")),
        (false, Some("0")),
        (true, Some("bad")),
    ] {
        assert!(
            ExternalMcpBinding::resolve(None, None, desktop, value.map(OsString::from))
                .await
                .map_err(|e| e.to_string())?
                .is_none()
        );
    }
    let configured = ExternalMcpBinding::resolve(None, None, true, Some("3874".into()))
        .await
        .map_err(|e| e.to_string())?
        .ok_or("configured desktop unavailable")?;
    assert!(configured.config.enabled);
    assert_eq!(configured.config.port, 3874);
    assert!(configured.listener.is_none());
    Ok(())
}

#[tokio::test]
async fn explicit_external_listener_is_strict_and_loopback_only() -> Result<(), String> {
    let CliCommand::ServeWithExternalMcp(_, port) =
        parse_args(&["serve", "--external-mcp-port", "0"])?
    else {
        return Err("external port missing".into());
    };
    assert!(parse_args(&["serve", "--external-mcp-port", "65536"]).is_err());
    let binding = ExternalMcpBinding::bind(Some(port), None, false)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("external listener disabled")?;
    let address = binding
        .listener
        .as_ref()
        .ok_or("missing listener")?
        .local_addr()
        .map_err(|e| e.to_string())?;
    assert_eq!(address.ip(), IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
    assert_eq!(address.port(), binding.config.port);
    assert!(
        ExternalMcpBinding::bind(Some(address.port()), None, false)
            .await
            .is_err()
    );
    let pending = ExternalMcpBinding::bind_port(address.port(), false, None)
        .await
        .map_err(|e| e.to_string())?;
    assert!(pending.listener.is_none());
    assert_eq!(pending.config.port, address.port());
    assert!(pending.config.enabled);
    Ok(())
}
