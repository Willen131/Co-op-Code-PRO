//! Full-chain integration tests for External MCP auth, OAuth PKCE, static bearer, and workspace tools
//! Ephemeral 127.0.0.1:0 loopback servers, isolated tempdirs, zero sleep/polling

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use axum::extract::{ConnectInfo, Request};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::Response;
use coop_mcp::oauth::{McpAccess, compute_pkce_challenge};
use coop_server_gateway::external_mcp::router::ExternalMcpRouter;
use coop_server_gateway::external_mcp::{ExternalMcpConfig, ExternalMcpContext};
use coop_server_gateway::ws_rpc_shell_store::ShellStore;
use coop_server_gateway::{GatewayState, random_hex};
use coop_sqlite::SqliteKernel;
use reqwest::redirect::Policy;
use reqwest::{Client, Url};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

#[path = "external_mcp/fixture.rs"]
mod fixture;
use fixture::{TempDir, TestResult, build_gateway_state};

const EXPECTED_EXTERNAL_TOOLS: [&str; 13] = [
    "coop_direct_session",
    "coop_direct_edit",
    "coop_direct_exec",
    "coop_read_thread",
    "coop_resolve_prompt",
    "coop_dispatch_task",
    "coop_list_capabilities",
    "coop_read_workspace",
    "coop_select_workspace",
    "coop_send_followup",
    "coop_stop_thread",
    "coop_thread_diff",
    "coop_watch_thread",
];

struct TestServer {
    addr: SocketAddr,
    state: Arc<GatewayState>,
    shell: Arc<ShellStore>,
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

async fn spawn_external_mcp(
    dir: &Path,
    mut config: ExternalMcpConfig,
    peer_override: Option<SocketAddr>,
) -> TestResult<TestServer> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    config.enabled = true;
    config.port = addr.port();

    let state_dir = dir.join("userdata");
    std::fs::create_dir_all(&state_dir)?;
    let sqlite = Arc::new(SqliteKernel::open(&state_dir.join("statev2.sqlite"))?);
    let env_id = format!("env_ext_{}", random_hex(6));
    let state = build_gateway_state(sqlite.clone(), dir, &env_id, addr.port())?;
    let shell = Arc::new(ShellStore::new(Arc::clone(&sqlite), dir.to_path_buf()));
    let ctx = Arc::new(ExternalMcpContext {
        env_id,
        state: Arc::clone(&state),
        shell: Arc::clone(&shell),
        access: Default::default(),
        telemetry: Default::default(),
        diet: Default::default(),
        config: Arc::new(config),
    });

    let mut router = ExternalMcpRouter::build(ctx);
    if let Some(remote_peer) = peer_override {
        router = router.layer(middleware::from_fn(
            move |mut req: Request, next: Next| async move {
                req.extensions_mut().insert(ConnectInfo(remote_peer));
                let resp: Response = next.run(req).await;
                resp
            },
        ));
    }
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
        state,
        shell,
        stop: Some(stop_tx),
        handle,
    })
}

fn no_redirect_client() -> TestResult<Client> {
    Ok(Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .build()?)
}

async fn mcp_post(
    client: &Client,
    addr: SocketAddr,
    token: Option<&str>,
    extra_headers: &[(&str, &str)],
    payload: Value,
) -> TestResult<reqwest::Response> {
    let mut req = client
        .post(format!("http://{addr}/mcp"))
        .header("Accept", "application/json, text/event-stream")
        .json(&payload);
    if let Some(bearer) = token {
        req = req.header("Authorization", format!("Bearer {bearer}"));
    }
    for (k, v) in extra_headers {
        req = req.header(*k, *v);
    }
    Ok(req.send().await?)
}

async fn mcp_tool_call(
    client: &Client,
    addr: SocketAddr,
    token: &str,
    extra_headers: &[(&str, &str)],
    id: u64,
    name: &str,
    arguments: Value,
) -> TestResult<Value> {
    let resp = mcp_post(
        client,
        addr,
        Some(token),
        extra_headers,
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments }
        }),
    )
    .await?;
    assert_eq!(resp.status(), StatusCode::OK, "tool `{name}` HTTP status");
    Ok(resp.json().await?)
}

fn structured_content<'a>(body: &'a Value, ctx: &str) -> TestResult<&'a Value> {
    assert!(
        body.get("error").is_none(),
        "{ctx}: unexpected JSON-RPC error: {body}"
    );
    assert_ne!(
        body["result"]["isError"],
        json!(true),
        "{ctx}: unexpected tool error: {body}"
    );
    let sc = body
        .get("result")
        .and_then(|r| r.get("structuredContent"))
        .filter(|v| v.is_object())
        .ok_or_else(|| format!("{ctx}: missing result.structuredContent object in {body}"))?;
    Ok(sc)
}

fn assert_tool_rejected(body: &Value, ctx: &str) {
    let rejected = body.get("error").is_some() || body["result"]["isError"] == json!(true);
    assert!(rejected, "{ctx}: expected rejection, got {body}");
}

async fn assert_tools_list_exact_and_compact(
    client: &Client,
    addr: SocketAddr,
    token: &str,
) -> TestResult {
    let resp = mcp_post(
        client,
        addr,
        Some(token),
        &[],
        json!({ "jsonrpc": "2.0", "id": 10, "method": "tools/list", "params": {} }),
    )
    .await?;
    assert_eq!(resp.status(), StatusCode::OK);
    let raw = resp.bytes().await?;
    assert!(
        raw.len() < 11 * 1024 + 512,
        "tools/list response must be < 11.5 KiB, got {} bytes",
        raw.len()
    );
    let body: Value = serde_json::from_slice(&raw)?;
    assert!(body.get("error").is_none(), "tools/list error: {body}");
    let tools = body["result"]["tools"]
        .as_array()
        .ok_or("tools/list missing result.tools array")?;
    let actual: BTreeSet<&str> = tools
        .iter()
        .filter_map(|t| t.get("name").and_then(Value::as_str))
        .collect();
    let expected: BTreeSet<&str> = EXPECTED_EXTERNAL_TOOLS.into_iter().collect();
    assert_eq!(actual, expected, "tools/list tool set mismatch");
    assert_eq!(tools.len(), 13);
    println!("External tools/list HTTP body (id=10): {} bytes", raw.len());
    for tool in tools {
        let read = matches!(tool["name"].as_str(), Some("coop_list_capabilities" |
            "coop_read_workspace" | "coop_watch_thread" | "coop_thread_diff" | "coop_read_thread"));
        assert_eq!(tool["annotations"]["readOnlyHint"], read);
        if read {
            assert_eq!(tool["annotations"]["destructiveHint"], false);
        }
        assert!(
            tool["description"]
                .as_str()
                .is_some_and(|d| !d.trim().is_empty())
        );
        assert_eq!(tool["inputSchema"]["type"], "object");
        if tool["name"] == "coop_dispatch_task" {
            let fields = &tool["inputSchema"]["properties"];
            for props in [fields, &fields["tasks"]["items"]["properties"]] {
                assert_eq!(props["presetId"]["type"], "string");
                assert!(props.get("presetReadOnly").is_none());
                assert!(props.get("presetBudget").is_none());
            }
        }
    }
    Ok(())
}

#[path = "external_mcp/oauth.rs"]
mod oauth;
#[path = "external_mcp/direct_events.rs"]
mod direct_events;
#[path = "external_mcp/workspace.rs"]
mod workspace;
#[tokio::test]
async fn auth_401_www_authenticate_origin_403_and_non_loopback_403() -> TestResult {
    let dir = TempDir::new("sec")?;
    let valid_static = "s".repeat(40);
    let srv = spawn_external_mcp(
        &dir.0,
        ExternalMcpConfig {
            static_bearer_token: Some(valid_static.clone()),
            ..ExternalMcpConfig::default()
        },
        None,
    )
    .await?;
    let client = no_redirect_client()?;
    let list_req = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} });

    let endpoint = format!("http://{}/mcp", srv.addr);
    for method in ["GET", "HEAD", "OPTIONS", "DELETE", "PUT", "PATCH", "TRACE"] {
        let method = reqwest::Method::from_bytes(method.as_bytes())?;
        let request = || client.request(method.clone(), &endpoint);
        for req in [request(), request().bearer_auth(&valid_static)] {
            let response = req.send().await?;
            assert_eq!(
                response.status(),
                StatusCode::METHOD_NOT_ALLOWED,
                "{method}"
            );
            assert_eq!(response.headers()["allow"], "POST");
            assert!(!response.headers().contains_key("www-authenticate"));
        }
        let origin = request()
            .header("origin", format!("http://{}", srv.addr))
            .send()
            .await?;
        assert_eq!(origin.status(), StatusCode::FORBIDDEN, "{method}");
    }

    // 1. No token -> 401 + WWW-Authenticate with resource_metadata
    let no_auth = mcp_post(&client, srv.addr, None, &[], list_req.clone()).await?;
    assert_eq!(no_auth.status(), StatusCode::UNAUTHORIZED);
    let www = no_auth
        .headers()
        .get("www-authenticate")
        .and_then(|v| v.to_str().ok())
        .ok_or("missing WWW-Authenticate on 401")?;
    let expected_meta = format!(
        "http://{}/.well-known/oauth-protected-resource/mcp",
        srv.addr
    );
    assert!(
        www.contains("Bearer")
            && www.contains("resource_metadata=")
            && www.contains(&expected_meta),
        "unexpected WWW-Authenticate header: {www}"
    );

    // 2. Wrong token -> 401
    let wrong_tok = "w".repeat(40);
    let bad_auth = mcp_post(&client, srv.addr, Some(&wrong_tok), &[], list_req.clone()).await?;
    assert_eq!(bad_auth.status(), StatusCode::UNAUTHORIZED);
    let bad_www = bad_auth
        .headers()
        .get("www-authenticate")
        .and_then(|v| v.to_str().ok())
        .ok_or("missing WWW-Authenticate on wrong token")?;
    assert!(bad_www.contains("resource_metadata=") && bad_www.contains("invalid_token"));

    // 3. Any Origin header on /mcp -> 403 before auth (both unauthenticated and valid bearer)
    for origin in [
        "https://evil.example",
        "http://127.0.0.1:9999",
        "http://coop-code.localhost",
        "null",
    ] {
        let r1 = mcp_post(
            &client,
            srv.addr,
            None,
            &[("Origin", origin)],
            list_req.clone(),
        )
        .await?;
        assert_eq!(
            r1.status(),
            StatusCode::FORBIDDEN,
            "unauth Origin `{origin}` must 403"
        );
        let r2 = mcp_post(
            &client,
            srv.addr,
            Some(&valid_static),
            &[("Origin", origin)],
            list_req.clone(),
        )
        .await?;
        assert_eq!(
            r2.status(),
            StatusCode::FORBIDDEN,
            "authed Origin `{origin}` must 403"
        );
    }

    let forwarded = client
        .get(format!(
            "http://{}/.well-known/oauth-protected-resource/mcp",
            srv.addr
        ))
        .header("host", "test.example.ts.net:8443")
        .header("x-forwarded-proto", "https")
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(
        forwarded["resource"],
        "https://test.example.ts.net:8443/mcp"
    );
    for path in ["/", "/api/auth/session", "/ws", "/api/desktop/readiness"] {
        let response = client
            .get(format!("http://{}{path}", srv.addr))
            .send()
            .await?;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    // 4. Non-loopback ConnectInfo<SocketAddr> -> 403 across endpoints
    let remote_dir = TempDir::new("nonloop")?;
    let remote_peer = SocketAddr::from(([203, 0, 113, 10], 45678));
    let remote_srv = spawn_external_mcp(
        &remote_dir.0,
        ExternalMcpConfig {
            static_bearer_token: Some(valid_static.clone()),
            ..ExternalMcpConfig::default()
        },
        Some(remote_peer),
    )
    .await?;
    let remote_mcp = mcp_post(&client, remote_srv.addr, Some(&valid_static), &[], list_req).await?;
    assert_eq!(remote_mcp.status(), StatusCode::FORBIDDEN);
    for path in [
        "/.well-known/oauth-protected-resource/mcp",
        "/.well-known/oauth-authorization-server",
        "/connect-agent",
    ] {
        let resp = client
            .get(format!("http://{}{path}", remote_srv.addr))
            .send()
            .await?;
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "non-loopback GET `{path}` must 403"
        );
    }
    Ok(())
}

#[tokio::test]
async fn gemini_lock_tracks_the_active_pin_even_with_other_links() -> TestResult {
    let dir = TempDir::new("gemini-lock")?;
    let srv = spawn_external_mcp(&dir.0, ExternalMcpConfig::default(), None).await?;
    let client = no_redirect_client()?;
    let origin = format!("http://{}", srv.addr);
    let redirect = "http://127.0.0.1:43999/callback";
    let registered = client
        .post(format!("{origin}/oauth/mcp/register"))
        .json(&json!({"redirect_uris":[redirect]}))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    let auth = json!({
        "client_id":registered["client_id"],"redirect_uri":redirect,"response_type":"code",
        "code_challenge":compute_pkce_challenge(&random_hex(32)), "code_challenge_method":"S256",
    });
    let decide = |code: &str| {
        client
            .post(format!("{origin}/oauth/mcp/decision"))
            .header("host", "test.example.ts.net")
            .header("x-forwarded-proto", "https")
            .header("x-forwarded-for", "203.0.113.3")
            .json(&json!({"authorization":auth,
            "decision":{"_tag":"pairing-code","access":"read-only","code":code}}))
    };
    let create = |subject: &str| {
        srv.state.auth.create_pairing_credential(
            subject,
            &["orchestration:read".into()],
            600,
            None,
            coop_server_gateway::unix_now_secs(),
        )
    };
    let _other = create("mcp-approval:read-only")?;
    let (_, phone) = create(coop_contracts::MOBILE_ACCESS_SUBJECT)?;
    let subject = "mcp-approval:gemini:read-only";
    let (id, old) = create(subject)?;
    for n in 1..=10 {
        let guess = if n == 1 { &phone } else { "incorrect" };
        let invalid = decide(guess).send().await?.json::<Value>().await?;
        assert_eq!(
            invalid["message"],
            "Invalid, expired or insufficient pairing code."
        );
    }
    let locked = decide(&old).send().await?.json::<Value>().await?;
    assert!(
        locked["message"]
            .as_str()
            .is_some_and(|m| m.starts_with("Too many"))
    );
    assert!(
        srv.state
            .auth
            .revoke_pairing_link(&id, coop_server_gateway::unix_now_secs())?
    );
    let (_, new) = create(subject)?;
    assert_eq!(decide(&old).send().await?.status(), StatusCode::BAD_REQUEST);
    let approved = decide(&new)
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert!(
        approved["redirectTo"]
            .as_str()
            .is_some_and(|url| url.contains("code="))
    );
    Ok(())
}

#[tokio::test]
async fn static_bearer_min_32_bytes_and_runtime_mode_ceiling() -> TestResult {
    let client = no_redirect_client()?;
    let list_req = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} });

    // 1. Static bearer shorter than 32 bytes must be rejected with 401
    let short_dir = TempDir::new("short-bearer")?;
    let short_token = "a".repeat(31);
    let short_srv = spawn_external_mcp(
        &short_dir.0,
        ExternalMcpConfig {
            static_bearer_token: Some(short_token.clone()),
            ..ExternalMcpConfig::default()
        },
        None,
    )
    .await?;
    let short_resp = mcp_post(
        &client,
        short_srv.addr,
        Some(&short_token),
        &[],
        list_req.clone(),
    )
    .await?;
    assert_eq!(short_resp.status(), StatusCode::UNAUTHORIZED);

    // 2. Static bearer >= 32 bytes succeeds and enforces default_runtime_mode + Coop-Mode-Limit ceiling
    let ok_dir = TempDir::new("ok-bearer")?;
    let ok_token = "k".repeat(32);
    let ok_srv = spawn_external_mcp(
        &ok_dir.0,
        ExternalMcpConfig {
            static_bearer_token: Some(ok_token.clone()),
            default_runtime_mode: String::from("auto-accept-edits"),
            ..ExternalMcpConfig::default()
        },
        None,
    )
    .await?;

    let bad_32 = "z".repeat(32);
    let wrong_resp = mcp_post(&client, ok_srv.addr, Some(&bad_32), &[], list_req).await?;
    assert_eq!(wrong_resp.status(), StatusCode::UNAUTHORIZED);

    assert_tools_list_exact_and_compact(&client, ok_srv.addr, &ok_token).await?;

    let caps = mcp_tool_call(
        &client,
        ok_srv.addr,
        &ok_token,
        &[],
        2,
        "coop_list_capabilities",
        json!({}),
    )
    .await?;
    let sc = structured_content(&caps, "static bearer capabilities")?;
    assert_eq!(sc["runtimeMode"], "auto-accept-edits");

    let narrowed = mcp_tool_call(
        &client,
        ok_srv.addr,
        &ok_token,
        &[("Coop-Mode-Limit", "approval-required/default")],
        3,
        "coop_list_capabilities",
        json!({}),
    )
    .await?;
    let sc_narrow = structured_content(&narrowed, "static bearer narrowed mode limit")?;
    assert_eq!(sc_narrow["runtimeMode"], "approval-required");
    Ok(())
}
