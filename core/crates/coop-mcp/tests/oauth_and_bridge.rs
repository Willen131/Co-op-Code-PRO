use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use coop_mcp::oauth::{CLIENT_SESSION_TTL_SECS, compute_pkce_challenge, timing_safe_eq};
use coop_mcp::{
    AUTHORIZATION_CODE_TTL_MS, AcpMcpStdioBridge, McpAppBackend, McpAppCallToolInput,
    McpAppCallToolResult, McpAppReadResourceInput, McpAppReadResourceResult, McpAppRequestError,
    McpAppRequestErrorReason, McpAppRequests, McpAppToolInfo, McpAppToolInfoInput,
    McpAppTurnItemRecord, McpAppUpdateModelContextInput, McpClientRegistration, McpOAuthEngine,
    McpOAuthUrls, McpTokenRequest, redirect_matches,
};
use coop_mcp::registry::BoxFuture;
use serde_json::{Value, json};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn oauth_dcr_caps_redirects_and_signs_client_id() -> TestResult {
    let engine = McpOAuthEngine::new(vec![7u8; 32], false);
    // 0 redirect URIs rejected.
    assert!(engine.register(&McpClientRegistration::default()).is_err());
    // Non-loopback http rejected.
    assert!(engine.register(&McpClientRegistration {
        client_name: None,
        redirect_uris: vec![String::from("http://evil.example/cb")],
        software_id: None,
    }).is_err());
    // Fragment rejected (even empty #).
    assert!(engine.register(&McpClientRegistration {
        client_name: None,
        redirect_uris: vec![String::from("https://app.example/cb#")],
        software_id: None,
    }).is_err());
    // Peer link rejected when disabled.
    assert!(engine.register(&McpClientRegistration {
        client_name: Some(String::from("peer")),
        redirect_uris: vec![String::from("http://127.0.0.1/cb")],
        software_id: Some(String::from(coop_mcp::MCP_PEER_LINK_SOFTWARE_ID)),
    }).is_err());
    // 11 redirect URIs rejected.
    assert!(engine.register(&McpClientRegistration {
        client_name: Some(String::from("too-many")),
        redirect_uris: (0..11).map(|i| format!("https://app.example/cb{i}")).collect(),
        software_id: None,
    }).is_err());

    let client = engine.register(&McpClientRegistration {
        client_name: Some(String::from("CLI")),
        redirect_uris: vec![String::from("http://127.0.0.1/cb")],
        software_id: None,
    })?;
    assert!(engine.parse_client_id(&client.client_id).is_some());
    assert!(engine.parse_client_id(&format!("{}x", client.client_id)).is_none());
    assert!(redirect_matches("http://127.0.0.1/cb", "http://127.0.0.1:54321/cb"));
    assert!(!redirect_matches("https://app.example/cb", "https://app.example/other"));
    assert!(timing_safe_eq(b"abcdef", b"abcdef"));
    assert!(!timing_safe_eq(b"abcdef", b"abcdeg"));
    assert!(!timing_safe_eq(b"abc", b"abcd"));
    Ok(())
}

#[test]
fn oauth_code_is_single_use_even_on_failure_and_expires_after_60s() -> TestResult {
    let now = Arc::new(AtomicU64::new(10_000));
    let clock_ref = Arc::clone(&now);
    let engine = McpOAuthEngine::with_clock(
        vec![9u8; 32],
        true,
        Arc::new(move || clock_ref.load(Ordering::SeqCst)),
    );
    let urls = McpOAuthUrls::from_origin("https://coop.local");
    let client = engine.register(&McpClientRegistration {
        client_name: Some(String::from("Agent")),
        redirect_uris: vec![String::from("https://agent.example/callback")],
        software_id: None,
    })?;
    let verifier = "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGH";
    let wrong_verifier = "9876543210abcdefghijklmnopqrstuvwxyzABCDEFGH";
    let challenge = compute_pkce_challenge(verifier);
    let auth = engine.validate_authorization(
        &urls,
        coop_mcp::AuthorizeParams {
            client_id: &client.client_id,
            redirect_uri: "https://agent.example/callback",
            response_type: "code",
            code_challenge: &challenge,
            code_challenge_method: "S256",
            resource: Some(&urls.resource),
            state: Some(String::from("st")),
        },
    )?;
    let csrf = engine.sign_csrf_token("holder1", &auth)?;
    assert!(engine.verify_csrf_token("holder1", &auth, &csrf));
    assert!(!engine.verify_csrf_token("holder2", &auth, &csrf));

    // Wrong verifier spends the single-use code!
    let code = engine.mint_authorization_code(&auth, vec![String::from("orchestration:read")]);
    assert!(engine.exchange_code(&urls, &McpTokenRequest {
        grant_type: String::from("authorization_code"),
        code: Some(code.clone()),
        redirect_uri: Some(auth.redirect_uri.clone()),
        client_id: Some(client.client_id.clone()),
        code_verifier: Some(String::from(wrong_verifier)),
        resource: Some(urls.resource.clone()),
    }).is_err());
    assert_eq!(engine.pending_code_count(), 0);
    // Replaying with the right verifier must still fail.
    assert!(engine.exchange_code(&urls, &McpTokenRequest {
        grant_type: String::from("authorization_code"),
        code: Some(code),
        redirect_uri: Some(auth.redirect_uri.clone()),
        client_id: Some(client.client_id.clone()),
        code_verifier: Some(String::from(verifier)),
        resource: Some(urls.resource.clone()),
    }).is_err());

    // Expiration after 60s.
    let exp_code = engine.mint_authorization_code(&auth, vec![String::from("orchestration:read")]);
    now.store(10_000 + AUTHORIZATION_CODE_TTL_MS, Ordering::SeqCst);
    assert!(engine.exchange_code(&urls, &McpTokenRequest {
        grant_type: String::from("authorization_code"),
        code: Some(exp_code),
        redirect_uri: Some(auth.redirect_uri),
        client_id: Some(client.client_id),
        code_verifier: Some(String::from(verifier)),
        resource: Some(urls.resource.clone()),
    }).is_err());
    let _ = CLIENT_SESSION_TTL_SECS;
    Ok(())
}

#[test]
fn stdio_bridge_frames_lines_tracks_session_and_replies_to_ping() -> TestResult {
    let mut bridge = AcpMcpStdioBridge::new("http://127.0.0.1:4444/mcp", "Bearer tok");
    let lines = bridge.push_chunk("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}\n{\"json");
    assert_eq!(lines.len(), 1);
    let tail = bridge.push_chunk("rpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n");
    assert_eq!(tail.len(), 1);
    assert!(bridge.finish().is_none());

    let req1 = bridge.build_http_request(&lines[0])?;
    assert_eq!(req1.header("authorization"), Some("Bearer tok"));
    assert_eq!(req1.header("accept"), Some("application/json, text/event-stream"));

    let init_sse = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"2026-07-28\"}}\n\n\
event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":99,\"method\":\"ping\"}\n\n\
event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":100,\"method\":\"unknown/op\"}\n\n";
    let (msgs, replies) = bridge.ingest_response(Some("text/event-stream"), Some("sid-42"), init_sse)?;
    assert_eq!(bridge.session_id(), Some("sid-42"));
    assert_eq!(bridge.protocol_version(), Some("2026-07-28"));
    assert_eq!(msgs.len(), 1);
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0]["result"], json!({}));
    assert_eq!(replies[1]["error"]["code"], -32601);

    let req2 = bridge.build_http_request(&tail[0])?;
    assert_eq!(req2.header("mcp-session-id"), Some("sid-42"));
    assert_eq!(req2.header("mcp-protocol-version"), Some("2026-07-28"));

    // Multi-line burst with blank lines and trailing fragment without newline.
    let mut big_chunk = String::new();
    for i in 0..500 {
        big_chunk.push_str(&format!("{{\"id\":{i}}}\n  \n"));
    }
    big_chunk.push_str("  {\"id\":\"tail\"}  ");
    let burst = bridge.push_chunk(&big_chunk);
    assert_eq!(burst.len(), 500);
    assert_eq!(burst[0], "{\"id\":0}");
    assert_eq!(burst[499], "{\"id\":499}");
    assert_eq!(bridge.finish().as_deref(), Some("{\"id\":\"tail\"}"));
    assert!(bridge.finish().is_none());
    Ok(())
}

struct MockAppBackend;

impl McpAppBackend for MockAppBackend {
    fn get_turn_item<'a>(
        &'a self,
        _thread_id: &'a str,
        item_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<McpAppTurnItemRecord>, McpAppRequestError>> {
        let rec = match item_id {
            "app_live" => Some(McpAppTurnItemRecord {
                item_type: String::from("dynamic_tool"),
                server: Some(String::from("srv")),
                provider_thread_id: Some(String::from("pt_1")),
                session_running: true,
            }),
            "app_stopped" => Some(McpAppTurnItemRecord {
                item_type: String::from("dynamic_tool"),
                server: Some(String::from("srv")),
                provider_thread_id: Some(String::from("pt_2")),
                session_running: false,
            }),
            "no_provider_thread" => Some(McpAppTurnItemRecord {
                item_type: String::from("dynamic_tool"),
                server: Some(String::from("srv")),
                provider_thread_id: None,
                session_running: true,
            }),
            _ => None,
        };
        Box::pin(async move { Ok(rec) })
    }
    fn call_tool<'a>(&'a self, _: &'a str, _: &'a str, _: &'a str, arguments: Value) -> BoxFuture<'a, Result<McpAppCallToolResult, McpAppRequestError>> {
        Box::pin(async move { Ok(McpAppCallToolResult { content: arguments, is_error: false }) })
    }
    fn tool_info<'a>(&'a self, _: &'a str, _: &'a str, name: &'a str) -> BoxFuture<'a, Result<McpAppToolInfo, McpAppRequestError>> {
        Box::pin(async move {
            Ok(McpAppToolInfo { name: name.to_owned(), title: Some(String::from("Info")), read_only_hint: true })
        })
    }
    fn read_resource<'a>(&'a self, _: &'a str, _: &'a str, uri: &'a str) -> BoxFuture<'a, Result<McpAppReadResourceResult, McpAppRequestError>> {
        Box::pin(async move { Ok(McpAppReadResourceResult { contents: json!([{ "uri": uri }]) }) })
    }
    fn update_model_context<'a>(&'a self, _: &'a str, _: &'a str, _: Value) -> BoxFuture<'a, Result<(), McpAppRequestError>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn mcp_app_requests_require_dynamic_tool_with_provider_thread() -> TestResult {
    let apps = McpAppRequests::new(Arc::new(MockAppBackend));
    let err = apps.call_tool(McpAppCallToolInput {
        thread_id: String::from("t1"), item_id: String::from("no_provider_thread"),
        tool_name: String::from("ping"), arguments: json!({}),
    }).await;
    assert_eq!(err.err().map(|e| e.reason), Some(McpAppRequestErrorReason::NotAnApp));

    let stopped = apps.read_resource(McpAppReadResourceInput {
        thread_id: String::from("t1"), item_id: String::from("app_stopped"),
        uri: String::from("app://x"),
    }).await;
    assert_eq!(stopped.err().map(|e| e.reason), Some(McpAppRequestErrorReason::SessionStopped));

    let info = apps.tool_info(McpAppToolInfoInput {
        thread_id: String::from("t1"), item_id: String::from("app_live"),
        tool_name: String::from("inspect"),
    }).await?;
    assert!(info.read_only_hint);
    assert_eq!(info.name, "inspect");

    apps.update_model_context(McpAppUpdateModelContextInput {
        thread_id: String::from("t1"), item_id: String::from("app_stopped"),
        context: json!({ "state": "open" }),
    }).await?;
    Ok(())
}
