//! Verify external MCP OAuth discovery, pairing and PKCE
//! Only ephemeral loopback listeners
use super::*;
use coop_server_gateway::unix_now_secs;
fn access_label(access: McpAccess) -> &'static str {
    match access {
        McpAccess::ReadOnly => "read-only",
        McpAccess::ApprovalRequired => "approval-required",
        McpAccess::AutoAcceptEdits => "auto-accept-edits",
        McpAccess::Auto => "auto",
        McpAccess::FullAccess => "full-access",
    }
}

async fn authorize_and_decide_pairing(
    client: &Client,
    srv: &TestServer,
    client_id: &str,
    redirect_uri: &str,
    verifier: &str,
    access: McpAccess,
    state_param: &str,
) -> TestResult<(String, Value)> {
    let origin = format!("http://{}", srv.addr);
    let resource = format!("{origin}/mcp");
    let challenge = compute_pkce_challenge(verifier);
    let mut auth_url = Url::parse(&format!("{origin}/oauth/mcp/authorize"))?;
    auth_url
        .query_pairs_mut()
        .append_pair("client_id", client_id)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("resource", &resource)
        .append_pair("state", state_param);

    let auth_resp = client.get(auth_url.as_str()).send().await?;
    assert_eq!(auth_resp.status(), StatusCode::FOUND);
    assert_eq!(
        auth_resp
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let location = auth_resp
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .ok_or("missing Location header from /oauth/mcp/authorize")?
        .to_owned();
    assert!(
        location.starts_with("/connect-agent?"),
        "unexpected redirect: {location}"
    );

    let consent = client.get(format!("{origin}{location}")).send().await?;
    assert_eq!(consent.status(), StatusCode::OK);
    let csp = consent
        .headers()
        .get("content-security-policy")
        .and_then(|v| v.to_str().ok())
        .ok_or("missing CSP on /connect-agent")?;
    assert!(csp.contains("frame-ancestors 'none'") && csp.contains("script-src 'nonce-"));
    let html = consent.text().await?;
    assert!(html.contains("Connect an agent") && html.contains("/oauth/mcp/decision"));
    for mode in ["auto", "full-access"] {
        let option = html
            .lines()
            .find(|s| s.contains(&format!("value=\"{mode}\" data-info=")))
            .ok_or("missing access disclosure")?;
        assert!(option.contains("arbitrary commands without asking"));
        assert!(option.contains("outside the workspace"));
    }

    let authorization = json!({
        "client_id": client_id,
        "redirect_uri": redirect_uri,
        "response_type": "code",
        "code_challenge": challenge,
        "code_challenge_method": "S256",
        "resource": resource,
        "state": state_param,
    });
    let label = access_label(access);
    let scopes: Vec<String> = access.scopes().iter().map(|s| (*s).to_owned()).collect();
    let (_, pairing_code) = srv.state.auth.create_pairing_credential(
        &format!("mcp-approval:{label}"),
        &scopes,
        300,
        None,
        unix_now_secs(),
    )?;
    let decision = client
        .post(format!("{origin}/oauth/mcp/decision"))
        .json(&json!({
            "authorization": authorization,
            "decision": { "_tag": "pairing-code", "access": label, "code": pairing_code }
        }))
        .send()
        .await?;
    assert_eq!(decision.status(), StatusCode::OK);
    let body: Value = decision.json().await?;
    let redirect_to = body["redirectTo"].as_str().ok_or("missing redirectTo")?;
    let parsed = Url::parse(redirect_to)?;
    let mut code_out = None;
    let mut state_out = None;
    let mut iss_out = None;
    for (k, v) in parsed.query_pairs() {
        match k.as_ref() {
            "code" => code_out = Some(v.into_owned()),
            "state" => state_out = Some(v.into_owned()),
            "iss" => iss_out = Some(v.into_owned()),
            _ => {}
        }
    }
    assert_eq!(state_out.as_deref(), Some(state_param));
    assert_eq!(iss_out.as_deref(), Some(origin.as_str()));
    let code = code_out
        .filter(|c| !c.is_empty())
        .ok_or("missing code in callback")?;
    Ok((
        code,
        json!({ "authorization": authorization, "pairingCode": pairing_code }),
    ))
}

#[tokio::test]
async fn oauth_pkce_pairing_flow_tools_list_and_runtime_mode_ceiling() -> TestResult {
    let dir = TempDir::new("oauth")?;
    let srv = spawn_external_mcp(
        &dir.0,
        ExternalMcpConfig {
            default_runtime_mode: String::from("auto-accept-edits"),
            ..ExternalMcpConfig::default()
        },
        None,
    )
    .await?;
    let client = no_redirect_client()?;
    let origin = format!("http://{}", srv.addr);
    let resource = format!("{origin}/mcp");

    // 1. /.well-known/* metadata discovery
    for path in [
        "/.well-known/oauth-protected-resource",
        "/.well-known/oauth-protected-resource/mcp",
    ] {
        let resp = client.get(format!("{origin}{path}")).send().await?;
        assert_eq!(resp.status(), StatusCode::OK, "GET {path}");
        let meta: Value = resp.json().await?;
        assert_eq!(meta["resource"], resource);
        let servers = meta["authorization_servers"]
            .as_array()
            .ok_or("missing authorization_servers")?;
        assert!(servers.iter().any(|s| s.as_str() == Some(origin.as_str())));
    }
    let as_resp = client
        .get(format!("{origin}/.well-known/oauth-authorization-server"))
        .send()
        .await?;
    assert_eq!(as_resp.status(), StatusCode::OK);
    let as_meta: Value = as_resp.json().await?;
    assert_eq!(as_meta["issuer"], origin);
    let reg_url = as_meta["registration_endpoint"]
        .as_str()
        .ok_or("missing registration_endpoint")?;
    let tok_url = as_meta["token_endpoint"]
        .as_str()
        .ok_or("missing token_endpoint")?;
    assert_eq!(
        as_meta["authorization_endpoint"],
        format!("{origin}/oauth/mcp/authorize")
    );
    assert!(
        as_meta["code_challenge_methods_supported"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v == "S256"))
    );

    // 2. Dynamic client registration
    let redirect_uri = "http://127.0.0.1:43999/callback";
    let reg_resp = client
        .post(reg_url)
        .json(&json!({ "client_name": "External Test Agent", "redirect_uris": [redirect_uri] }))
        .send()
        .await?;
    assert_eq!(reg_resp.status(), StatusCode::CREATED);
    let reg_json: Value = reg_resp.json().await?;
    assert_eq!(reg_json["token_endpoint_auth_method"], "none");
    let client_id = reg_json["client_id"]
        .as_str()
        .ok_or("missing client_id")?
        .to_owned();

    // 3. Authorize -> /connect-agent -> /oauth/mcp/approval -> /oauth/mcp/decision (full-access)
    let verifier = format!("pkce-verifier-{}", random_hex(24));
    let (auth_code, replay_ctx) = authorize_and_decide_pairing(
        &client,
        &srv,
        &client_id,
        redirect_uri,
        &verifier,
        McpAccess::FullAccess,
        "st-full",
    )
    .await?;

    let approval_resp = client
        .post(format!("{origin}/oauth/mcp/approval"))
        .json(&replay_ctx["authorization"])
        .send()
        .await?;
    assert_eq!(approval_resp.status(), StatusCode::OK);
    let approval_json: Value = approval_resp.json().await?;
    assert_eq!(approval_json["clientName"], "External Test Agent");
    assert_eq!(approval_json["redirectHost"], "127.0.0.1:43999");

    // Replaying the consumed pairing code must fail
    let replay_pair = client
        .post(format!("{origin}/oauth/mcp/decision"))
        .json(&json!({
            "authorization": replay_ctx["authorization"],
            "decision": { "_tag": "pairing-code", "access": "full-access", "code": replay_ctx["pairingCode"] }
        }))
        .send()
        .await?;
    assert_eq!(replay_pair.status(), StatusCode::BAD_REQUEST);

    // 4. Token PKCE exchange + single-use replay rejection + wrong verifier rejection
    let tok_resp = client
        .post(tok_url)
        .json(&json!({
            "grant_type": "authorization_code",
            "code": auth_code,
            "redirect_uri": redirect_uri,
            "client_id": client_id,
            "code_verifier": verifier,
            "resource": resource,
        }))
        .send()
        .await?;
    assert_eq!(tok_resp.status(), StatusCode::OK);
    assert_eq!(tok_resp.headers()["cache-control"], "no-store");
    let tok_json: Value = tok_resp.json().await?;
    assert_eq!(tok_json["claims"]["method"], "external-mcp");
    assert!(tok_json["expires_in"].as_u64().is_some_and(|ttl| ttl > 0));
    assert_eq!(
        tok_json["scope"],
        "orchestration:read orchestration:operate"
    );
    assert_eq!(tok_json["token_type"], "Bearer");
    let access_token = tok_json["access_token"]
        .as_str()
        .ok_or("missing access_token")?
        .to_owned();

    let replay_code = client
        .post(tok_url)
        .json(&json!({
            "grant_type": "authorization_code", "code": auth_code, "redirect_uri": redirect_uri,
            "client_id": client_id, "code_verifier": verifier, "resource": resource,
        }))
        .send()
        .await?;
    assert_eq!(replay_code.status(), StatusCode::BAD_REQUEST);
    assert_eq!(replay_code.json::<Value>().await?["error"], "invalid_grant");

    let bad_verifier = format!("wrong-verifier-{}", random_hex(24));
    let (code_bad_pkce, _) = authorize_and_decide_pairing(
        &client,
        &srv,
        &client_id,
        redirect_uri,
        &verifier,
        McpAccess::ApprovalRequired,
        "st-bad",
    )
    .await?;
    let bad_pkce_resp = client
        .post(tok_url)
        .json(&json!({
            "grant_type": "authorization_code", "code": code_bad_pkce, "redirect_uri": redirect_uri,
            "client_id": client_id, "code_verifier": bad_verifier, "resource": resource,
        }))
        .send()
        .await?;
    assert_eq!(bad_pkce_resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        bad_pkce_resp.json::<Value>().await?["error"],
        "invalid_grant"
    );

    // 5. MCP initialize + tools/list (< 12 KiB & exact 13 tools) + OAuth consent ceiling
    let init = mcp_post(
        &client, srv.addr, Some(&access_token), &[],
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18" } }),
    ).await?;
    assert_eq!(init.status(), StatusCode::OK);
    assert_eq!(
        init.json::<Value>().await?["result"]["capabilities"],
        json!({"tools":{"listChanged":false}})
    );
    assert_tools_list_exact_and_compact(&client, srv.addr, &access_token).await?;

    let blocked = mcp_tool_call(
        &client,
        srv.addr,
        &access_token,
        &[],
        8,
        "tool_search",
        json!({}),
    )
    .await?;
    assert_tool_rejected(&blocked, "internal tool search");
    let caps_full = mcp_tool_call(
        &client,
        srv.addr,
        &access_token,
        &[],
        2,
        "coop_list_capabilities",
        json!({}),
    )
    .await?;
    let sc_full = structured_content(&caps_full, "coop_list_capabilities oauth full consent")?;
    assert_eq!(sc_full["runtimeMode"], "full-access");

    let (code_read, _) = authorize_and_decide_pairing(
        &client,
        &srv,
        &client_id,
        redirect_uri,
        &verifier,
        McpAccess::ReadOnly,
        "st-read",
    )
    .await?;
    let read_token = client
        .post(tok_url)
        .json(&json!({
            "grant_type":"authorization_code","code":code_read,"redirect_uri":redirect_uri,
            "client_id":client_id,"code_verifier":verifier,"resource":resource
        }))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    let reader = read_token["access_token"].as_str().ok_or("reader token")?;
    let workspace = dir.0.join("not-registered");
    std::fs::create_dir_all(&workspace)?;
    let rejected = mcp_tool_call(
        &client,
        srv.addr,
        reader,
        &[],
        4,
        "coop_select_workspace",
        json!({"path":workspace,"create":true}),
    )
    .await?;
    assert_tool_rejected(&rejected, "read-only registration");
    let denied = mcp_tool_call(
        &client,
        srv.addr,
        reader,
        &[],
        5,
        "coop_dispatch_task",
        json!({"workspacePath":workspace,"title":"denied","prompt":"denied"}),
    )
    .await?;
    assert_eq!(denied["error"]["code"], -32003);
    for name in [
        "coop_direct_session",
        "coop_direct_edit",
        "coop_direct_exec",
        "coop_resolve_prompt",
    ] {
        let response = mcp_post(
            &client,
            srv.addr,
            Some(reader),
            &[],
            json!({
                "jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":name,"arguments":{}}
            }),
        )
        .await?;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{name}");
        assert_eq!(response.json::<Value>().await?["error"]["code"], -32003);
    }
    assert_eq!(srv.shell.shell_snapshot()?["projects"], json!([]));

    // Lower consent (approval-required) must narrow below server default_runtime_mode
    let (code_low, _) = authorize_and_decide_pairing(
        &client,
        &srv,
        &client_id,
        redirect_uri,
        &verifier,
        McpAccess::ApprovalRequired,
        "st-low",
    )
    .await?;
    let low_tok_resp = client
        .post(tok_url)
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", &code_low),
            ("redirect_uri", redirect_uri),
            ("client_id", &client_id),
            ("code_verifier", &verifier),
            ("resource", &resource),
        ])
        .send()
        .await?;
    assert_eq!(low_tok_resp.status(), StatusCode::OK);
    let low_tok: Value = low_tok_resp.json().await?;
    let low_access = low_tok["access_token"]
        .as_str()
        .ok_or("missing low access_token")?;
    let caps_low = mcp_tool_call(
        &client,
        srv.addr,
        low_access,
        &[],
        3,
        "coop_list_capabilities",
        json!({}),
    )
    .await?;
    let sc_low = structured_content(&caps_low, "coop_list_capabilities approval-required")?;
    assert_eq!(sc_low["runtimeMode"], "approval-required");
    Ok(())
}

#[tokio::test]
async fn oauth_errors_are_structured_and_do_not_echo_input() -> TestResult {
    let dir = TempDir::new("oauth-errors")?;
    let srv = spawn_external_mcp(&dir.0, ExternalMcpConfig::default(), None).await?;
    let client = no_redirect_client()?;
    for (path, body, expected) in [
        (
            "register",
            r#"{"redirect_uris":["http://private.invalid/secret"]}"#,
            "invalid_redirect_uri",
        ),
        (
            "register",
            r#"{"redirect_uris":"secret"}"#,
            "invalid_client_metadata",
        ),
        (
            "token",
            r#"{"grant_type":"secret"}"#,
            "unsupported_grant_type",
        ),
        (
            "token",
            r#"{"grant_type":"authorization_code","code":"secret"}"#,
            "invalid_request",
        ),
        ("token", r#"{"code":"secret""#, "invalid_request"),
    ] {
        let response = client
            .post(format!("http://{}/oauth/mcp/{path}", srv.addr))
            .header("content-type", "application/json")
            .body(body)
            .send()
            .await?;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(response.headers()["cache-control"], "no-store");
        let value = response.json::<Value>().await?;
        assert_eq!(value["error"], expected);
        assert!(
            value["error_description"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        );
        assert!(!value.to_string().contains("secret"));
    }
    Ok(())
}

#[tokio::test]
async fn register_and_approval_limit_each_proxy_source_independently() -> TestResult {
    let dir = TempDir::new("oauth-limits")?;
    let srv = spawn_external_mcp(&dir.0, ExternalMcpConfig::default(), None).await?;
    let client = no_redirect_client()?;
    for path in ["register", "approval"] {
        let request = || {
            client
                .post(format!("http://{}/oauth/mcp/{path}", srv.addr))
                .header("host", "test.example.ts.net")
                .header("x-forwarded-proto", "https")
                .json(&json!({}))
        };
        for n in 0..coop_server_gateway::AUTH_RATE_LIMIT_MAX_ATTEMPTS {
            let response = request()
                .header("x-forwarded-for", format!("192.0.2.{n}, 203.0.113.1"))
                .send()
                .await?;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        }
        let blocked = request()
            .header("x-forwarded-for", "203.0.113.1")
            .send()
            .await?;
        assert_eq!(blocked.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(blocked.headers().contains_key("retry-after"));
        let other = request()
            .header("x-forwarded-for", "203.0.113.2")
            .send()
            .await?;
        assert_eq!(other.status(), StatusCode::BAD_REQUEST);
        let local = client
            .post(format!("http://{}/oauth/mcp/{path}", srv.addr))
            .json(&json!({}))
            .send()
            .await?;
        assert_eq!(local.status(), StatusCode::BAD_REQUEST);
        for n in 1..=coop_server_gateway::AUTH_RATE_LIMIT_MAX_ATTEMPTS {
            let direct = client
                .post(format!("http://{}/oauth/mcp/{path}", srv.addr))
                .header("x-forwarded-for", format!("198.51.100.{n}"))
                .json(&json!({}))
                .send()
                .await?;
            let expected = if n == coop_server_gateway::AUTH_RATE_LIMIT_MAX_ATTEMPTS {
                StatusCode::TOO_MANY_REQUESTS
            } else {
                StatusCode::BAD_REQUEST
            };
            assert_eq!(direct.status(), expected);
        }
    }
    Ok(())
}
