use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::http::StatusCode;
use coop_server_gateway::external_mcp::router::ExternalMcpRouter;
use coop_server_gateway::external_mcp::{ExternalMcpConfig, ExternalMcpContext};
use coop_server_gateway::random_hex;
use coop_server_gateway::ws_rpc_shell_store::ShellStore;
use coop_sqlite::SqliteKernel;
use reqwest::Client;
use reqwest::redirect::Policy;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

#[path = "fixture.rs"]
mod fixture;
use fixture::build_gateway_state;
pub(super) use fixture::{TempDir, TestResult};

pub(super) struct TestServer {
    pub(super) addr: SocketAddr,
    pub(super) shell: Arc<ShellStore>,
    stop: Option<oneshot::Sender<()>>,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(tx) = self.stop.take() {
            let _ = tx.send(());
        }
        self.handle.abort();
        let _ = self.shell.sqlite().shutdown();
    }
}

pub(super) async fn spawn_direct_mcp(
    dir: &Path,
    allowed_roots: Vec<PathBuf>,
    token: &str,
    default_runtime_mode: &str,
) -> TestResult<TestServer> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let state_dir = dir.join("userdata");
    std::fs::create_dir_all(&state_dir)?;
    let sqlite = Arc::new(SqliteKernel::open(&state_dir.join("statev2.sqlite"))?);
    let env_id = format!("env_direct_{}", random_hex(6));
    let state = build_gateway_state(Arc::clone(&sqlite), dir, &env_id, addr.port())?;
    let shell = Arc::new(ShellStore::new(Arc::clone(&sqlite), dir.to_path_buf()));
    let ctx = Arc::new(ExternalMcpContext {
        env_id,
        state,
        shell: Arc::clone(&shell),
        access: Default::default(),
        telemetry: Default::default(),
        diet: Default::default(),
        config: Arc::new(ExternalMcpConfig {
            enabled: true,
            port: addr.port(),
            static_bearer_token: Some(token.to_owned()),
            allowed_roots,
            default_runtime_mode: default_runtime_mode.to_owned(),
        }),
    });
    let router = ExternalMcpRouter::build(ctx);
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            let _ = stop_rx.await;
        })
        .await;
    });
    Ok(TestServer {
        addr,
        shell,
        stop: Some(stop_tx),
        handle,
    })
}

pub(super) fn no_redirect_client() -> TestResult<Client> {
    Ok(Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .build()?)
}

pub(super) async fn mcp_raw(
    client: &Client,
    addr: SocketAddr,
    token: &str,
    headers: &[(&str, &str)],
    id: u64,
    name: &str,
    arguments: Value,
) -> TestResult<(StatusCode, Value)> {
    let mut req = client
        .post(format!("http://{addr}/mcp"))
        .header("Accept", "application/json, text/event-stream")
        .header("Authorization", format!("Bearer {token}"))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments }
        }));
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let resp = req.send().await?;
    let status = resp.status();
    let bytes = resp.bytes().await?;
    assert!(
        bytes.len() <= 31 * 1024,
        "{name} returned {} bytes",
        bytes.len()
    );
    let body: Value = serde_json::from_slice(&bytes)?;
    Ok((status, body))
}

pub(super) async fn mcp_ok(
    client: &Client,
    addr: SocketAddr,
    token: &str,
    headers: &[(&str, &str)],
    id: u64,
    name: &str,
    arguments: Value,
) -> TestResult<Value> {
    let (status, body) = mcp_raw(client, addr, token, headers, id, name, arguments).await?;
    assert_eq!(status, StatusCode::OK, "{name}: HTTP {status}: {body}");
    assert!(body.get("error").is_none(), "{name}: RPC error: {body}");
    assert_ne!(
        body["result"]["isError"],
        json!(true),
        "{name}: tool error: {body}"
    );
    let sc = body
        .pointer("/result/structuredContent")
        .filter(|v| v.is_object())
        .ok_or_else(|| format!("{name}: missing structuredContent: {body}"))?;
    Ok(sc.clone())
}

pub(super) fn assert_forbidden(status: StatusCode, body: &Value, ctx: &str) {
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "{ctx}: expected 403, got {body}"
    );
    assert_eq!(body["error"]["code"], json!(-32003), "{ctx}: {body}");
}

pub(super) fn assert_rejected(status: StatusCode, body: &Value, ctx: &str) {
    let rejected = status == StatusCode::FORBIDDEN
        || body.get("error").is_some()
        || body["result"]["isError"] == json!(true);
    assert!(
        rejected,
        "{ctx}: expected rejection, got HTTP {status} {body}"
    );
}
