use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use axum::http::Method;
use coop_mcp::McpOAuthEngine;
use coop_server_gateway::auth::{
    AuthRateLimiter, AuthService, WebSocketTicketUse, scoped_cookie_name, unix_now_secs,
};
use coop_server_gateway::dpop::{
    DpopError, DpopJwk, jwk_thumbprint, sign_dpop_proof, verify_dpop_proof,
};
use coop_server_gateway::http_routes::GatewayRouter;
use coop_server_gateway::mobile_files::{MobileFilesConfig, MobileFilesService};
use coop_server_gateway::origin_guard::{
    OriginGuardConfig, ServerMode, evaluate_origin, validate_host_header,
};
use coop_server_gateway::tailscale::TailscaleController;
use coop_server_gateway::ws_rpc::{DefaultWsRpcDispatcher, WsRpcHub};
use coop_server_gateway::ws_voice::{DefaultVoiceStreamBackend, DeviceHubProxy, VoiceWsState};
use coop_server_gateway::{GatewayState, random_hex};
use coop_server_runtime::ServerSecretStore;
use coop_sqlite::SqliteKernel;
use p256::ecdsa::SigningKey;
use parking_lot::RwLock;
use rand::rngs::OsRng;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

struct TempGatewayDir(PathBuf);

impl TempGatewayDir {
    fn new(tag: &str) -> TestResult<Self> {
        let dir = std::env::temp_dir().join(format!("coop-gw-{tag}-{}", random_hex(8)));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempGatewayDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn build_test_state(
    dir: &std::path::Path,
    origin_cfg: OriginGuardConfig,
) -> TestResult<Arc<GatewayState>> {
    let sqlite = Arc::new(SqliteKernel::open(&dir.join("state.sqlite"))?);
    let secrets = Arc::new(ServerSecretStore::new(dir.join("secrets"))?);
    let auth = Arc::new(AuthService::new(
        sqlite,
        secrets,
        scoped_cookie_name(18080, Some("test")),
        Some(String::from("dev-reusable-secret-token")),
        Some(String::from("desktop-bootstrap-secret")),
    )?);
    let ws_rpc = Arc::new(WsRpcHub::new(
        Arc::clone(&auth),
        Arc::new(DefaultWsRpcDispatcher),
    ));
    let ws_voice = Arc::new(VoiceWsState {
        auth: Arc::clone(&auth),
        backend: Arc::new(DefaultVoiceStreamBackend::default()),
    });
    let device_hub = Arc::new(DeviceHubProxy::new(Arc::clone(&auth), None));
    let mobile_files = Arc::new(MobileFilesService::new(MobileFilesConfig::default()));
    let tailscale = Arc::new(TailscaleController::system());
    let mcp_oauth = Arc::new(McpOAuthEngine::generate_random(true));
    Ok(Arc::new(GatewayState {
        environment_id: String::from("env_test_1"),
        server_port: 18080,
        origin_guard: Arc::new(RwLock::new(origin_cfg)),
        auth,
        ws_rpc,
        ws_voice,
        device_hub,
        mobile_files,
        tailscale,
        mcp_oauth,
        mcp_router: None,
        desktop_mobile_token: Some("a".repeat(64)),
        desktop_readiness_secret: Some(String::from("readiness-secret")),
        mobile_enabled: Arc::new(RwLock::new(false)),
    }))
}

async fn spawn_gateway(state: Arc<GatewayState>) -> TestResult<SocketAddr> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let router = GatewayRouter::build(state);
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    Ok(addr)
}

#[test]
fn desktop_webview2_and_webkitgtk_origins_require_desktop_mode_and_loopback_peer() -> TestResult {
    let desktop_cfg = OriginGuardConfig {
        server_mode: ServerMode::Desktop,
        ..OriginGuardConfig::default()
    };
    let web_cfg = OriginGuardConfig {
        server_mode: ServerMode::Web,
        ..OriginGuardConfig::default()
    };
    let loopback_v4 = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let loopback_v6 = IpAddr::V6(Ipv6Addr::LOCALHOST);
    let remote_ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50));

    for origin in [
        "coop-code://app",
        "coop-code-dev://app",
        "http://coop-code.localhost",
        "coop-code://localhost",
    ] {
        let ok_v4 = evaluate_origin(
            "/api/auth/session",
            &Method::GET,
            "127.0.0.1",
            Some(origin),
            loopback_v4,
            &desktop_cfg,
        )?;
        assert_eq!(ok_v4.cors_allow_origin.as_deref(), Some(origin));
        assert!(!ok_v4.allow_credentials);

        let ok_v6 = evaluate_origin(
            "/api/auth/session",
            &Method::GET,
            "::1",
            Some(origin),
            loopback_v6,
            &desktop_cfg,
        )?;
        assert_eq!(ok_v6.cors_allow_origin.as_deref(), Some(origin));
        assert!(!ok_v6.allow_credentials);

        assert!(
            evaluate_origin(
                "/api/auth/session",
                &Method::GET,
                "127.0.0.1",
                Some(origin),
                loopback_v4,
                &web_cfg,
            )
            .is_err(),
            "desktop origin `{origin}` must fail in Web mode"
        );
        assert!(
            evaluate_origin(
                "/api/auth/session",
                &Method::GET,
                "127.0.0.1",
                Some(origin),
                remote_ip,
                &desktop_cfg,
            )
            .is_err(),
            "desktop origin `{origin}` must fail for non-loopback peer"
        );
    }

    assert!(
        evaluate_origin(
            "/api/auth/session",
            &Method::GET,
            "127.0.0.1",
            Some("http://evil.localhost"),
            loopback_v4,
            &desktop_cfg,
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn host_header_guard_and_mobile_origin_enforcement() -> TestResult {
    let cfg = OriginGuardConfig {
        server_mode: ServerMode::Desktop,
        desktop_mobile_access: true,
        active_tailnet_hosts: vec![String::from("mybox.tail123.ts.net")],
        paired_mobile_origin: Some(String::from("https://mybox.tail123.ts.net")),
        ..OriginGuardConfig::default()
    };
    assert_eq!(validate_host_header("127.0.0.1:4200", &cfg)?, "127.0.0.1");
    assert_eq!(validate_host_header("[::1]:4200", &cfg)?, "::1");
    assert_eq!(validate_host_header("localhost", &cfg)?, "localhost");
    assert_eq!(validate_host_header("coop-code.localhost", &cfg)?, "coop-code.localhost");
    assert_eq!(
        validate_host_header("mybox.tail123.ts.net", &cfg)?,
        "mybox.tail123.ts.net"
    );
    assert!(validate_host_header("evil.example:80", &cfg).is_err());
    assert!(validate_host_header("127.0.0.1@evil.example", &cfg).is_err());

    let loopback = IpAddr::V4(Ipv4Addr::LOCALHOST);
    assert!(
        evaluate_origin(
            "/api/mobile/files",
            &Method::POST,
            "mybox.tail123.ts.net",
            Some("https://mybox.tail123.ts.net"),
            loopback,
            &cfg,
        )
        .is_ok()
    );
    assert!(
        evaluate_origin(
            "/api/mobile/files",
            &Method::POST,
            "mybox.tail123.ts.net",
            Some("http://coop-code.localhost"),
            loopback,
            &cfg,
        )
        .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn mcp_rejects_any_origin_with_403_before_auth_and_desktop_cors_omits_credentials() -> TestResult {
    let dir = TempGatewayDir::new("mcp-origin")?;
    let state = build_test_state(&dir.0, OriginGuardConfig::default())?;
    let addr = spawn_gateway(state).await?;
    let client = reqwest::Client::new();

    for origin in [
        "coop-code://app",
        "http://coop-code.localhost",
        "coop-code://localhost",
        "https://attacker.example",
    ] {
        let resp = client
            .post(format!("http://{addr}/mcp"))
            .header("Origin", origin)
            .body("{}")
            .send()
            .await?;
        assert_eq!(resp.status(), 403, "/mcp must 403 for Origin `{origin}`");
    }

    let no_origin = client
        .post(format!("http://{addr}/mcp"))
        .body("{}")
        .send()
        .await?;
    assert_eq!(no_origin.status(), 401);
    assert!(no_origin.headers().contains_key("www-authenticate"));

    let webview2 = client
        .get(format!("http://{addr}/.well-known/coop/environment"))
        .header("Origin", "http://coop-code.localhost")
        .send()
        .await?;
    assert_eq!(webview2.status(), 200);
    assert_eq!(
        webview2
            .headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some("http://coop-code.localhost")
    );
    assert!(
        !webview2
            .headers()
            .contains_key("access-control-allow-credentials")
    );
    Ok(())
}

#[test]
fn es256_dpop_proof_verification_replay_rejection_and_private_jwk_block() -> TestResult {
    let dir = TempGatewayDir::new("dpop-replay")?;
    let secrets = ServerSecretStore::new(dir.0.join("secrets"))?;
    let key = SigningKey::random(&mut OsRng);
    let now = unix_now_secs();
    let htu = "http://127.0.0.1:18080/oauth/token";
    let (jwt, jkt) = sign_dpop_proof(&key, "jti-unique-1", "POST", htu, now, Some("tok-1"))?;

    let verified = verify_dpop_proof(&jwt, "POST", htu, Some("tok-1"), now, &secrets)?;
    assert_eq!(verified.jkt, jkt);
    assert_eq!(verified.jti, "jti-unique-1");

    let replay = verify_dpop_proof(&jwt, "POST", htu, Some("tok-1"), now, &secrets);
    assert_eq!(replay, Err(DpopError::Replay));

    let stale = sign_dpop_proof(&key, "jti-stale", "POST", htu, now - 400, None)?.0;
    assert!(matches!(
        verify_dpop_proof(&stale, "POST", htu, None, now, &secrets),
        Err(DpopError::ClaimMismatch(_))
    ));

    let bad_jwk = DpopJwk {
        kty: String::from("EC"),
        crv: String::from("P-256"),
        x: String::from("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"),
        y: String::from("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"),
        d: Some(String::from("secret-private-scalar")),
    };
    assert!(matches!(jwk_thumbprint(&bad_jwk), Err(DpopError::InvalidJwk(_))));
    Ok(())
}

#[tokio::test]
async fn logout_revokes_sqlite_session_and_expires_cookies() -> TestResult {
    let dir = TempGatewayDir::new("logout")?;
    let state = build_test_state(&dir.0, OriginGuardConfig::default())?;
    let cookie_name = state.auth.cookie_name().to_owned();
    let addr = spawn_gateway(state).await?;
    let client = reqwest::Client::new();

    let login = client
        .post(format!("http://{addr}/api/auth/browser-session"))
        .json(&serde_json::json!({ "devToken": "dev-reusable-secret-token" }))
        .send()
        .await?;
    assert_eq!(login.status(), 200);
    let body: serde_json::Value = login.json().await?;
    let token = body
        .get("token")
        .and_then(serde_json::Value::as_str)
        .ok_or("missing token in browser-session response")?;
    let cookie_header = format!("{cookie_name}={token}");

    let before = client
        .get(format!("http://{addr}/api/auth/session"))
        .header("Cookie", &cookie_header)
        .send()
        .await?;
    assert_eq!(before.status(), 200);

    let logout = client
        .post(format!("http://{addr}/api/auth/logout"))
        .header("Cookie", &cookie_header)
        .send()
        .await?;
    assert_eq!(logout.status(), 200);
    let set_cookies: Vec<String> = logout
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok().map(ToOwned::to_owned))
        .collect();
    assert!(
        set_cookies.iter().any(|c| c.contains(&cookie_name) && c.contains("Max-Age=0")),
        "logout must expire scoped session cookie: {set_cookies:?}"
    );

    let after = client
        .get(format!("http://{addr}/api/auth/session"))
        .header("Cookie", &cookie_header)
        .send()
        .await?;
    assert_eq!(after.status(), 200);
    let after_json: serde_json::Value = after.json().await?;
    assert_eq!(after_json["authenticated"], false);
    assert!(after_json["auth"]["sessionCookieName"].is_string());

    let protected = client
        .get(format!("http://{addr}/api/projects"))
        .header("Cookie", &cookie_header)
        .send()
        .await?;
    assert_eq!(protected.status(), 401);
    Ok(())
}

#[test]
fn dpop_one_hour_renewal_ws_tickets_and_auth_rate_limiter() -> TestResult {
    let dir = TempGatewayDir::new("dpop-renew-ws")?;
    let state = build_test_state(&dir.0, OriginGuardConfig::default())?;
    let now = unix_now_secs();
    let scopes = vec![String::from("orchestration:read"), String::from("orchestration:operate")];
    let (_id, cred) = state
        .auth
        .create_pairing_credential("paired-user", &scopes, 180, Some("laptop"), now)?;

    let key = SigningKey::random(&mut OsRng);
    let htu = "http://127.0.0.1:18080/oauth/token";
    let (proof1, jkt) = sign_dpop_proof(&key, "jti-pair-1", "POST", htu, now, None)?;
    let (token1, claims1) =
        state
            .auth
            .exchange_pairing_credential(&cred, Some(&proof1), "POST", htu, now)?;
    assert_eq!(claims1.jkt.as_deref(), Some(jkt.as_str()));
    assert_eq!(claims1.rnw, Some(1));
    assert_eq!(claims1.exp - claims1.iat, 3_600);

    // One-time pairing credential cannot be reused.
    let (proof_dup, _) = sign_dpop_proof(&key, "jti-pair-2", "POST", htu, now, None)?;
    assert!(
        state
            .auth
            .exchange_pairing_credential(&cred, Some(&proof_dup), "POST", htu, now)
            .is_err()
    );

    // Renew 2 hours later (past 1h access TTL, still inside 30d window).
    let later = now + 7_200;
    let (proof_renew, _) = sign_dpop_proof(&key, "jti-renew-1", "POST", htu, later, None)?;
    let (token2, claims2) =
        state
            .auth
            .renew_dpop_access_token(&token1, &proof_renew, "POST", htu, later)?;
    assert_eq!(claims2.sid, claims1.sid);
    assert!(claims2.exp > later);
    let active = state.auth.verify_session_token(&token2, later)?;

    // 5m WS tickets: `rpc` binds jkt (requires DPoP proof), `media` omits jkt (reusable).
    let (rpc_ticket, rpc_claims) = state
        .auth
        .issue_ws_ticket(&active, WebSocketTicketUse::Rpc, later)?;
    assert_eq!(rpc_claims.jkt.as_deref(), Some(jkt.as_str()));
    assert_eq!(rpc_claims.exp - rpc_claims.iat, 300);
    let ws_htu = "http://127.0.0.1:18080/ws";
    let (ws_proof, _) = sign_dpop_proof(&key, "jti-ws-1", "GET", ws_htu, later, Some(&rpc_ticket))?;
    assert!(
        state
            .auth
            .verify_ws_ticket(&rpc_ticket, WebSocketTicketUse::Rpc, Some(&ws_proof), "GET", ws_htu, later)
            .is_ok()
    );
    // Replaying same WS DPoP proof fails.
    assert!(
        state
            .auth
            .verify_ws_ticket(&rpc_ticket, WebSocketTicketUse::Rpc, Some(&ws_proof), "GET", ws_htu, later)
            .is_err()
    );

    let (media_ticket, media_claims) = state
        .auth
        .issue_ws_ticket(&active, WebSocketTicketUse::Media, later)?;
    assert!(media_claims.jkt.is_none());
    assert!(
        state
            .auth
            .verify_ws_ticket(&media_ticket, WebSocketTicketUse::Media, None, "GET", ws_htu, later)
            .is_ok()
    );
    assert!(
        state
            .auth
            .verify_ws_ticket(&media_ticket, WebSocketTicketUse::Media, None, "GET", ws_htu, later)
            .is_ok()
    );

    // Rate limiter: 30 req / 60s allowed, 31st blocked.
    let mut limiter = AuthRateLimiter::default();
    for _ in 0..30 {
        limiter.check_and_record("127.0.0.1", now)?;
    }
    assert!(limiter.check_and_record("127.0.0.1", now).is_err());
    Ok(())
}

#[tokio::test]
async fn readiness_hmac_environment_oauth_session_ws_and_restart_parity() -> TestResult {
    let dir = TempGatewayDir::new("contract-parity")?;
    let origin_cfg = OriginGuardConfig {
        bound_port: Some(18080),
        ..OriginGuardConfig::default()
    };
    let state = build_test_state(&dir.0, origin_cfg)?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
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
    let client = reqwest::Client::new();

    // 1. Unified readiness HMAC route + alias
    let expected_proof = coop_server_gateway::compute_desktop_readiness_proof(
        "readiness-secret",
        "nonce-abc",
    )
    .ok_or("expected readiness proof")?;
    assert_eq!(expected_proof.len(), 64);
    for path in [
        "/.well-known/coop-code/desktop-readiness?challenge=nonce-abc",
        "/api/desktop/readiness?challenge=nonce-abc",
    ] {
        let resp = client.get(format!("http://{addr}{path}")).send().await?;
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await?;
        assert_eq!(body["ok"], true);
        assert_eq!(body["proof"].as_str(), Some(expected_proof.as_str()));
    }

    // 2. /.well-known/coop/environment full contract
    let env_resp = client
        .get(format!("http://{addr}/.well-known/coop/environment"))
        .send()
        .await?;
    assert_eq!(env_resp.status(), 200);
    let env_json: serde_json::Value = env_resp.json().await?;
    assert_eq!(env_json["environmentId"], "env_test_1");
    assert!(env_json["label"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(env_json["platform"]["os"].is_string());
    assert!(env_json["platform"]["arch"].is_string());
    assert!(env_json["serverVersion"].is_string());
    assert_eq!(env_json["orchestrationProtocolVersion"], 2);
    assert_eq!(env_json["authMode"], "desktop-managed-local");
    assert_eq!(env_json["capabilities"]["repositoryIdentity"], false);
    assert_eq!(env_json["capabilities"]["mcpModeLimitHeader"], true);
    assert_eq!(env_json["capabilities"]["linkFence"], true);

    // 3. Unauthenticated /api/auth/session returns 200 { authenticated: false, auth }
    let unauth = client
        .get(format!("http://{addr}/api/auth/session"))
        .send()
        .await?;
    assert_eq!(unauth.status(), 200);
    let unauth_json: serde_json::Value = unauth.json().await?;
    assert_eq!(unauth_json["authenticated"], false);
    assert_eq!(unauth_json["auth"]["policy"], "desktop-managed-local");

    // 4. /oauth/token form-urlencoded + JSON desktopBootstrapToken exchange
    let form_resp = client
        .post(format!("http://{addr}/oauth/token"))
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body("grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Atoken-exchange&subject_token=desktop-bootstrap-secret&subject_token_type=urn%3Acoop%3Aparams%3Aoauth%3Atoken-type%3Aenvironment-bootstrap&requested_token_type=urn%3Aietf%3Aparams%3Aoauth%3Atoken-type%3Aaccess_token")
        .send()
        .await?;
    assert_eq!(form_resp.status(), 200);
    let form_json: serde_json::Value = form_resp.json().await?;
    assert_eq!(form_json["token_type"], "Bearer");
    assert_eq!(
        form_json["issued_token_type"],
        "urn:ietf:params:oauth:token-type:access_token"
    );
    let scope_str = form_json["scope"].as_str().ok_or("missing scope")?;
    assert!(!scope_str.contains('*'));
    assert!(scope_str.contains("orchestration:read"));
    let bearer_tok = form_json["access_token"]
        .as_str()
        .ok_or("missing access_token")?
        .to_owned();

    let json_tok_resp = client
        .post(format!("http://{addr}/oauth/token"))
        .json(&serde_json::json!({ "desktopBootstrapToken": "desktop-bootstrap-secret" }))
        .send()
        .await?;
    assert_eq!(json_tok_resp.status(), 200);

    // 5. Authenticated /api/auth/session + WS ticket with persisted desktop bootstrap session
    for tok in [bearer_tok.as_str(), "desktop-bootstrap-secret"] {
        let sess_resp = client
            .get(format!("http://{addr}/api/auth/session"))
            .header("Authorization", format!("Bearer {tok}"))
            .send()
            .await?;
        assert_eq!(sess_resp.status(), 200);
        let sess_json: serde_json::Value = sess_resp.json().await?;
        assert_eq!(sess_json["authenticated"], true);
        assert_eq!(sess_json["role"], "admin");
        assert_eq!(sess_json["environmentId"], "env_test_1");
        assert_eq!(sess_json["sessionMethod"], "bearer-access-token");
        let scopes = sess_json["scopes"].as_array().ok_or("scopes must be array")?;
        assert_eq!(scopes.len(), coop_server_gateway::AUTH_ADMIN_CLIENT_SCOPES.len());
        assert!(!scopes.iter().any(|v| v.as_str() == Some("*")));
        let exp_str = sess_json["expiresAt"].as_str().ok_or("ISO-8601 expiresAt")?;
        assert!(exp_str.ends_with('Z') && exp_str.contains('T'));

        let ws_resp = client
            .post(format!("http://{addr}/api/auth/websocket-ticket/rpc"))
            .header("Authorization", format!("Bearer {tok}"))
            .send()
            .await?;
        assert_eq!(ws_resp.status(), 200);
        let ws_json: serde_json::Value = ws_resp.json().await?;
        let ticket = ws_json["ticket"].as_str().ok_or("missing ws ticket")?;
        assert!(ws_json["expiresAt"].as_str().is_some_and(|s| s.ends_with('Z')));
        state.auth.verify_ws_ticket(
            ticket,
            WebSocketTicketUse::Rpc,
            None,
            "GET",
            &format!("http://{addr}/ws"),
            unix_now_secs(),
        )?;
    }

    // 6. Browser-session with desktop bootstrap + survival across AuthService restart
    let bs_resp = client
        .post(format!("http://{addr}/api/auth/browser-session"))
        .json(&serde_json::json!({ "credential": "desktop-bootstrap-secret" }))
        .send()
        .await?;
    assert_eq!(bs_resp.status(), 200);
    let bs_json: serde_json::Value = bs_resp.json().await?;
    assert_eq!(bs_json["authenticated"], true);
    assert_eq!(bs_json["sessionMethod"], "browser-session-cookie");
    let cookie_tok = bs_json["token"].as_str().ok_or("missing cookie token")?.to_owned();

    // Simulate clean backend restart against same SQLite + secrets dir
    drop(client);
    drop(state);
    let _ = stop_tx.send(());
    let _ = server.await;
    let restarted = AuthService::new(
        Arc::new(SqliteKernel::open(&dir.0.join("state.sqlite"))?),
        Arc::new(ServerSecretStore::new(dir.0.join("secrets"))?),
        scoped_cookie_name(18080, Some("test")),
        None,
        Some(String::from("desktop-bootstrap-secret")),
    )?
    .with_bootstrap_secret(Some(String::from("readiness-secret")))?;
    let now = unix_now_secs();
    assert!(restarted.verify_session_token(&bearer_tok, now).is_ok());
    assert!(restarted.verify_session_token(&cookie_tok, now).is_ok());
    Ok(())
}

#[test]
fn desktop_loopback_bound_port_origins_allowed_while_mcp_blocked() -> TestResult {
    let cfg = OriginGuardConfig {
        server_mode: ServerMode::Desktop,
        bound_port: Some(45123),
        ..OriginGuardConfig::default()
    };
    let loopback = IpAddr::V4(Ipv4Addr::LOCALHOST);
    for origin in [
        "http://127.0.0.1:45123",
        "http://localhost:45123",
        "http://coop-code.localhost",
    ] {
        let ok = evaluate_origin("/api/auth/session", &Method::GET, "127.0.0.1", Some(origin), loopback, &cfg)?;
        assert_eq!(ok.cors_allow_origin.as_deref(), Some(origin));
        assert!(evaluate_origin("/mcp", &Method::POST, "127.0.0.1", Some(origin), loopback, &cfg).is_err());
    }
    assert!(evaluate_origin("/api/auth/session", &Method::GET, "127.0.0.1", Some("http://127.0.0.1:9999"), loopback, &cfg).is_err());
    assert!(evaluate_origin("/api/auth/session", &Method::GET, "127.0.0.1", Some("http://evil.localhost"), loopback, &cfg).is_err());
    Ok(())
}
