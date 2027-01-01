//! Integration tests for restart-safe pairing lockout, local/funnel isolation, and disk redaction.
//! Isolated temp_dir home with automatic cleanup; zero sleeps, unwrap/expect, or private APIs.

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use coop_mcp::{McpClientRegistration, McpOAuthEngine, oauth::compute_pkce_challenge};
use coop_server_gateway::GatewayState;
use coop_server_gateway::auth::{
    AUTH_RATE_LIMIT_WINDOW_SECS, AuthService, random_hex, scoped_cookie_name, unix_now_secs,
};
use coop_server_gateway::http_routes::GatewayRouter;
use coop_server_gateway::mobile_files::{MobileFilesConfig, MobileFilesService};
use coop_server_gateway::origin_guard::OriginGuardConfig;
use coop_server_gateway::tailscale::TailscaleController;
use coop_server_gateway::ws_rpc::{DefaultWsRpcDispatcher, WsRpcHub};
use coop_server_gateway::ws_voice::{DefaultVoiceStreamBackend, DeviceHubProxy, VoiceWsState};
use coop_server_runtime::ServerSecretStore;
use coop_sqlite::SqliteKernel;
use parking_lot::RwLock;
use reqwest::{Client, StatusCode, Url};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::oneshot;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

const INVALID_MSG: &str = "Invalid, expired or insufficient pairing code.";
const LIMITED_MSG: &str = "Too many pairing code attempts. Wait a minute and try again.";
const REDIRECT_URI: &str = "http://localhost:4332/cb";
const DEV_SECRET: &str = "dev-token-never-persist-pairing";
const BOOTSTRAP_SECRET: &str = "bootstrap-token-never-persist-pairing";
const ROLLING_SECRET: &str = "rolling-secret-never-persist-pairing";

struct TempHome(PathBuf);

impl TempHome {
    fn new(tag: &str) -> TestResult<Self> {
        let base = std::env::temp_dir();
        #[cfg(unix)]
        let base = std::fs::canonicalize(&base).unwrap_or(base);
        let dir = base.join(format!("coop-pairing-{tag}-{}", random_hex(12)));
        std::fs::create_dir_all(dir.join("userdata"))?;
        Ok(Self(dir))
    }

    fn userdata(&self) -> PathBuf {
        self.0.join("userdata")
    }

    fn state_file(&self) -> PathBuf {
        self.userdata().join("pairing-rate-state.json")
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct RunningGateway {
    addr: SocketAddr,
    state: Arc<GatewayState>,
    sqlite: Arc<SqliteKernel>,
    stop_tx: Option<oneshot::Sender<()>>,
    server: Option<tokio::task::JoinHandle<()>>,
}

impl RunningGateway {
    async fn start(home: &TempHome) -> TestResult<Self> {
        let userdata = home.userdata();
        let sqlite = Arc::new(SqliteKernel::open(&userdata.join("statev2.sqlite"))?);
        let secrets = Arc::new(ServerSecretStore::new(userdata.join("secrets"))?);
        let auth = Arc::new(AuthService::new_with_bootstrap(
            Arc::clone(&sqlite),
            secrets,
            scoped_cookie_name(18080, Some("pairing-lockout-test")),
            Some(String::from(DEV_SECRET)),
            Some(String::from(BOOTSTRAP_SECRET)),
            Some(String::from(ROLLING_SECRET)),
        )?);
        let state = Arc::new(GatewayState {
            environment_id: String::from("env-pairing-lockout"),
            server_port: 18080,
            origin_guard: Arc::new(RwLock::new(OriginGuardConfig::default())),
            ws_rpc: Arc::new(WsRpcHub::new(
                Arc::clone(&auth),
                Arc::new(DefaultWsRpcDispatcher),
            )),
            ws_voice: Arc::new(VoiceWsState {
                auth: Arc::clone(&auth),
                backend: Arc::new(DefaultVoiceStreamBackend::default()),
            }),
            device_hub: Arc::new(DeviceHubProxy::new(Arc::clone(&auth), None)),
            auth,
            mobile_files: Arc::new(MobileFilesService::new(MobileFilesConfig::default())),
            tailscale: Arc::new(TailscaleController::system()),
            mcp_oauth: Arc::new(McpOAuthEngine::new(vec![7; 32], false)),
            mcp_router: None,
            desktop_mobile_token: None,
            desktop_readiness_secret: None,
            mobile_enabled: Arc::new(RwLock::new(false)),
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let router = GatewayRouter::build(Arc::clone(&state));
        let server = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(async move {
                let _ = stop_rx.await;
            })
            .await;
        });
        Ok(Self {
            addr,
            state,
            sqlite,
            stop_tx: Some(stop_tx),
            server: Some(server),
        })
    }

    async fn shutdown(mut self) -> TestResult {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.server.take() {
            let _ = handle.await;
        }
        drop(self.state);
        self.sqlite.shutdown()?;
        Ok(())
    }
}

fn no_pool_client() -> TestResult<Client> {
    Ok(Client::builder().pool_max_idle_per_host(0).build()?)
}

#[tokio::test]
async fn restart_prunes_elapsed_locks_and_retired_credentials_without_a_new_guess() -> TestResult {
    let home = TempHome::new("prune")?;
    RunningGateway::start(&home).await?.shutdown().await?;
    let path = home.state_file();
    let fixture = json!({
        "local": {
            "count": 10,
            "credentials": [sha256_hex("expired")],
            "locked_until_secs": unix_now_secs() - 1,
        },
        "funnel": {
            "count": 7,
            "credentials": [sha256_hex("retired")],
            "locked_until_secs": 0,
        }
    });
    std::fs::write(&path, serde_json::to_vec(&fixture)?)?;
    let service = RunningGateway::start(&home).await?;
    let saved: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
    for zone in ["local", "funnel"] {
        assert_eq!(saved[zone]["count"], 0);
        assert_eq!(saved[zone]["locked_until_secs"], 0);
        assert_eq!(saved[zone]["credentials"], json!([]));
    }
    service.shutdown().await
}

fn sha256_hex(input: &str) -> String {
    format!("{:x}", Sha256::digest(input.as_bytes()))
}

async fn submit_pairing_decision(
    client: &Client,
    addr: SocketAddr,
    client_id: &str,
    code: &str,
    funnel_octet: Option<u8>,
) -> TestResult<(StatusCode, Value)> {
    let mut req = client.post(format!("http://{addr}/oauth/mcp/decision"));
    if let Some(n) = funnel_octet {
        req = req
            .header("host", "coop.tail.ts.net")
            .header("tailscale-funnel-request", "1")
            .header("x-forwarded-proto", "https")
            .header("x-forwarded-for", format!("127.0.0.1, 203.0.113.{n}"));
    }
    let body = json!({
        "authorization": {
            "client_id": client_id,
            "redirect_uri": REDIRECT_URI,
            "response_type": "code",
            "code_challenge": compute_pkce_challenge(&"v".repeat(43)),
            "code_challenge_method": "S256"
        },
        "decision": {
            "_tag": "pairing-code",
            "access": "read-only",
            "code": code
        }
    });
    let resp = req.json(&body).send().await?;
    let status = resp.status();
    let payload: Value = resp.json().await?;
    Ok((status, payload))
}

fn assert_redirect_contains_code(status: StatusCode, payload: &Value) -> TestResult {
    assert_eq!(status, StatusCode::OK);
    let redirect = payload["redirectTo"].as_str().ok_or("missing redirectTo")?;
    let parsed = Url::parse(redirect)?;
    assert!(
        parsed
            .query_pairs()
            .any(|(k, v)| k == "code" && !v.is_empty()),
        "redirect URL must carry authorization code: {redirect}"
    );
    Ok(())
}

fn assert_state_file_redacted(
    path: &Path,
    locked_bucket: &str,
    other_bucket: &str,
    pair_id: &str,
    lock_window: (i64, i64),
    forbidden_substrings: &[&str],
) -> TestResult {
    let (lock_before, lock_after) = lock_window;
    let raw = std::fs::read_to_string(path)?;
    for needle in forbidden_substrings {
        assert!(
            !raw.contains(needle),
            "pairing-rate-state.json leaked sensitive token `{needle}`"
        );
    }
    let doc: Value = serde_json::from_str(&raw)?;
    let root = doc
        .as_object()
        .ok_or("state file root must be JSON object")?;
    let root_keys: BTreeSet<&str> = root.keys().map(String::as_str).collect();
    assert_eq!(root_keys, BTreeSet::from(["funnel", "local"]));

    for bucket_name in ["funnel", "local"] {
        let bucket = root
            .get(bucket_name)
            .and_then(Value::as_object)
            .ok_or("bucket must be JSON object")?;
        let keys: BTreeSet<&str> = bucket.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            BTreeSet::from(["count", "credentials", "locked_until_secs"])
        );
    }

    let expected_digest = sha256_hex(pair_id);
    let locked = &doc[locked_bucket];
    assert_eq!(locked["count"], json!(10));
    let locked_until = locked["locked_until_secs"]
        .as_i64()
        .ok_or("missing locked_until_secs")?;
    assert!(
        locked_until >= lock_before + AUTH_RATE_LIMIT_WINDOW_SECS
            && locked_until <= lock_after + AUTH_RATE_LIMIT_WINDOW_SECS,
        "locked_until_secs ({locked_until}) must be within 60s window [{}, {}]",
        lock_before + AUTH_RATE_LIMIT_WINDOW_SECS,
        lock_after + AUTH_RATE_LIMIT_WINDOW_SECS
    );
    assert_eq!(locked["credentials"], json!([expected_digest]));

    let other = &doc[other_bucket];
    assert_eq!(other["count"], json!(0));
    assert_eq!(other["locked_until_secs"], json!(0));
    assert_eq!(other["credentials"], json!([]));
    Ok(())
}

#[tokio::test]
async fn funnel_pairing_lockout_persists_across_rebuild_isolates_local_and_redacts_state()
-> TestResult {
    let home = TempHome::new("funnel")?;
    let client = no_pool_client()?;

    let gw1 = RunningGateway::start(&home).await?;
    let oauth_client = gw1.state.mcp_oauth.register(&McpClientRegistration {
        redirect_uris: vec![String::from(REDIRECT_URI)],
        ..Default::default()
    })?;
    let client_id = oauth_client.client_id;
    let (pair_id, valid_code) = gw1.state.auth.create_pairing_credential(
        "mcp-approval:read-only",
        &[String::from("orchestration:read")],
        600,
        Some("sensitive-pairing-label"),
        unix_now_secs(),
    )?;

    for n in 1u8..=6 {
        let guess = format!("wrong-funnel-guess-{n}");
        let (status, body) =
            submit_pairing_decision(&client, gw1.addr, &client_id, &guess, Some(n)).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["_tag"], "AuthMcpApprovalError");
        assert_eq!(body["message"], INVALID_MSG);
    }
    gw1.shutdown().await?;

    let gw2 = RunningGateway::start(&home).await?;
    let lock_before = unix_now_secs();
    for n in 7u8..=10 {
        let guess = format!("wrong-funnel-guess-{n}");
        let (status, body) =
            submit_pairing_decision(&client, gw2.addr, &client_id, &guess, Some(n)).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["message"], INVALID_MSG);
    }
    let lock_after = unix_now_secs();

    let (status, body) =
        submit_pairing_decision(&client, gw2.addr, &client_id, &valid_code, Some(99)).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["message"], LIMITED_MSG);
    assert_eq!(gw2.state.mcp_oauth.pending_code_count(), 0);

    let code_digest = sha256_hex(&valid_code);
    assert_state_file_redacted(
        &home.state_file(),
        "funnel",
        "local",
        &pair_id,
        (lock_before, lock_after),
        &[
            &valid_code,
            &code_digest,
            &pair_id,
            "wrong-funnel-guess",
            "sensitive-pairing-label",
            "127.0.0.1",
            "203.0.113",
            DEV_SECRET,
            BOOTSTRAP_SECRET,
            ROLLING_SECRET,
            &client_id,
            REDIRECT_URI,
        ],
    )?;
    gw2.shutdown().await?;

    let gw3 = RunningGateway::start(&home).await?;
    let (locked_status, locked_body) =
        submit_pairing_decision(&client, gw3.addr, &client_id, &valid_code, Some(100)).await?;
    assert_eq!(locked_status, StatusCode::BAD_REQUEST);
    assert_eq!(locked_body["message"], LIMITED_MSG);
    assert_eq!(gw3.state.mcp_oauth.pending_code_count(), 0);

    let (local_status, local_body) =
        submit_pairing_decision(&client, gw3.addr, &client_id, &valid_code, None).await?;
    assert_redirect_contains_code(local_status, &local_body)?;
    assert_eq!(gw3.state.mcp_oauth.pending_code_count(), 1);
    gw3.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn local_pairing_lockout_persists_across_rebuild_and_isolates_funnel() -> TestResult {
    let home = TempHome::new("local")?;
    let client = no_pool_client()?;

    let gw1 = RunningGateway::start(&home).await?;
    let oauth_client = gw1.state.mcp_oauth.register(&McpClientRegistration {
        redirect_uris: vec![String::from(REDIRECT_URI)],
        ..Default::default()
    })?;
    let client_id = oauth_client.client_id;
    let (pair_id, valid_code) = gw1.state.auth.create_pairing_credential(
        "mcp-approval:read-only",
        &[String::from("orchestration:read")],
        600,
        Some("local-label-secret"),
        unix_now_secs(),
    )?;

    for n in 1u8..=5 {
        let guess = format!("wrong-local-guess-{n}");
        let (status, body) =
            submit_pairing_decision(&client, gw1.addr, &client_id, &guess, None).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["message"], INVALID_MSG);
    }
    gw1.shutdown().await?;

    let gw2 = RunningGateway::start(&home).await?;
    let lock_before = unix_now_secs();
    for n in 6u8..=10 {
        let guess = format!("wrong-local-guess-{n}");
        let (status, body) =
            submit_pairing_decision(&client, gw2.addr, &client_id, &guess, None).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["message"], INVALID_MSG);
    }
    let lock_after = unix_now_secs();
    gw2.shutdown().await?;

    let gw3 = RunningGateway::start(&home).await?;
    let (locked_status, locked_body) =
        submit_pairing_decision(&client, gw3.addr, &client_id, &valid_code, None).await?;
    assert_eq!(locked_status, StatusCode::BAD_REQUEST);
    assert_eq!(locked_body["message"], LIMITED_MSG);

    let code_digest = sha256_hex(&valid_code);
    assert_state_file_redacted(
        &home.state_file(),
        "local",
        "funnel",
        &pair_id,
        (lock_before, lock_after),
        &[
            &valid_code,
            &code_digest,
            &pair_id,
            "wrong-local-guess",
            "local-label-secret",
            "127.0.0.1",
            DEV_SECRET,
            BOOTSTRAP_SECRET,
            ROLLING_SECRET,
            &client_id,
        ],
    )?;

    let (funnel_status, funnel_body) =
        submit_pairing_decision(&client, gw3.addr, &client_id, &valid_code, Some(42)).await?;
    assert_redirect_contains_code(funnel_status, &funnel_body)?;
    assert_eq!(gw3.state.mcp_oauth.pending_code_count(), 1);
    gw3.shutdown().await?;
    Ok(())
}
