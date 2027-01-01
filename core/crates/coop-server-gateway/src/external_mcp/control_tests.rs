//! Validate serialized desktop settings and Funnel port constraints.
//! No system commands or real data.

use super::*;
use crate::tailscale::{TailscaleCommandOutput, TailscaleCommandRunner, TailscaleController};
use std::{pin::Pin, time::Duration};

#[test]
fn preferences_are_private_and_round_trip() -> Result<(), serde_json::Error> {
    let prefs = Preferences {
        listener_enabled: true,
        workspace_mode: Mode::Folders,
        ..Preferences::default()
    };
    let value = serde_json::to_value(&prefs)?;
    assert_eq!(
        value,
        json!({
            "listenerEnabled":true, "workspaceMode":"folders", "folders":[],
            "funnelEnabled":false, "funnelPort":8443, "autoCloseFunnel":true,
        })
    );
    let restored: Preferences = serde_json::from_value(value.clone())?;
    assert_eq!(serde_json::to_value(restored)?, value);
    Ok(())
}

#[test]
fn funnel_ports_exclude_mobile_serve_and_arbitrary_ports() {
    for port in [0, 443, 3774, 8444, u16::MAX] {
        assert!(validate_port(port).is_err());
    }
    for port in [8443, 10000] {
        assert!(validate_port(port).is_ok());
    }
}

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

struct Routes(parking_lot::Mutex<Value>);

impl TailscaleCommandRunner for Routes {
    fn run<'a>(
        &'a self,
        args: &'a [&'a str],
        _: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<TailscaleCommandOutput, GatewayError>> + Send + 'a>>
    {
        Box::pin(async move {
            let stdout = match args {
                ["status", "--json"] => json!({"BackendState":"Running",
                    "Self":{"DNSName":"pc.tail.ts.net.","CapMap":{"https":[]}}})
                .to_string(),
                ["serve", "status", "--json"] => self.0.lock().to_string(),
                ["funnel", "--https=8443", "--set-path=/", "off"] => {
                    let mut config = self.0.lock();
                    for key in ["Web", "AllowFunnel"] {
                        config[key]
                            .as_object_mut()
                            .ok_or_else(invalid)?
                            .remove("pc.tail.ts.net:8443");
                    }
                    String::new()
                }
                _ => panic!("unexpected Tailscale command {args:?}"),
            };
            Ok(TailscaleCommandOutput {
                status_code: 0,
                stdout,
                stderr: String::new(),
            })
        })
    }
}

struct Home(PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fixture(routes: Arc<Routes>, port: u16) -> TestResult<(Home, Control, Runtime)> {
    use crate::auth::{AuthService, random_hex};
    use crate::external_mcp::ExternalMcpConfig;
    use crate::mobile_files::{MobileFilesConfig, MobileFilesService};
    use crate::ws_rpc::{DefaultWsRpcDispatcher, WsRpcHub};
    use crate::ws_rpc_shell_store::ShellStore;
    use crate::ws_voice::{DefaultVoiceStreamBackend, DeviceHubProxy, VoiceWsState};
    use coop_server_runtime::ServerSecretStore;
    use coop_sqlite::SqliteKernel;
    let home = Home(std::env::temp_dir().join(format!("mcp-routes-{}", random_hex(12))));
    std::fs::create_dir_all(home.0.join("userdata"))?;
    let sqlite = Arc::new(SqliteKernel::open(&home.0.join("userdata/test.sqlite"))?);
    let auth = Arc::new(AuthService::new(
        sqlite.clone(),
        Arc::new(ServerSecretStore::new(home.0.join("secrets"))?),
        "test",
        None,
        None,
    )?);
    let state = Arc::new(GatewayState {
        environment_id: "test".into(),
        server_port: 3773,
        origin_guard: Default::default(),
        ws_rpc: Arc::new(WsRpcHub::new(
            auth.clone(),
            Arc::new(DefaultWsRpcDispatcher),
        )),
        ws_voice: Arc::new(VoiceWsState {
            auth: auth.clone(),
            backend: Arc::new(DefaultVoiceStreamBackend::default()),
        }),
        device_hub: Arc::new(DeviceHubProxy::new(auth.clone(), None)),
        auth,
        mobile_files: Arc::new(MobileFilesService::new(MobileFilesConfig::default())),
        tailscale: Arc::new(TailscaleController::new(routes.clone())),
        mcp_oauth: Arc::new(coop_mcp::McpOAuthEngine::generate_random(true)),
        mcp_router: None,
        desktop_mobile_token: Some(random_hex(32)),
        desktop_readiness_secret: None,
        mobile_enabled: Default::default(),
    });
    let ctx = Arc::new(ExternalMcpContext {
        env_id: "test".into(),
        state,
        shell: Arc::new(ShellStore::new(sqlite, home.0.clone())),
        config: Arc::new(ExternalMcpConfig {
            port,
            ..Default::default()
        }),
        diet: Default::default(),
        access: Default::default(),
        telemetry: Default::default(),
    });
    let file = home.0.join("userdata/external-mcp-access.json");
    let (mut control, rt) = lifecycle::controller(ctx, file, Preferences::default());
    control.funnel = TailscaleFunnelController::new(routes);
    Ok((home, control, rt))
}

fn config(port: u16) -> Value {
    json!({
        "Web":{
            "pc.tail.ts.net:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:3773"}}},
            "pc.tail.ts.net:8443":{"Handlers":{"/":{"Proxy":format!("http://127.0.0.1:{port}")}}}
        },
        "AllowFunnel":{"pc.tail.ts.net:8443":true}
    })
}

#[tokio::test]
async fn detect_preserves_saved_ownership_even_when_route_is_missing() -> TestResult {
    let socket = TcpListener::bind("127.0.0.1:0").await?;
    let port = socket.local_addr()?.port();
    let routes = Arc::new(Routes(Default::default()));
    let (_home, control, mut rt) = fixture(routes.clone(), port)?;
    control.start(&mut rt, Some(socket)).await?;
    let prefs = Preferences {
        listener_enabled: true,
        funnel_enabled: true,
        ..Default::default()
    };
    control.save(&mut rt, prefs).await?;
    let before = std::fs::read(&control.file)?;
    control.change(&mut rt, Command::Detect).await?;
    assert_eq!(rt.checks.listener, "ready");
    assert_eq!(rt.checks.funnel, "disabled");
    assert!(rt.prefs.funnel_enabled);
    assert_eq!(std::fs::read(&control.file)?, before);
    *routes.0.lock() = config(port);
    rt.prefs.funnel_enabled = false;
    control.change(&mut rt, Command::Detect).await?;
    assert!(!rt.prefs.funnel_enabled);
    assert_eq!(control.configure(&mut rt, 8443).await?, Route::Other);
    control.disable(&mut rt).await?;
    assert_eq!(*routes.0.lock(), config(port));
    rt.stop().await;
    Ok(())
}

#[tokio::test]
async fn failed_funnel_cleanup_does_not_expose_a_restored_listener() -> TestResult {
    let socket = TcpListener::bind("127.0.0.1:0").await?;
    let addr = socket.local_addr()?;
    let other = if addr.port() == 3775 { 3776 } else { 3775 };
    let routes = Arc::new(Routes(parking_lot::Mutex::new(config(other))));
    let (_home, control, mut rt) = fixture(routes.clone(), addr.port())?;
    control
        .save(
            &mut rt,
            Preferences {
                listener_enabled: true,
                funnel_enabled: true,
                auto_close_funnel: true,
                ..Default::default()
            },
        )
        .await?;
    control.restore(&mut rt, Some(socket)).await?;
    assert!(!rt.running());
    assert!(rt.prefs.funnel_enabled);
    assert_eq!(*routes.0.lock(), config(other));
    assert!(TcpListener::bind(addr).await.is_ok());
    assert!(control.set_listener(&mut rt, true).await.is_err());
    assert!(!rt.running());
    *routes.0.lock() = config(addr.port());
    control.set_listener(&mut rt, true).await?;
    assert!(rt.running());
    assert!(!rt.prefs.funnel_enabled);
    rt.stop().await;
    Ok(())
}

#[tokio::test]
async fn restore_removes_only_recorded_auto_close_proxy_and_persists_cleanup() -> TestResult {
    let routes = Arc::new(Routes(parking_lot::Mutex::new(config(3774))));
    let (_home, control, mut rt) = fixture(routes.clone(), 3774)?;
    let mobile = routes.0.lock()["Web"]["pc.tail.ts.net:443"].clone();
    for (enabled, auto_close, target) in [
        (false, true, 3774),
        (true, false, 3774),
        (true, true, 3775),
        (true, true, 3774),
    ] {
        *routes.0.lock() = config(target);
        let prefs = Preferences {
            funnel_enabled: enabled,
            auto_close_funnel: auto_close,
            ..Default::default()
        };
        control.save(&mut rt, prefs).await?;
        control.restore(&mut rt, None).await?;
        let removed = enabled && auto_close && target == 3774;
        let saved = Preferences::load(control.ctx.clone(), &control.file).await?;
        assert_eq!(saved.funnel_enabled, enabled && !removed);
        assert_eq!(rt.prefs.funnel_enabled, saved.funnel_enabled);
        assert_eq!(routes.0.lock()["Web"]["pc.tail.ts.net:443"], mobile);
        assert_eq!(
            routes.0.lock()["Web"]["pc.tail.ts.net:8443"].is_null(),
            removed
        );
    }
    Ok(())
}

#[tokio::test]
async fn failed_grant_write_keeps_all_tokens_until_atomic_retry() -> TestResult {
    use coop_mcp::registry::sha256_hex;
    let (_home, control, mut rt) = fixture(Arc::new(Routes(Default::default())), 3774)?;
    let ctx = &control.ctx;
    let file = ctx
        .shell
        .home_dir()
        .join("userdata/external-mcp-grants.json");
    let grant = |id: &str| json!({"id":id, "name":"same", "level":"auto","expiresAtMs":u64::MAX});
    let rows = json!({
        "clients":{
            (sha256_hex("a")):grant("one"),
            (sha256_hex("b")):grant("one"),
            (sha256_hex("c")):grant("two")
        },
        "disabled_static":[sha256_hex("disabled")]
    });
    persist_json_atomic_safe(&file, &rows)?;
    assert_eq!(grants::clients(ctx).len(), 3);
    let backup = file.with_extension("original");
    std::fs::rename(&file, &backup)?;
    std::fs::create_dir(&file)?;
    let revoke = || Command::RevokeClient {
        client_id: "one".into(),
    };
    assert!(control.change(&mut rt, revoke()).await.is_err());
    assert_eq!(grants::clients(ctx).len(), 3);
    std::fs::remove_dir(&file)?;
    std::fs::rename(&backup, &file)?;
    control.change(&mut rt, revoke()).await?;
    for token in ["a", "b", "c"] {
        let owner = format!("external:{}", sha256_hex(token));
        assert_eq!(grants::active_namespace(ctx, &owner), token == "c");
    }
    assert!(!grants::authorized(ctx, "disabled", true));
    let saved: Value = serde_json::from_slice(&std::fs::read(&file)?)?;
    assert_eq!(saved["clients"], json!({(sha256_hex("c")):grant("two")}));
    Ok(())
}
