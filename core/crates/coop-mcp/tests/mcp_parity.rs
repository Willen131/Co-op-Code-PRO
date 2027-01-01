use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

use coop_mcp::{
    BUILTIN_TOOLS, COOP_TOOL_CALL_NAME, COOP_TOOL_HELP_NAME, DEFAULT_LIVENESS_WINDOW_MS,
    DIRECT_DEFERRED_TOOLS, JSON_RPC_FORBIDDEN, JSON_RPC_INVALID_REQUEST, MAX_EXPOSURE_SESSIONS,
    MAX_SEARCH_RESULTS, MCP_TOOL_EXPOSURE_HEADER, McpCapability, McpClientAuthenticator,
    McpClientRegistration, McpError, McpExtensionGroup, McpHttpRequest, McpInvocationScope,
    McpOAuthEngine, McpOAuthUrls, McpProfileTier, McpServerRouter, McpSessionRegistry,
    McpSessionRequest, McpTokenRequest, McpToolContext, McpToolExposure, McpToolHandler,
    McpToolkit, TOOL_SEARCH_NAME, extension_group_tools, find_builtin_tool, tool_count_by_toolkit,
};
use coop_mcp::oauth::compute_pkce_challenge;
use coop_mcp::registry::{BoxFuture, ListedTool};
use coop_mcp::transport_http::{
    COOP_LINK_EXPIRES_AT_HEADER, COOP_MODE_LIMIT_HEADER, MCP_PROTOCOL_LATEST,
    MCP_PROTOCOL_LEGACY, McpResource, McpResourceHandler, McpSseEvent,
};
use serde_json::{Value, json};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn catalog_covers_all_builtin_toolkits_without_duplicates() {
    assert_eq!(BUILTIN_TOOLS.len(), 101);
    let mut seen = BTreeSet::new();
    for spec in BUILTIN_TOOLS {
        assert!(seen.insert(spec.name), "duplicate tool name: {}", spec.name);
    }
    assert_eq!(tool_count_by_toolkit(McpToolkit::Orchestrator), 22);
    assert_eq!(tool_count_by_toolkit(McpToolkit::PullRequests), 18);
    assert_eq!(tool_count_by_toolkit(McpToolkit::Preview), 12);
    assert_eq!(tool_count_by_toolkit(McpToolkit::Issues), 8);
    assert_eq!(tool_count_by_toolkit(McpToolkit::Thread), 7);
    assert_eq!(tool_count_by_toolkit(McpToolkit::Project), 7);
    assert_eq!(tool_count_by_toolkit(McpToolkit::Device), 4);
    assert_eq!(tool_count_by_toolkit(McpToolkit::Attachment), 3);
    assert_eq!(tool_count_by_toolkit(McpToolkit::Worktree), 3);
    assert_eq!(tool_count_by_toolkit(McpToolkit::Environment), 2);
    assert_eq!(tool_count_by_toolkit(McpToolkit::Theme), 2);
    assert_eq!(tool_count_by_toolkit(McpToolkit::PreviewControls), 2);
    assert_eq!(tool_count_by_toolkit(McpToolkit::TokenDiet), 2);
    assert_eq!(tool_count_by_toolkit(McpToolkit::Html), 2);
    assert_eq!(tool_count_by_toolkit(McpToolkit::Gateway), 2);
    assert!(find_builtin_tool("coop_tool_help").is_some());
    assert!(find_builtin_tool("coop_tool_call").is_some());
    assert!(find_builtin_tool("coop_web_fetch").is_some());
    assert_eq!(extension_group_tools(McpExtensionGroup::Devices).len(), 4);
}

#[test]
fn tool_exposure_caps_results_and_enforces_256_session_lru() {
    let exposure = McpToolExposure::new();
    assert_eq!(DIRECT_DEFERRED_TOOLS.len(), 7);
    for &direct in DIRECT_DEFERRED_TOOLS {
        assert!(exposure.is_listed("unknown-session", direct));
    }
    let catalog: Vec<ListedTool> = BUILTIN_TOOLS
        .iter()
        .map(|s| ListedTool {
            name: s.name.to_owned(),
            description: s.description.to_owned(),
        })
        .collect();
    let hits = exposure.search("sess-0", "preview thread pull request", &catalog);
    assert!(!hits.is_empty());
    assert!(hits.len() <= MAX_SEARCH_RESULTS);
    assert!(hits.iter().all(|h| h.name != TOOL_SEARCH_NAME));
    assert!(exposure.is_listed("sess-0", &hits[0].name));

    for i in 1..=(MAX_EXPOSURE_SESSIONS + 5) {
        let id = format!("sess-{i}");
        let _ = exposure.search(&id, "preview_open", &catalog);
    }
    assert_eq!(exposure.session_count(), MAX_EXPOSURE_SESSIONS);
    assert!(!exposure.is_listed("sess-0", "preview_open"));
    assert!(exposure.is_listed(&format!("sess-{}", MAX_EXPOSURE_SESSIONS + 5), "preview_open"));
}

#[test]
fn session_registry_hashes_tokens_and_enforces_dual_clock_liveness() {
    assert_eq!(DEFAULT_LIVENESS_WINDOW_MS, 30 * 60 * 1_000);
    let wall = Arc::new(AtomicI64::new(1_000_000));
    let mono = Arc::new(AtomicU64::new(100));
    let w = Arc::clone(&wall);
    let m = Arc::clone(&mono);
    let registry = McpSessionRegistry::with_clock(
        "env_1",
        "http://127.0.0.1:9999/mcp",
        DEFAULT_LIVENESS_WINDOW_MS,
        Arc::new(move || (w.load(Ordering::SeqCst), m.load(Ordering::SeqCst))),
    );
    let issued = registry.issue(McpSessionRequest::new("thread_1", "inst_1"));
    assert!(!issued.raw_token.contains('.'));
    assert!(!registry.has_stored_raw_token(&issued.raw_token));
    assert!(registry.has_stored_hash(&issued.raw_token));
    assert!(registry.resolve(&issued.raw_token).is_some());

    // Live touch() extends liveness before expiry.
    wall.store(1_000_000 + (DEFAULT_LIVENESS_WINDOW_MS as i64) / 2, Ordering::SeqCst);
    mono.store(100 + DEFAULT_LIVENESS_WINDOW_MS / 2, Ordering::SeqCst);
    registry.touch("thread_1");
    wall.store(1_000_000 + DEFAULT_LIVENESS_WINDOW_MS as i64 + 10, Ordering::SeqCst);
    mono.store(100 + DEFAULT_LIVENESS_WINDOW_MS + 10, Ordering::SeqCst);
    assert!(registry.resolve(&issued.raw_token).is_some());

    // Stepping wall clock backwards cannot extend if monotonic clock passed the window.
    wall.store(500_000, Ordering::SeqCst);
    mono.store(100 + 2 * DEFAULT_LIVENESS_WINDOW_MS + 20, Ordering::SeqCst);
    assert!(registry.resolve(&issued.raw_token).is_none());

    // Expired token MUST NEVER be resurrected by touch(), even if clocks step back.
    mono.store(200, Ordering::SeqCst);
    assert!(registry.resolve(&issued.raw_token).is_none());
    registry.touch("thread_1");
    assert!(registry.resolve(&issued.raw_token).is_none());

    registry.revoke_thread("thread_1");
    assert!(registry.resolve(&issued.raw_token).is_none());
}

#[test]
fn session_registry_blocks_overdue_touch_and_evicts_unresolved_expired_records() {
    let wall = Arc::new(AtomicI64::new(10_000));
    let mono = Arc::new(AtomicU64::new(1_000));
    let w = Arc::clone(&wall);
    let m = Arc::clone(&mono);
    let custom_window_ms = 5_000;
    let registry = McpSessionRegistry::with_clock(
        "env_1",
        "http://127.0.0.1:9999/mcp",
        custom_window_ms,
        Arc::new(move || (w.load(Ordering::SeqCst), m.load(Ordering::SeqCst))),
    );
    assert_eq!(registry.liveness_window_ms(), custom_window_ms);

    let never_resolved_a = registry.issue(McpSessionRequest::new("thread_a", "inst_1"));
    let never_resolved_b = registry.issue(McpSessionRequest::new("thread_b", "inst_1"));
    assert_eq!(registry.record_count(), 2);

    // Advance past custom window without ever calling resolve().
    wall.store(10_000 + custom_window_ms as i64 + 1, Ordering::SeqCst);
    mono.store(1_000 + custom_window_ms + 1, Ordering::SeqCst);

    // Overdue touch() must NOT resurrect an unresolved expired record.
    registry.touch("thread_a");
    assert!(registry.resolve(&never_resolved_a.raw_token).is_none());

    // Issuing a fresh token must GC all expired records (even never-resolved thread_b).
    let fresh = registry.issue(McpSessionRequest::new("thread_c", "inst_1"));
    assert_eq!(registry.record_count(), 1);
    assert!(registry.resolve(&never_resolved_b.raw_token).is_none());
    assert!(registry.resolve(&fresh.raw_token).is_some());

    // Advance past window again and verify explicit prune_expired() reclaims memory.
    wall.store(10_000 + 3 * custom_window_ms as i64, Ordering::SeqCst);
    mono.store(1_000 + 3 * custom_window_ms, Ordering::SeqCst);
    assert_eq!(registry.prune_expired(), 1);
    assert_eq!(registry.record_count(), 0);
}

struct EchoTool {
    name: &'static str,
    description: &'static str,
}

impl McpToolHandler for EchoTool {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        self.description
    }
    fn input_schema(&self) -> Value {
        json!({ "type": "object", "properties": { "msg": { "type": "string" } } })
    }
    fn call<'a>(&'a self, ctx: &'a McpToolContext, args: Value) -> BoxFuture<'a, Result<Value, McpError>> {
        Box::pin(async move {
            Ok(json!({
                "tool": ctx.tool_name,
                "args": args,
                "narrowed": ctx.scope.client.as_ref().and_then(|c| c.narrowed_runtime_mode.clone())
            }))
        })
    }
}

struct StaticResource;

impl McpResourceHandler for StaticResource {
    fn list(&self, _scope: &McpInvocationScope) -> BoxFuture<'_, Result<Vec<McpResource>, McpError>> {
        Box::pin(async {
            Ok(vec![McpResource {
                uri: String::from("coop://notes/1"),
                name: String::from("note-1"),
                description: None,
                mime_type: Some(String::from("text/plain")),
            }])
        })
    }
    fn read<'a>(&'a self, _scope: &'a McpInvocationScope, uri: &'a str) -> BoxFuture<'a, Result<Value, McpError>> {
        Box::pin(async move { Ok(json!({ "contents": [{ "uri": uri, "text": "hello" }] })) })
    }
}

struct OAuthBridgeAuth(McpOAuthEngine);

impl McpClientAuthenticator for OAuthBridgeAuth {
    fn authenticate(&self, raw_bearer_token: &str, expected_resource: &str) -> Option<McpInvocationScope> {
        let claims = self.0.verify_bearer_token(raw_bearer_token, expected_resource)?;
        Some(McpInvocationScope {
            environment_id: String::from("env_1"),
            request_namespace: String::from("oauth_ns"),
            thread: None,
            client: Some(coop_mcp::McpClientScope {
                subject: claims.sub,
                scopes: claims.scopes,
                linked: claims.plk == Some(1),
                link_expires_at: Some(String::from("2027-01-01T00:00:00Z")),
                narrowed_runtime_mode: None,
                narrowed_interaction_mode: None,
                sender_thread: None,
            }),
            capabilities: BTreeSet::from([McpCapability::Orchestration]),
            linked_environments: false,
            forge_available: false,
            issued_at_ms: claims.iat * 1_000,
        })
    }
}

#[tokio::test]
async fn method_guard_runs_after_origin_and_before_authentication() {
    let sessions = McpSessionRegistry::new("env", "http://127.0.0.1/mcp");
    let issued = sessions.issue(McpSessionRequest::new("t1", "p1"));
    for router in [McpServerRouter::new(sessions.clone()), McpServerRouter::new_external(sessions)] {
        let mut request = McpHttpRequest::new("http://127.0.0.1", Vec::new());
        request.method = "GET".into();
        for req in [request.clone(), request.with_header("Authorization", format!("Bearer {}", issued.raw_token))] {
            let response = router.handle(&req).await;
            assert_eq!(response.status, 405);
            assert_eq!(response.header("Allow"), Some("POST"));
            assert_eq!(router.preflight_rejection(&req), Some(response));
            let origin = req.with_header("Origin", "null");
            assert_eq!(router.handle(&origin).await.status, 403);
        }
    }
}

#[tokio::test]
async fn http_router_enforces_origin_auth_protocol_and_deferred_listing() -> TestResult {
    let sessions = McpSessionRegistry::new("env_1", "http://127.0.0.1:8080/mcp");
    let issued = sessions.issue(McpSessionRequest::new("t1", "p1"));
    let oauth = McpOAuthEngine::generate_random(true);
    let router = McpServerRouter::new(sessions).with_client_authenticator(Arc::new(OAuthBridgeAuth(oauth.clone())));
    router.register_tool(Arc::new(EchoTool { name: "task_plan", description: "Update task plan" }));
    router.register_tool(Arc::new(EchoTool { name: "preview_open", description: "Open browser preview" }));
    router.with_resource_handler(Arc::new(StaticResource));

    // Security invariant: ANY Origin header gets 403 BEFORE auth.
    let origin_req = McpHttpRequest::new("http://127.0.0.1:8080", Vec::new())
        .with_header("Origin", "https://evil.example");
    assert_eq!(router.handle(&origin_req).await.status, 403);

    // Invalid bare provider token omits resource_metadata on 401.
    let bad_provider = McpHttpRequest::new("http://127.0.0.1:8080", Vec::new())
        .with_header("authorization", "Bearer badprovidertokenwithoutdot");
    let resp = router.handle(&bad_provider).await;
    assert_eq!(resp.status, 401);
    let www = resp.header("www-authenticate").ok_or("missing www-authenticate")?;
    assert!(!www.contains("resource_metadata"));
    assert!(www.contains("error=\"invalid_token\""));

    // Invalid external token (contains '.') includes resource_metadata on 401.
    let bad_ext = McpHttpRequest::new("http://127.0.0.1:8080", Vec::new())
        .with_header("authorization", "Bearer payload.signature");
    let resp_ext = router.handle(&bad_ext).await;
    assert_eq!(resp_ext.status, 401);
    let www_ext = resp_ext.header("www-authenticate").ok_or("missing www-authenticate")?;
    assert!(www_ext.contains("resource_metadata=\"http://127.0.0.1:8080/.well-known/oauth-protected-resource/mcp\""));

    // Protocol negotiation for 2026-07-28 and fallback to 2025-06-18.
    let init_latest = serde_json::to_vec(&json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": { "protocolVersion": MCP_PROTOCOL_LATEST }
    }))?;
    let req = McpHttpRequest::new("http://127.0.0.1:8080", init_latest)
        .with_header("authorization", format!("Bearer {}", issued.raw_token));
    let res = router.handle(&req).await;
    assert_eq!(res.status, 200);
    assert_eq!(res.header("mcp-protocol-version"), Some(MCP_PROTOCOL_LATEST));
    assert_eq!(
        res.json_body().ok_or("initialize")?["result"]["capabilities"],
        json!({"tools": {"listChanged": true}, "resources": {}})
    );

    let init_legacy = serde_json::to_vec(&json!({
        "jsonrpc": "2.0", "id": 2, "method": "initialize",
        "params": { "protocolVersion": "1999-01-01" }
    }))?;
    let req = McpHttpRequest::new("http://127.0.0.1:8080", init_legacy)
        .with_header("authorization", format!("Bearer {}", issued.raw_token));
    assert_eq!(router.handle(&req).await.header("mcp-protocol-version"), Some(MCP_PROTOCOL_LEGACY));

    // Deferred listing hides preview_open until searched.
    let list_body = serde_json::to_vec(&json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" }))?;
    let req = McpHttpRequest::new("http://127.0.0.1:8080", list_body.clone())
        .with_header("authorization", format!("Bearer {}", issued.raw_token))
        .with_header(MCP_TOOL_EXPOSURE_HEADER, "deferred");
    let body = router.handle(&req).await.json_body().ok_or("missing json")?;
    let tools = body["result"]["tools"].as_array().ok_or("tools array")?;
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "task_plan");

    let search_body = serde_json::to_vec(&json!({
        "jsonrpc": "2.0", "id": 4, "method": "tools/call",
        "params": { "name": TOOL_SEARCH_NAME, "arguments": { "query": "preview_open" } }
    }))?;
    let _ = router
        .handle(
            &McpHttpRequest::new("http://127.0.0.1:8080", search_body)
                .with_header("authorization", format!("Bearer {}", issued.raw_token)),
        )
        .await;
    let body_after = router.handle(&req).await.json_body().ok_or("missing json")?;
    assert_eq!(body_after["result"]["tools"].as_array().map(Vec::len), Some(2));

    // resources/list & resources/read & notification 202
    let notif = McpHttpRequest::new(
        "http://127.0.0.1:8080",
        serde_json::to_vec(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))?,
    )
    .with_header("authorization", format!("Bearer {}", issued.raw_token));
    assert_eq!(router.handle(&notif).await.status, 202);

    let res_read = McpHttpRequest::new(
        "http://127.0.0.1:8080",
        serde_json::to_vec(&json!({
            "jsonrpc": "2.0", "id": 5, "method": "resources/read",
            "params": { "uri": "coop://notes/1" }
        }))?,
    )
    .with_header("authorization", format!("Bearer {}", issued.raw_token));
    let rr = router.handle(&res_read).await.json_body().ok_or("json")?;
    assert_eq!(rr["result"]["contents"][0]["text"], "hello");

    // External OAuth token respects Coop-Mode-Limit and forwards Coop-Link-Expires-At.
    let urls = McpOAuthUrls::from_origin("http://127.0.0.1:8080");
    let client = oauth.register(&McpClientRegistration {
        client_name: Some(String::from("peer")),
        redirect_uris: vec![String::from("http://127.0.0.1/cb")],
        software_id: Some(String::from(coop_mcp::MCP_PEER_LINK_SOFTWARE_ID)),
    })?;
    let verifier = "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGH";
    let challenge = compute_pkce_challenge(verifier);
    let auth_req = oauth.validate_authorization(
        &urls,
        coop_mcp::AuthorizeParams {
            client_id: &client.client_id,
            redirect_uri: "http://127.0.0.1:4321/cb",
            response_type: "code",
            code_challenge: &challenge,
            code_challenge_method: "S256",
            resource: Some(&urls.resource),
            state: None,
        },
    )?;
    let code = oauth.mint_authorization_code(&auth_req, vec![String::from("orchestration:read")]);
    let tok = oauth.exchange_code(&urls, &McpTokenRequest {
        grant_type: String::from("authorization_code"),
        code: Some(code),
        redirect_uri: Some(String::from("http://127.0.0.1:4321/cb")),
        client_id: Some(client.client_id),
        code_verifier: Some(String::from(verifier)),
        resource: Some(urls.resource.clone()),
    })?;
    let external = McpServerRouter::new_external(router.sessions().clone())
        .with_client_authenticator(Arc::new(OAuthBridgeAuth(oauth)));
    let initialize = McpHttpRequest::new(
        "http://127.0.0.1:8080",
        serde_json::to_vec(&json!({"jsonrpc":"2.0","id":1,"method":"initialize"}))?,
    ).with_header("authorization", format!("Bearer {}", tok.access_token));
    assert_eq!(
        external.handle(&initialize).await.json_body().ok_or("initialize")?["result"]["capabilities"],
        json!({"tools": {"listChanged": false}})
    );
    router.register_tool(Arc::new(EchoTool { name: "coop_project_list", description: "List projects" }));
    let mut call_req = McpHttpRequest::new(
        "http://127.0.0.1:8080",
        serde_json::to_vec(&json!({
            "jsonrpc": "2.0", "id": 6, "method": "tools/call",
            "params": { "name": "task_plan", "arguments": { "msg": "hi" } }
        }))?,
    )
    .with_header("authorization", format!("Bearer {}", tok.access_token))
    .with_header(COOP_MODE_LIMIT_HEADER, "auto/default");
    let call_resp = router.handle(&call_req).await;
    assert_eq!(call_resp.status, 200);
    assert_eq!(call_resp.header(COOP_LINK_EXPIRES_AT_HEADER), Some("2027-01-01T00:00:00Z"));
    let call_json = call_resp.json_body().ok_or("json")?;
    assert_eq!(call_json["error"]["code"], JSON_RPC_FORBIDDEN);
    call_req.body = serde_json::to_vec(&json!({
        "jsonrpc":"2.0","id":7,"method":"tools/call",
        "params":{"name":"coop_project_list","arguments":{}}
    }))?;
    let call_json = router.handle(&call_req).await.json_body().ok_or("json")?;
    assert_eq!(call_json["result"]["narrowed"], "auto");

    let sse = McpSseEvent::message(String::from("{\"ok\":true}")).to_sse_frame();
    assert!(sse.contains("event: message\n") && sse.contains("data: {\"ok\":true}\n\n"));
    Ok(())
}

#[tokio::test]
async fn router_enforces_readonly_leaf_tiers_subagent_caps_and_gateway_non_recursion() -> TestResult {
    let sessions = McpSessionRegistry::new("env_1", "http://127.0.0.1:8080/mcp");
    let mut ro_req = McpSessionRequest::new("t_ro", "p1");
    ro_req.read_only = true;
    let ro_session = sessions.issue(ro_req);

    let mut smart_req = McpSessionRequest::new("t_smart", "p1");
    smart_req.subagent = true;
    smart_req.profile_tier = Some(McpProfileTier::SmartTiered);
    smart_req.prewarmed_groups = vec![McpExtensionGroup::Browser];
    let smart_session = sessions.issue(smart_req);

    let router = McpServerRouter::new(sessions);
    router.register_tool(Arc::new(EchoTool { name: "task_plan", description: "Update task plan" }));
    router.register_tool(Arc::new(EchoTool { name: "delegate_task", description: "Delegate child" }));
    router.register_tool(Arc::new(EchoTool { name: "preview_open", description: "Open browser preview" }));
    router.register_tool(Arc::new(EchoTool { name: "api_delegate", description: "Stateless API call" }));
    router.register_tool(Arc::new(EchoTool { name: "device_open", description: "Open device" }));
    router.register_tool(Arc::new(EchoTool { name: "coop_project_list", description: "List projects" }));

    let rpc = |token: &str, body: Value| -> Result<McpHttpRequest, serde_json::Error> {
        Ok(McpHttpRequest::new("http://127.0.0.1:8080", serde_json::to_vec(&body)?)
            .with_header("authorization", format!("Bearer {token}")))
    };

    // ReadonlyLeaf lists ONLY read-only leaf tools and hides mutating tools from list & search.
    let ro_list = router
        .handle(&rpc(&ro_session.raw_token, json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }))?)
        .await
        .json_body()
        .ok_or("ro list json")?;
    let ro_names: Vec<&str> = ro_list["result"]["tools"]
        .as_array()
        .ok_or("ro tools")?
        .iter()
        .filter_map(|v| v["name"].as_str())
        .collect();
    assert_eq!(ro_names, vec!["task_plan"]);

    let ro_search = router
        .handle(&rpc(
            &ro_session.raw_token,
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": TOOL_SEARCH_NAME, "arguments": { "query": "preview_open delegate_task" } }
            }),
        )?)
        .await
        .json_body()
        .ok_or("ro search json")?;
    assert_eq!(ro_search["result"]["structuredContent"]["tools"].as_array().map(Vec::len), Some(0));

    // ReadonlyLeaf calling a mutating tool returns JSON_RPC_FORBIDDEN.
    let ro_mut = router
        .handle(&rpc(
            &ro_session.raw_token,
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "delegate_task", "arguments": {} }
            }),
        )?)
        .await
        .json_body()
        .ok_or("ro mut json")?;
    assert_eq!(ro_mut["error"]["code"], JSON_RPC_FORBIDDEN);

    // ReadonlyLeaf can invoke permitted leaf tool.
    let ro_ok = router
        .handle(&rpc(
            &ro_session.raw_token,
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "task_plan", "arguments": { "msg": "ok" } }
            }),
        )?)
        .await
        .json_body()
        .ok_or("ro ok json")?;
    assert_eq!(ro_ok["result"]["tool"], "task_plan");

    // SmartTiered subagent: sees core + prewarmed browser, hides api_delegate (subagent) and device_open (no cap).
    let smart_list = router
        .handle(&rpc(&smart_session.raw_token, json!({ "jsonrpc": "2.0", "id": 5, "method": "tools/list" }))?)
        .await
        .json_body()
        .ok_or("smart list json")?;
    let smart_names: Vec<&str> = smart_list["result"]["tools"]
        .as_array()
        .ok_or("smart tools")?
        .iter()
        .filter_map(|v| v["name"].as_str())
        .collect();
    assert!(smart_names.contains(&"task_plan"));
    assert!(smart_names.contains(&"preview_open"));
    assert!(!smart_names.contains(&"api_delegate"));
    assert!(!smart_names.contains(&"device_open"));
    assert!(!smart_names.contains(&"coop_project_list"));

    // Gateway rejects recursive targets including mcp__coop-code__ prefixed names.
    for target in [COOP_TOOL_CALL_NAME, COOP_TOOL_HELP_NAME, "mcp__coop-code__coop_tool_call"] {
        let rec = router
            .handle(&rpc(
                &smart_session.raw_token,
                json!({
                    "jsonrpc": "2.0", "id": 6, "method": "tools/call",
                    "params": { "name": COOP_TOOL_CALL_NAME, "arguments": { "tool": target } }
                }),
            )?)
            .await
            .json_body()
            .ok_or("rec json")?;
        assert_eq!(rec["error"]["code"], JSON_RPC_INVALID_REQUEST);
    }

    // Gateway delegates permitted extension tool and activates it in exposure.
    let gw_call = router
        .handle(&rpc(
            &smart_session.raw_token,
            json!({
                "jsonrpc": "2.0", "id": 7, "method": "tools/call",
                "params": { "name": COOP_TOOL_CALL_NAME, "arguments": { "tool": "coop_project_list", "args": { "msg": "ls" } } }
            }),
        )?)
        .await
        .json_body()
        .ok_or("gw json")?;
    assert_eq!(gw_call["result"]["tool"], "coop_project_list");
    assert!(router.exposure().is_activated(&smart_session.provider_session_id, "coop_project_list"));

    // Gateway help respects capability/subagent restrictions.
    let gw_help = router
        .handle(&rpc(
            &smart_session.raw_token,
            json!({
                "jsonrpc": "2.0", "id": 8, "method": "tools/call",
                "params": { "name": COOP_TOOL_HELP_NAME, "arguments": { "group": "all" } }
            }),
        )?)
        .await
        .json_body()
        .ok_or("help json")?;
    let help_names: Vec<&str> = gw_help["result"]["structuredContent"]["tools"]
        .as_array()
        .ok_or("help tools")?
        .iter()
        .filter_map(|v| v["name"].as_str())
        .collect();
    assert!(help_names.contains(&"coop_project_list"));
    assert!(!help_names.contains(&"api_delegate"));
    assert!(!help_names.contains(&"device_open"));
    Ok(())
}

#[test]
fn host_availability_gates_discovery_and_calls() {
    let registry = McpSessionRegistry::new("env", "http://127.0.0.1/mcp");
    let disabled = registry.issue(McpSessionRequest::new("t", "p")).scope;
    registry.set_tool_availability(|| (true, true));
    let enabled = registry.issue(McpSessionRequest::new("t", "p")).scope;
    for tool in ["coop_environment_links", "pull_request_read", "ci_logs"] {
        assert!(disabled.authorize_tool_call(tool).is_err());
        assert!(!disabled.is_tool_visible_in_list(tool, false, &McpToolExposure::new()));
        assert!(enabled.authorize_tool_call(tool).is_ok());
    }
}
