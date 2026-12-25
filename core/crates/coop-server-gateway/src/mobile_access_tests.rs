use super::*;
use crate::auth::{AuthService, random_hex};
use crate::mobile_files::{MobileFilesConfig, MobileFilesService};
use crate::origin_guard::OriginGuardConfig;
use crate::tailscale::{TailscaleCommandOutput, TailscaleCommandRunner, TailscaleController};
use crate::ws_rpc::{DefaultWsRpcDispatcher, WsRpcHub};
use crate::ws_voice::{DefaultVoiceStreamBackend, DeviceHubProxy, VoiceWsState};
use coop_mcp::McpOAuthEngine;
use coop_server_runtime::ServerSecretStore;
use coop_sqlite::SqliteKernel;
use parking_lot::RwLock;
use std::{
    path::PathBuf,
    pin::Pin,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

struct Dir(PathBuf);
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
struct Serve(AtomicBool);

impl TailscaleCommandRunner for Serve {
    fn run<'a>(
        &'a self,
        args: &'a [&'a str],
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<TailscaleCommandOutput, GatewayError>> + Send + 'a>>
    {
        Box::pin(async move {
            assert!(timeout <= Duration::from_secs(10));
            let stdout = match args {
                ["status", "--json"] => {
                    r#"{"BackendState":"Running","Self":{"DNSName":"Pc.tail.ts.net.","UserID":1,"CapMap":{"https":[]}},"User":{"1":{"LoginName":"A@EXAMPLE.COM"}}}"#
                }
                ["serve", "status", "--json"] if self.0.load(Ordering::SeqCst) => {
                    r#"{"Web":{"pc.tail.ts.net:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:4567"}}}}}"#
                }
                ["serve", "status", "--json"] => "null",
                ["serve", "--bg", "--https=443", "http://127.0.0.1:4567"] => {
                    self.0.store(true, Ordering::SeqCst);
                    ""
                }
                ["serve", "--https=443", "--set-path=/", "off"] => {
                    self.0.store(false, Ordering::SeqCst);
                    ""
                }
                _ => {
                    return Err(GatewayError::BadRequest {
                        reason: "unexpected command".into(),
                    });
                }
            };
            Ok(TailscaleCommandOutput {
                status_code: 0,
                stdout: stdout.to_owned(),
                stderr: String::new(),
            })
        })
    }
}

fn state(dir: &Dir, serve: Arc<Serve>) -> TestResult<Arc<GatewayState>> {
    let auth = Arc::new(AuthService::new(
        Arc::new(SqliteKernel::open(&dir.0.join("test.sqlite"))?),
        Arc::new(ServerSecretStore::new(dir.0.join("userdata/secrets"))?),
        "test",
        None,
        None,
    )?);
    Ok(Arc::new(GatewayState {
        environment_id: "test".into(),
        server_port: 4567,
        origin_guard: Arc::new(RwLock::new(OriginGuardConfig::default())),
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
        tailscale: Arc::new(TailscaleController::new(serve)),
        mcp_oauth: Arc::new(McpOAuthEngine::generate_random(true)),
        mcp_router: None,
        desktop_mobile_token: Some("a".repeat(64)),
        desktop_readiness_secret: None,
        mobile_enabled: Arc::new(RwLock::new(false)),
    }))
}

async fn command(s: &Arc<GatewayState>, body: Value) -> TestResult<Value> {
    let mut ext = Extensions::new();
    ext.insert(ConnectInfo("127.0.0.1:4321".parse::<SocketAddr>()?));
    let mut headers = HeaderMap::new();
    headers.insert("host", "127.0.0.1:4567".parse()?);
    headers.insert(AUTHORIZATION, format!("Bearer {}", "a".repeat(64)).parse()?);
    let resp = desktop_mobile_access(State(s.clone()), ext, headers, Json(body)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["cache-control"], "no-store");
    Ok(serde_json::from_slice(
        &axum::body::to_bytes(resp.into_body(), 65536).await?,
    )?)
}

#[tokio::test]
async fn mobile_commands_control_roots_pairing_and_revocation() -> TestResult {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../target/tmp");
    std::fs::create_dir_all(&root)?;
    let dir = Dir(root.join(random_hex(10)));
    std::fs::create_dir(&dir.0)?;
    let project = dir.0.join("project");
    let shared = dir.0.join("shared");
    std::fs::create_dir(&project)?;
    std::fs::create_dir(&shared)?;
    let serve = Arc::new(Serve::default());
    let s = state(&dir, serve.clone())?;
    let mut headers = HeaderMap::new();
    headers.insert("host", "127.0.0.1:4567".parse()?);
    let mut ext = Extensions::new();
    ext.insert(ConnectInfo("127.0.0.1:4321".parse::<SocketAddr>()?));
    let attempt = |ext, headers| {
        desktop_mobile_access(
            State(s.clone()),
            ext,
            headers,
            Json(json!({"action":"enable"})),
        )
    };
    assert_eq!(
        attempt(ext.clone(), headers.clone()).await.status(),
        StatusCode::UNAUTHORIZED
    );
    headers.insert(AUTHORIZATION, format!("Bearer {}", "a".repeat(64)).parse()?);
    assert_eq!(
        attempt(Extensions::new(), headers.clone()).await.status(),
        StatusCode::FORBIDDEN
    );
    headers.insert("x-forwarded-proto", "https".parse()?);
    assert_eq!(attempt(ext, headers).await.status(), StatusCode::FORBIDDEN);
    assert!(!serve.0.load(Ordering::SeqCst));
    assert_eq!(
        desktop_mobile_access_token("test-secret").as_deref(),
        Some("46b713a51ee668eca44bdb499ae8a0380686781c4d55157d644a83e4e091b18f")
    );
    assert_eq!(
        command(&s, json!({"action":"pair"})).await?["problem"],
        "requestFailed"
    );
    assert_eq!(
        command(&s, json!({"action":"detect"})).await?["status"],
        "available"
    );
    assert!(!serve.0.load(Ordering::SeqCst));
    assert_eq!(
        command(&s, json!({"action":"enable"})).await?["enabled"],
        true
    );
    assert!(serve.0.load(Ordering::SeqCst));
    assert_eq!(
        s.origin_guard.read().paired_mobile_login.as_deref(),
        Some("a@example.com")
    );
    let mut peer = Extensions::new();
    peer.insert(ConnectInfo("127.0.0.1:4321".parse::<SocketAddr>()?));
    let mut mobile = HeaderMap::new();
    mobile.insert("host", "pc.tail.ts.net".parse()?);
    mobile.insert("origin", "https://pc.tail.ts.net".parse()?);
    mobile.insert("x-forwarded-proto", "https".parse()?);
    assert!(!phone_transport(&s, &peer, &mobile));
    mobile.insert("tailscale-user-login", "a@example.com".parse()?);
    assert!(phone_transport(&s, &peer, &mobile));
    command(&s, json!({"action":"project","path":project})).await?;
    command(&s, json!({"action":"addFolder","path":shared})).await?;
    command(&s, json!({"action":"fileMode","mode":"folders"})).await?;
    let roots = MobileFileRequest::Roots {
        root: None,
        path: None,
    };
    assert_eq!(
        s.mobile_files.handle_request(roots.clone()).await?,
        MobileFileResponse::Json(
            json!({"entries":[{"name":project,"directory":true},{"name":shared,"directory":true}]})
        )
    );
    command(&s, json!({"action":"removeFolder","path":shared})).await?;
    assert_eq!(
        s.mobile_files.handle_request(roots).await?,
        MobileFileResponse::Json(json!({"entries":[{"name":project,"directory":true}]}))
    );
    let previous = command(&s, json!({"action":"pair"})).await?;
    let pair = command(&s, json!({"action":"pair"})).await?;
    let token = pair["pairing"]["url"]
        .as_str()
        .and_then(|url| url.strip_prefix("https://pc.tail.ts.net/pair#token="))
        .ok_or("pairing URL")?;
    let now = unix_now_secs();
    let stale = previous["pairing"]["url"]
        .as_str()
        .and_then(|v| v.split_once("#token="))
        .ok_or("previous link")?
        .1;
    assert!(
        s.auth
            .exchange_pairing_credential(
                stale,
                None,
                "POST",
                "https://pc.tail.ts.net/api/auth/browser-session",
                now
            )
            .is_err()
    );
    let (_, phone) = s.auth.exchange_pairing_credential(
        token,
        None,
        "POST",
        "https://pc.tail.ts.net/api/auth/browser-session",
        now,
    )?;
    let (_, other) =
        s.auth
            .issue_session("admin", vec![], "browser-session-cookie", None, false, now)?;
    let socket = s.mobile_files.track_mobile_session(&phone.sid);
    let view = command(&s, json!({"action":"revoke","sessionId":other.sid})).await?;
    assert_eq!(view["devices"][0]["sessionId"], phone.sid);
    assert_eq!(view["devices"][0]["issuedAt"], now * 1000);
    assert_eq!(view["devices"][0]["connected"], true);
    drop(socket);
    assert_eq!(
        command(&s, json!({"action":"status"})).await?["devices"][0]["connected"],
        false
    );
    assert_eq!(
        command(&s, json!({"action":"revoke","sessionId":phone.sid})).await?["devices"],
        json!([])
    );
    let (_, second) = s.auth.issue_session(
        "mobile-access",
        vec![],
        "browser-session-cookie",
        None,
        false,
        now,
    )?;
    assert_eq!(
        command(&s, json!({"action":"revokeAll"})).await?["devices"],
        json!([])
    );
    assert!(s.auth.load_active_session_by_id(&other.sid, now).is_ok());
    assert!(s.auth.load_active_session_by_id(&second.sid, now).is_err());
    command(&s, json!({"action":"autoClose","enabled":false})).await?;
    assert_eq!(
        command(&s, json!({"action":"shutdown"})).await?["enabled"],
        true
    );
    drop(s);
    let s = state(&dir, serve.clone())?;
    restore_mobile_access(&s).await?;
    let restored = command(&s, json!({"action":"status"})).await?;
    assert_eq!(restored["enabled"], true);
    assert_eq!(restored["autoClose"], false);
    assert_eq!(restored["project"], Value::Null);
    assert_eq!(restored["fileMode"], "folders");
    assert_eq!(
        command(&s, json!({"action":"disable"})).await?["enabled"],
        false
    );
    assert!(!serve.0.load(Ordering::SeqCst));
    assert!(!phone_transport(&s, &peer, &mobile));
    Ok(())
}
