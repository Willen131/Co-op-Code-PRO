//! Exercise OAuth approval and replay protection.
//! Temporary credentials and an isolated database.
use super::*;
use coop_mcp::{McpClientRegistration, McpTokenRequest, oauth::compute_pkce_challenge};
use coop_server_runtime::ServerSecretStore;
use coop_sqlite::SqliteKernel;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

struct TestDir(std::path::PathBuf);
impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn isolated_service() -> TestResult<(TestDir, AuthService)> {
    let path = std::env::temp_dir().join(format!("oauth-{}", crate::auth::random_hex(16)));
    std::fs::create_dir(&path)?;
    let dir = TestDir(path);
    let service = AuthService::new(
        Arc::new(SqliteKernel::open(&dir.0.join("test.sqlite"))?),
        Arc::new(ServerSecretStore::new(dir.0.join("secrets"))?),
        "test",
        None,
        None,
    )?;
    Ok((dir, service))
}

fn connection(addr: &str) -> TestResult<Extensions> {
    let mut extensions = Extensions::new();
    extensions.insert(ConnectInfo(addr.parse::<SocketAddr>()?));
    Ok(extensions)
}

#[test]
fn consent_checks_session_scope_denial_and_replay() -> TestResult {
    let (_dir, service) = isolated_service()?;
    let extensions = connection("127.0.0.1:4222")?;
    let engine = McpOAuthEngine::new(vec![7; 32], false);
    let redirect = "http://localhost:4332/cb?keep=yes&code=stale";
    let client = engine.register(&McpClientRegistration {
        redirect_uris: vec![redirect.into()],
        ..Default::default()
    })?;
    let verifier = "v".repeat(43);
    let input = || Authorization {
        client_id: client.client_id.clone(),
        redirect_uri: redirect.into(),
        response_type: "code".into(),
        code_challenge: compute_pkce_challenge(&verifier),
        code_challenge_method: "S256".into(),
        state: Some("a&b=c".into()),
        resource: None,
    };
    let mut headers = HeaderMap::new();
    headers.insert(header::HOST, "localhost:3010".parse()?);
    let mut url = Url::parse("http://localhost:3010/oauth/mcp/authorize")?;
    url.query_pairs_mut()
        .append_pair("client_id", &client.client_id)
        .append_pair("redirect_uri", redirect)
        .append_pair("response_type", "code")
        .append_pair("code_challenge", &input().code_challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", "a&b=c");
    let response = authorize_for(&engine, &headers, url.as_str().parse()?, false);
    assert_eq!(response.status(), StatusCode::FOUND);
    assert_eq!(
        response.headers()[header::LOCATION],
        format!("/connect-agent?{}", url.query().ok_or("missing query")?)
    );
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(response.headers()[header::REFERRER_POLICY], "no-referrer");
    let invalid = authorize_for(
        &engine,
        &headers,
        "/oauth/mcp/authorize?client_id=unknown".parse()?,
        false,
    );
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
    assert!(!invalid.headers().contains_key(header::LOCATION));
    let request = || validate(&engine, &headers, input()).map_err(|_| "validation failed");
    let mut bad = input();
    bad.redirect_uri = "https://wrong.test/cb".into();
    assert!(matches!(
        validate(&engine, &headers, bad),
        Err(Failure::Invalid)
    ));
    let mut bad = input();
    bad.code_challenge.clear();
    assert!(
        matches!(validate(&engine,&headers,bad),Err(Failure::Redirect(url)) if url.contains("error=invalid_request") && !url.contains("code=stale"))
    );
    let anonymous = details(&engine, &service, &headers, request()?);
    assert!(anonymous.get("csrfToken").is_none());
    assert_eq!(anonymous["redirectHost"], "localhost:4332");
    let now = unix_now_secs();
    let scopes = vec!["orchestration:read".into(), "access:write".into()];
    let (cookie, claims) =
        service.issue_session("user", scopes, "browser-session-cookie", None, false, now)?;
    let mut signed = headers.clone();
    signed.insert(header::COOKIE, format!("test={cookie}").parse()?);
    let page = || -> Result<_, &'static str> {
        let data = details(&engine, &service, &signed, request()?);
        assert_eq!(data["oneClickAccess"], json!(["read-only"]));
        data["csrfToken"]
            .as_str()
            .map(String::from)
            .ok_or("missing token")
    };
    let browser = |auth_headers: &HeaderMap, access, token: &str| {
        decide(
            &engine,
            &service,
            auth_headers,
            request()?,
            Decision::BrowserSession {
                access,
                csrf_token: token.into(),
            },
            &extensions,
        )
    };
    let token = page()?;
    assert!(browser(&headers, McpAccess::ReadOnly, &token).is_err());
    assert!(browser(&signed, McpAccess::FullAccess, &token).is_err());
    assert!(browser(&signed, McpAccess::ReadOnly, "invalid").is_err());
    let denied = decide(
        &engine,
        &service,
        &signed,
        request()?,
        Decision::Deny,
        &extensions,
    )?;
    assert!(denied.contains("error=access_denied") && !denied.contains("code="));
    assert!(browser(&signed, McpAccess::ReadOnly, &token).is_err());
    assert_eq!(engine.pending_code_count(), 0);
    let token = page()?;
    let success = Url::parse(&browser(&signed, McpAccess::ReadOnly, &token)?)?;
    let fields: std::collections::HashMap<_, _> = success.query_pairs().into_owned().collect();
    assert_eq!(fields["keep"], "yes");
    assert_eq!(fields["state"], "a&b=c");
    assert_eq!(fields["iss"], "http://localhost:3010");
    let exchange = McpTokenRequest {
        grant_type: "authorization_code".into(),
        code: fields.get("code").cloned(),
        redirect_uri: Some(redirect.into()),
        client_id: Some(client.client_id.clone()),
        code_verifier: Some(verifier.clone()),
        resource: None,
    };
    let urls = McpOAuthUrls::from_origin(&fields["iss"]);
    assert_eq!(
        engine.exchange_code(&urls, &exchange)?.scope,
        "orchestration:read"
    );
    assert!(engine.exchange_code(&urls, &exchange).is_err());
    assert!(browser(&signed, McpAccess::ReadOnly, &token).is_err());
    let token = page()?;
    service.revoke_session(&claims.sid, now)?;
    assert!(browser(&signed, McpAccess::ReadOnly, &token).is_err());
    assert_eq!(engine.pending_code_count(), 0);
    let (_, code) = service.create_pairing_credential(
        "mcp-approval:read-only",
        &["orchestration:read".into()],
        60,
        None,
        now,
    )?;
    assert_eq!(consume_pairing(
        &service,
        &code,
        McpAccess::ReadOnly,
        true,
        false,
        source(&headers, &extensions),
        now
    ), Err(INVALID));
    let pair = |access| {
        decide(
            &engine,
            &service,
            &headers,
            request()?,
            Decision::PairingCode {
                code: code.clone(),
                access,
            },
            &extensions,
        )
    };
    assert!(pair(McpAccess::Auto).is_err());
    assert!(pair(McpAccess::ReadOnly).is_ok());
    assert!(pair(McpAccess::ReadOnly).is_err());
    assert_eq!(engine.pending_code_count(), 1);
    Ok(())
}

#[test]
fn only_unforwarded_loopback_is_local() -> TestResult {
    let peer = connection("[::ffff:127.0.0.1]:3222")?;
    let local = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut headers = HeaderMap::new();
    assert_eq!(source(&headers, &peer), Source::Funnel(local));
    for host in ["LOCALHOST", "127.0.0.1:3010", "[::1]", "[::1]:443"] {
        headers.insert(header::HOST, host.parse()?);
        assert_eq!(source(&headers, &peer), Source::Local(local));
    }
    for host in [
        "example.ts.net", "a.localhost", "localhost@127.0.0.1", "localhost:65536",
        "[localhost]", "127.0.0.1:80:80", "[::1].example", "localhost.", "[::1]:0",
    ] {
        headers.insert(header::HOST, host.parse()?);
        assert_eq!(source(&headers, &peer), Source::Funnel(local));
    }
    headers.insert(header::HOST, "localhost:3010".parse()?);
    for name in ["tailscale-funnel-request", "x-forwarded-for", "x-forwarded-proto",
        "forwarded", "x-real-ip", "x-forwarded-host", "tailscale-user-login"] {
        headers.insert(name, "".parse()?);
        assert_eq!(source(&headers, &peer), Source::Funnel(local));
        headers.remove(name);
    }
    assert_eq!(source(&headers, &Extensions::new()), Source::Funnel(Ipv4Addr::UNSPECIFIED.into()));
    let remote = connection("203.0.113.8:3222")?;
    assert_eq!(source(&headers, &remote), Source::Funnel("203.0.113.8".parse()?));
    headers.append(header::HOST, "localhost".parse()?);
    assert_eq!(source(&headers, &peer), Source::Funnel(local));
    Ok(())
}

#[test]
fn only_the_rightmost_forwarded_address_from_a_loopback_proxy_counts() -> TestResult {
    let proxy = connection("127.0.0.1:3322")?;
    let mut headers = HeaderMap::new();
    headers.insert(header::HOST, "localhost".parse()?);
    headers.append("x-forwarded-for", "198.51.100.1".parse()?);
    headers.append("x-forwarded-for", "127.0.0.1, ::ffff:192.0.2.17 ".parse()?);
    assert_eq!(source(&headers, &proxy), Source::Funnel("192.0.2.17".parse()?));
    let remote = connection("[2001:db8::8]:3333")?;
    assert_eq!(source(&headers, &remote), Source::Funnel("2001:db8::8".parse()?));
    headers.append("x-forwarded-for", "2001:0db8:0:0::9".parse()?);
    assert_eq!(source(&headers, &proxy), Source::Funnel("2001:db8::9".parse()?));
    for last in ["bad", "198.51.100.2,", "", "203.0.113.8:3333"] {
        headers.append("x-forwarded-for", last.parse()?);
        assert_eq!(source(&headers, &proxy), Source::Funnel(Ipv4Addr::LOCALHOST.into()));
    }
    headers.append("x-forwarded-for", axum::http::HeaderValue::from_bytes(&[0xff])?);
    assert_eq!(source(&headers, &proxy), Source::Funnel(Ipv4Addr::LOCALHOST.into()));
    Ok(())
}

fn gateway(service: AuthService) -> Arc<GatewayState> {
    use crate::mobile_files::{MobileFilesConfig, MobileFilesService};
    use crate::tailscale::TailscaleController;
    use crate::ws_rpc::{DefaultWsRpcDispatcher, WsRpcHub};
    use crate::ws_voice::{DefaultVoiceStreamBackend, DeviceHubProxy, VoiceWsState};

    let auth = Arc::new(service);
    Arc::new(GatewayState {
        environment_id: "oauth-test".into(),
        server_port: 3010,
        origin_guard: Default::default(),
        ws_rpc: Arc::new(WsRpcHub::new(auth.clone(), Arc::new(DefaultWsRpcDispatcher))),
        ws_voice: Arc::new(VoiceWsState {
            auth: auth.clone(),
            backend: Arc::new(DefaultVoiceStreamBackend::default()),
        }),
        device_hub: Arc::new(DeviceHubProxy::new(auth.clone(), None)),
        auth,
        mobile_files: Arc::new(MobileFilesService::new(MobileFilesConfig::default())),
        tailscale: Arc::new(TailscaleController::system()),
        mcp_oauth: Arc::new(McpOAuthEngine::new(vec![7; 32], false)),
        mcp_router: None,
        desktop_mobile_token: None,
        desktop_readiness_secret: None,
        mobile_enabled: Default::default(),
    })
}

async fn submit_code(
    state: &Arc<GatewayState>,
    client_id: &str,
    code: &str,
    forwarded: Option<usize>,
) -> TestResult<Value> {
    let mut extensions = connection("127.0.0.1:5333")?;
    extensions.insert(ExternalConsent);
    let mut headers = HeaderMap::new();
    headers.insert(header::HOST, "localhost:3010".parse()?);
    if let Some(n) = forwarded {
        headers.insert(header::HOST, "coop.tail.ts.net".parse()?);
        headers.insert("tailscale-funnel-request", "1".parse()?);
        headers.insert("x-forwarded-proto", "https".parse()?);
        headers.append("x-forwarded-for", format!("192.0.2.{n}").parse()?);
        headers.append("x-forwarded-for", format!("127.0.0.1, 203.0.113.{n}").parse()?);
    }
    let input = DecisionRequest {
        authorization: Authorization {
            client_id: client_id.into(),
            redirect_uri: "http://localhost:4332/cb".into(),
            response_type: "code".into(),
            code_challenge: compute_pkce_challenge(&"v".repeat(43)),
            code_challenge_method: "S256".into(),
            ..Default::default()
        },
        decision: Decision::PairingCode { access: McpAccess::ReadOnly, code: code.into() },
    };
    let response = mcp_oauth_decision(State(state.clone()), extensions, headers, Ok(Json(input))).await;
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 8192).await?;
    let result: Value = serde_json::from_slice(&body)?;
    if result.get("redirectTo").is_some() {
        assert_eq!(status, StatusCode::OK);
    } else {
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(result["_tag"], "AuthMcpApprovalError");
    }
    Ok(result)
}

fn issue(service: &AuthService, now: i64) -> TestResult<(String, String)> {
    Ok(service.create_pairing_credential(
        "mcp-approval:gemini:read-only",
        &["orchestration:read".into()],
        600,
        None,
        now,
    )?)
}

#[tokio::test]
async fn rotating_funnel_headers_cannot_consume_the_local_pairing_budget() -> TestResult {
    let (_dir, service) = isolated_service()?;
    let state = gateway(service);
    let client = state.mcp_oauth.register(&McpClientRegistration {
        redirect_uris: vec!["http://localhost:4332/cb".into()],
        ..Default::default()
    })?;
    let id = &client.client_id;
    let (_, code) = issue(&state.auth, unix_now_secs())?;
    for n in 1..=crate::AUTH_RATE_LIMIT_MAX_ATTEMPTS {
        let response = submit_code(&state, id, &format!("invalid-{n}"), Some(n)).await?;
        assert_eq!(response["message"], if n <= MAX_FAILURES { INVALID } else { LIMITED });
    }
    assert_eq!(submit_code(&state, id, &code, Some(99)).await?["message"], LIMITED);
    assert_eq!(state.mcp_oauth.pending_code_count(), 0);
    let success = submit_code(&state, id, &code, None).await?;
    let redirect = Url::parse(success["redirectTo"].as_str().ok_or("missing redirect")?)?;
    assert!(redirect.query_pairs().any(|(k, v)| k == "code" && !v.is_empty()));
    assert_eq!(state.mcp_oauth.pending_code_count(), 1);
    assert_eq!(submit_code(&state, id, &code, None).await?["message"], INVALID);
    // Consumption changed the credential epoch. The independent global bucket stays full.
    let (_, next) = issue(&state.auth, unix_now_secs())?;
    assert_eq!(submit_code(&state, id, &next, Some(100)).await?["message"], LIMITED);
    Ok(())
}

fn attempt(service: &AuthService, code: &str, n: u8, now: i64) -> Result<(), &'static str> {
    consume_pairing(
        service,
        code,
        McpAccess::ReadOnly,
        false,
        true,
        Source::Funnel(Ipv4Addr::new(203, 0, 113, n).into()),
        now,
    )
}

#[test]
fn concurrent_guesses_share_the_last_attempt_and_cooldown_is_fixed() -> TestResult {
    let (_dir, service) = isolated_service()?;
    let start = 1_800_000_000;
    let (_, code) = issue(&service, start)?;
    for _ in 1..MAX_FAILURES {
        assert_eq!(attempt(&service, "wrong", 1, start), Err(INVALID));
    }
    // Let the transport window expire. The same credential is still active.
    let now = start + crate::AUTH_RATE_LIMIT_WINDOW_SECS;
    let barrier = std::sync::Barrier::new(8);
    let outcomes = std::thread::scope(|scope| -> TestResult<Vec<_>> {
        let mut handles = Vec::new();
        for n in 1..=8 {
            let service = &service;
            let barrier = &barrier;
            handles.push(scope.spawn(move || {
                barrier.wait();
                attempt(service, "wrong", n, now)
            }));
        }
        let mut results = Vec::new();
        for handle in handles {
            results.push(handle.join().map_err(|_| "pairing worker failed")?);
        }
        Ok(results)
    })?;
    assert_eq!(outcomes.iter().filter(|&&r| r == Err(INVALID)).count(), 1);
    assert_eq!(outcomes.iter().filter(|&&r| r == Err(LIMITED)).count(), 7);
    let until = now + crate::AUTH_RATE_LIMIT_WINDOW_SECS;
    assert_eq!(attempt(&service, &code, 9, until - 1), Err(LIMITED));
    assert_eq!(attempt(&service, &code, 10, until), Ok(()));
    Ok(())
}

#[test]
fn a_new_credential_epoch_clears_the_lock_but_client_changes_do_not() -> TestResult {
    let (_dir, service) = isolated_service()?;
    let now = 1_800_000_000;
    let (id, code) = issue(&service, now)?;
    for n in 0..MAX_FAILURES {
        let access = if n % 2 == 0 { McpAccess::Auto } else { McpAccess::ReadOnly };
        let result = consume_pairing(
            &service,
            "wrong",
            access,
            false,
            true,
            Source::Funnel(Ipv4Addr::new(203, 0, 113, n as u8).into()),
            now,
        );
        assert_eq!(result, Err(INVALID));
    }
    assert_eq!(attempt(&service, &code, 1, now), Err(LIMITED));
    let (unrelated, _) = issue(&service, now)?;
    assert_eq!(attempt(&service, &code, 3, now), Err(LIMITED));
    assert!(service.revoke_pairing_link(&unrelated, now)?);
    assert!(service.revoke_pairing_link(&id, now)?);
    let (_, replacement) = issue(&service, now)?;
    assert_eq!(attempt(&service, &replacement, 2, now), Ok(()));
    Ok(())
}

#[test]
fn local_lock_does_not_block_funnel_and_expired_links_do_not_reset_it() -> TestResult {
    let (_dir, service) = isolated_service()?;
    let now = 1_800_000_000;
    let (_, code) = issue(&service, now)?;
    let local = |candidate| {
        consume_pairing(
            &service,
            candidate,
            McpAccess::ReadOnly,
            false,
            true,
            Source::Local(Ipv4Addr::LOCALHOST.into()),
            now,
        )
    };
    for _ in 0..MAX_FAILURES {
        assert_eq!(local("wrong"), Err(INVALID));
    }
    let _expired = issue(&service, now - 600)?;
    assert_eq!(local(&code), Err(LIMITED));
    assert_eq!(attempt(&service, &code, 1, now), Ok(()));
    Ok(())
}

fn issue_ordinary(service: &AuthService, now: i64) -> TestResult<(String, String)> {
    Ok(service.create_pairing_credential(
        "mcp-approval:read-only",
        &["orchestration:read".into()],
        600,
        None,
        now,
    )?)
}

fn ordinary_attempt(service: &AuthService, code: &str, now: i64) -> Result<(), &'static str> {
    consume_pairing(
        service,
        code,
        McpAccess::ReadOnly,
        false,
        false,
        Source::Funnel(Ipv4Addr::new(203, 0, 113, 1).into()),
        now,
    )
}

fn reload_limits(dir: &TestDir, service: &mut AuthService) -> TestResult {
    let path = dir.0.join("pairing-rate-state.json");
    service.pairing_limits = service
        .sqlite
        .read(|db| Ok(PairingLimits::with_state_path(Some(path), db)))??;
    Ok(())
}

#[test]
fn rotating_gemini_keeps_ordinary_failures_across_limiter_rebuilds() -> TestResult {
    let (dir, mut service) = isolated_service()?;
    reload_limits(&dir, &mut service)?;
    let now = unix_now_secs();
    let (_, ordinary) = issue_ordinary(&service, now)?;
    let (id, gemini) = issue(&service, now)?;
    for _ in 0..10 {
        assert_eq!(ordinary_attempt(&service, "wrong", now), Err(INVALID));
        assert_eq!(attempt(&service, "wrong", 1, now), Err(INVALID));
    }
    reload_limits(&dir, &mut service)?;
    assert_eq!(ordinary_attempt(&service, &ordinary, now), Err(LIMITED));
    assert_eq!(attempt(&service, &gemini, 1, now), Err(LIMITED));
    assert!(service.revoke_pairing_link(&id, now)?);
    let (_, next) = issue(&service, now)?;
    service.pairing_limits.begin_external_pair();
    reload_limits(&dir, &mut service)?;
    assert_eq!(ordinary_attempt(&service, &ordinary, now), Err(LIMITED));
    assert_eq!(attempt(&service, &ordinary, 1, now), Err(INVALID));
    attempt(&service, &next, 1, now)?;
    assert_eq!(attempt(&service, &ordinary, 1, now), Err(LIMITED));
    ordinary_attempt(
        &service,
        &ordinary,
        now + crate::AUTH_RATE_LIMIT_WINDOW_SECS,
    )?;
    Ok(())
}

#[test]
fn legacy_mixed_failures_follow_both_live_credentials_and_exclude_phone() -> TestResult {
    use sha2::{Digest, Sha256};

    let (dir, mut service) = isolated_service()?;
    let now = unix_now_secs();
    let (ordinary_id, ordinary) = issue_ordinary(&service, now)?;
    let (gemini_id, gemini) = issue(&service, now)?;
    let (mobile_id, mobile) = service.create_pairing_credential(
        coop_contracts::MOBILE_ACCESS_SUBJECT,
        &["orchestration:read".into()],
        600,
        None,
        now,
    )?;
    let digest = |id: &str| format!("{:x}", Sha256::digest(id.as_bytes()));
    let ids = [digest(&ordinary_id), digest(&gemini_id), digest(&mobile_id)];
    let path = dir.0.join("pairing-rate-state.json");
    let until = now + crate::AUTH_RATE_LIMIT_WINDOW_SECS;
    let shared = json!({
        "local": {"credentials": ids, "count": 10, "locked_until_secs": until},
        "funnel": {"credentials": ids, "count": 9, "locked_until_secs": 0},
    });
    std::fs::write(&path, serde_json::to_vec(&shared)?)?;
    reload_limits(&dir, &mut service)?;
    let saved = std::fs::read_to_string(&path)?;
    assert!(!saved.contains(&digest(&mobile_id)));
    assert_eq!(ordinary_attempt(&service, &mobile, now), Err(INVALID));
    assert_eq!(attempt(&service, &mobile, 1, now), Err(INVALID));
    assert_eq!(ordinary_attempt(&service, &ordinary, now), Err(LIMITED));
    assert_eq!(attempt(&service, &gemini, 1, now), Err(LIMITED));
    let local = |external, code: &str, time| {
        consume_pairing(
            &service,
            code,
            McpAccess::ReadOnly,
            false,
            external,
            Source::Local(Ipv4Addr::LOCALHOST.into()),
            time,
        )
    };
    for (external, code) in [(false, &ordinary), (true, &gemini)] {
        assert_eq!(local(external, code, until - 1), Err(LIMITED));
    }
    service.exchange_pairing_credential(&mobile, None, "POST", "/pair", now)?;
    local(false, &ordinary, until)?;
    local(true, &gemini, until)?;
    Ok(())
}
