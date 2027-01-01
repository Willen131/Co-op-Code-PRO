use crate::{PtySessionPool, ServeOptions, ServerCliMode, ServerSecretStore, SqliteKernel};
use coop_mcp::McpServerRouter;
use coop_mcp::{
    AuthorizeParams, JSON_RPC_FORBIDDEN, McpClientRegistration, McpHttpRequest, McpOAuthUrls,
    McpSessionRequest, McpTokenRequest,
};
use serde_json::{Value, json};
use std::sync::Arc;

const ORIGIN: &str = "http://127.0.0.1:8181";
type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn token(
    engine: &coop_mcp::McpOAuthEngine,
    access: coop_mcp::oauth::McpAccess,
) -> TestResult<String> {
    let urls = McpOAuthUrls::from_origin(ORIGIN);
    let redirect = "http://127.0.0.1:4567/cb";
    let client = engine.register(&McpClientRegistration {
        client_name: Some("same name".into()),
        redirect_uris: vec![redirect.into()],
        software_id: None,
    })?;
    let verifier = "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGH";
    let auth = engine.validate_authorization(
        &urls,
        AuthorizeParams {
            client_id: &client.client_id,
            redirect_uri: redirect,
            response_type: "code",
            code_challenge: &coop_mcp::oauth::compute_pkce_challenge(verifier),
            code_challenge_method: "S256",
            resource: Some(&urls.resource),
            state: None,
        },
    )?;
    let code = engine.approve_access(&auth, access);
    Ok(engine
        .exchange_code(
            &urls,
            &McpTokenRequest {
                grant_type: "authorization_code".into(),
                code: Some(code),
                redirect_uri: Some(redirect.into()),
                client_id: Some(client.client_id),
                code_verifier: Some(verifier.into()),
                resource: Some(urls.resource.clone()),
            },
        )?
        .access_token)
}

async fn call(
    router: &McpServerRouter,
    bearer: &str,
    name: &str,
    args: Value,
) -> TestResult<Value> {
    let body = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}});
    let req = McpHttpRequest::new(ORIGIN, serde_json::to_vec(&body)?)
        .with_header("authorization", format!("Bearer {bearer}"));
    Ok(router.handle(&req).await.json_body().ok_or("no body")?)
}

#[tokio::test]
async fn production_registration_enforces_bearer_scope_and_upload_ownership() -> TestResult {
    let home = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../.tmp")
        .join(format!("mcp-{}", coop_server_gateway::random_hex(12)));
    std::fs::create_dir_all(&home)?;
    let opts = ServeOptions {
        home_dir: home.clone(),
        host: "127.0.0.1".into(),
        port: 8181,
        allow_port_fallback: false,
        static_assets_dir: None,
        share: false,
        no_seed: true,
        mode: ServerCliMode::Server,
        bootstrap_fd: None,
    };
    let db = Arc::new(SqliteKernel::open(&home.join("test.sqlite"))?);
    {
        let shell =
            coop_server_gateway::ws_rpc_shell_store::ShellStore::new(db.clone(), home.clone());
        shell.mutate_project(&json!({"type":"project.create","projectId":"p","title":"test","workspaceRoot":home,"commandId":"create-p"}))?;
        shell.dispatch_command(&json!({"type":"thread.create","projectId":"p","threadId":"t","title":"original","commandId":"create-t"}))?;
    }
    let secrets = Arc::new(ServerSecretStore::new(home.join("secrets"))?);
    let (_, state, _) = crate::build_gateway_state(
        &opts,
        None,
        8181,
        db.clone(),
        secrets,
        PtySessionPool::default(),
    )?;
    let router = state.mcp_router.as_ref().ok_or("router")?;
    use coop_mcp::oauth::McpAccess;
    let read = token(&state.mcp_oauth, McpAccess::ReadOnly)?;
    let write = token(&state.mcp_oauth, McpAccess::ApprovalRequired)?;
    let listing = McpHttpRequest::new(
        ORIGIN,
        serde_json::to_vec(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}))?,
    )
    .with_header("authorization", format!("Bearer {write}"));
    let listed = router
        .handle(&listing)
        .await
        .json_body()
        .ok_or("missing list")?;
    assert!(listed["result"]["tools"].as_array().is_some_and(|tools| {
        tools
            .iter()
            .any(|t| t["name"] == "coop_attachment_prepare_upload")
    }));
    for (origin, credential) in [
        ("http://localhost:8181", read.clone()),
        (ORIGIN, format!("{read}x")),
    ] {
        let req = McpHttpRequest::new(origin, vec![])
            .with_header("authorization", format!("Bearer {credential}"));
        assert_eq!(router.handle(&req).await.status, 401);
    }
    let projects = call(router, &read, "coop_project_list", json!({})).await?;
    let remote = call(
        router,
        &read,
        "coop_project_list",
        json!({"environmentId":"foreign"}),
    )
    .await?;
    assert_eq!(remote["result"]["isError"], true);
    let provider = router
        .sessions()
        .issue(McpSessionRequest::new("t", "codex"));
    let via = call(
        router,
        &provider.raw_token,
        "coop_tool_call",
        json!({"tool":"coop_thread_list","args":{}}),
    )
    .await?;
    assert_eq!(
        via["result"]["structuredContent"]["currentThreadId"], "t",
        "{via}"
    );
    let spoofed=call(router,&provider.raw_token,"coop_tool_call",json!({"tool":"coop_thread_update","args":{"threadId":"t","action":"rename","title":"spoofed","subject":"admin"}})).await?;
    assert_eq!(spoofed["error"]["code"], JSON_RPC_FORBIDDEN);
    let help = call(
        router,
        &provider.raw_token,
        "coop_tool_help",
        json!({"tools":["coop_thread_read","coop_thread_update"]}),
    )
    .await?;
    let available = help["result"]["structuredContent"]["tools"]
        .as_array()
        .ok_or("help")?;
    assert_eq!(available.len(), 1);
    assert_eq!(available[0]["name"], "coop_thread_read");
    let blocked_links = call(
        router,
        &provider.raw_token,
        "coop_tool_call",
        json!({"tool":"coop_environment_links","args":{}}),
    )
    .await?;
    assert_eq!(blocked_links["error"]["code"], JSON_RPC_FORBIDDEN);
    state
        .ws_rpc
        .dispatcher
        .settings()
        .ok_or("settings")?
        .apply_patch(&json!({"linkedEnvironmentsEnabled": true}))?;
    use coop_mcp::McpCapability::*;
    let mut all = McpSessionRequest::new("t","codex");
    all.capabilities=Some([Orchestration, Worktree, PullRequests, Issues, Preview, Device].into_iter().collect());
    let full=router.sessions().issue(all);
    let help = call(router,&full.raw_token,"coop_tool_help",json!({"group":"all"})).await?;
    let discovered=help["result"]["structuredContent"]["tools"].as_array().ok_or("help")?;
    let names:std::collections::BTreeSet<_>=discovered.iter().filter_map(|v|v["name"].as_str()).collect();
    let missing:Vec<_>=coop_mcp::BUILTIN_TOOLS.iter().map(|s|s.name)
        .filter(|name|!matches!(*name,"coop_tool_call"|"coop_tool_help"|"tool_search"|"coop_thread_update") && !names.contains(name)).collect();
    println!("provider business tools={}, missing={missing:?}",names.len());
    assert!(missing.is_empty(),"Missing production handlers: {missing:?}");
    router.sessions().revoke_provider_session(&full.provider_session_id);
    router
        .sessions()
        .revoke_provider_session(&provider.provider_session_id);
    let revoked = listing
        .clone()
        .with_header("authorization", format!("Bearer {}", provider.raw_token));
    assert_eq!(router.handle(&revoked).await.status, 401);
    assert_eq!(
        projects["result"]["structuredContent"]["projects"][0]["id"], "p",
        "{projects}"
    );
    let threads = call(router, &read, "coop_thread_list", json!({"projectId":"p"})).await?;
    assert_eq!(
        threads["result"]["structuredContent"]["threads"][0]["title"], "original",
        "{threads}"
    );
    let search = call(
        router,
        &read,
        "coop_thread_search",
        json!({"query":"original"}),
    )
    .await?;
    assert_eq!(
        search["result"]["structuredContent"]["matches"][0]["threadId"], "t",
        "{search}"
    );
    let args = json!({"upload":{"name":"a.png","mimeType":"image/png","sizeBytes":2}});
    let prepare = "coop_attachment_prepare_upload";
    let mut malformed = args.clone();
    malformed["upload"]["unexpected"] = json!(true);
    let rejected = call(router, &write, prepare, malformed).await?;
    assert_eq!(rejected["result"]["isError"], true);
    assert_eq!(
        call(router, &read, prepare, args.clone()).await?["error"]["code"],
        JSON_RPC_FORBIDDEN
    );
    let prepared = call(router, &write, prepare, args.clone()).await?;
    let result = &prepared["result"]["structuredContent"];
    assert!(result["relativeUrl"].is_string(), "{prepared}");
    let discard = json!({"attachmentId":result["attachmentId"]});
    let session = router
        .sessions()
        .issue(McpSessionRequest::new("absent", "instance"));
    let via = call(
        router,
        &session.raw_token,
        "coop_tool_call",
        json!({"tool":prepare,"args":args}),
    )
    .await?;
    assert_eq!(via["result"]["isError"], true);
    let name = "coop_attachment_discard";
    let other = token(&state.mcp_oauth, McpAccess::FullAccess)?;
    let change = json!({"backgroundActivity":{"profile":"performance"}});
    let prefs = "coop_environment_preferences_update";
    assert_eq!(
        call(router, &write, prefs, change.clone()).await?["error"]["code"],
        JSON_RPC_FORBIDDEN
    );
    let saved = call(router, &other, prefs, change).await?;
    assert_eq!(
        saved["result"]["structuredContent"]["backgroundActivity"]["profile"],
        "performance"
    );
    let env = call(router, &read, "coop_environment_read", json!({})).await?;
    assert_eq!(
        env["result"]["structuredContent"]["preferences"],
        saved["result"]["structuredContent"]
    );
    let create = "coop_project_create";
    assert_eq!(
        call(router, &write, create, json!({"title":"managed"})).await?["error"]["code"],
        JSON_RPC_FORBIDDEN
    );
    let created = call(router, &other, create, json!({"title":"managed"})).await?;
    let id = created["result"]["structuredContent"]["id"]
        .as_str()
        .ok_or("missing project id")?;
    let updated = call(
        router,
        &other,
        "coop_project_update",
        json!({"projectId":id,"title":"updated"}),
    )
    .await?;
    assert_eq!(
        updated["result"]["structuredContent"]["title"], "updated",
        "{updated}"
    );
    let read_back = call(router, &read, "coop_project_read", json!({"projectId":id})).await?;
    assert_eq!(read_back["result"]["structuredContent"]["title"], "updated");
    let denied = call(
        router,
        &other,
        "coop_project_update",
        json!({"projectId":id,"title":"ignored","scripts":[]}),
    )
    .await?;
    assert_eq!(denied["result"]["isError"], true);
    let read_back = call(router, &read, "coop_project_read", json!({"projectId":"p"})).await?;
    assert_eq!(read_back["result"]["structuredContent"]["title"], "test");
    let rename = json!({"threadId":"t","action":"rename","title":"changed"});
    for (bearer, limit) in [
        (&other, "approval-required/default"),
        (&write, "full-access/default"),
        (&other, "full-access/plan"),
    ] {
        let body = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"coop_thread_update","arguments":rename}});
        let req = McpHttpRequest::new(ORIGIN, serde_json::to_vec(&body)?)
            .with_header("authorization", format!("Bearer {bearer}"))
            .with_header("coop-mode-limit", limit);
        assert_eq!(
            router.handle(&req).await.json_body().ok_or("response")?["error"]["code"],
            JSON_RPC_FORBIDDEN
        );
    }
    let renamed = call(router, &other, "coop_thread_update", rename).await?;
    assert_eq!(
        renamed["result"]["structuredContent"]["title"], "changed",
        "{renamed}"
    );
    let detail = call(router, &read, "coop_thread_read", json!({"threadId":"t"})).await?;
    assert_eq!(
        detail["result"]["structuredContent"]["thread"]["title"], "changed",
        "{detail}"
    );
    assert_eq!(
        call(router, &other, name, discard.clone()).await?["result"]["isError"],
        true
    );
    assert_eq!(
        call(router, &write, name, discard.clone()).await?["result"]["structuredContent"],
        json!({})
    );
    assert_eq!(
        call(router, &write, name, discard).await?["result"]["isError"],
        true
    );
    drop(state);
    db.shutdown()?;
    drop(db);
    std::fs::remove_dir_all(home)?;
    Ok(())
}
