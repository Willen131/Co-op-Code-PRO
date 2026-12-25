//! Regression tests for oauth_approval.
use super::*;
use coop_mcp::{McpClientRegistration, McpTokenRequest, oauth::compute_pkce_challenge};
use coop_server_runtime::ServerSecretStore;
use coop_sqlite::SqliteKernel;

type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

struct TestDir(std::path::PathBuf);
impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn consent_checks_session_scope_denial_and_replay() -> TestResult {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../target/tmp");
    std::fs::create_dir_all(&root)?;
    let path = root.join(format!("oauth-{}", crate::auth::random_hex(16)));
    std::fs::create_dir(&path)?;
    let dir = TestDir(path);
    let service = AuthService::new(
        Arc::new(SqliteKernel::open(&dir.0.join("test.sqlite"))?),
        Arc::new(ServerSecretStore::new(dir.0.join("secrets"))?),
        "test",
        None,
        None,
    )?;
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
    let response = authorize(&engine, &headers, url.as_str().parse()?);
    assert_eq!(response.status(), StatusCode::FOUND);
    assert_eq!(
        response.headers()[header::LOCATION],
        format!("/connect-agent?{}", url.query().ok_or("missing query")?)
    );
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(response.headers()[header::REFERRER_POLICY], "no-referrer");
    let invalid = authorize(
        &engine,
        &headers,
        "/oauth/mcp/authorize?client_id=unknown".parse()?,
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
            "test",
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
        "test",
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
    assert!(!consume_pairing(
        &service,
        &code,
        McpAccess::ReadOnly,
        true,
        now
    ));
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
            "test",
        )
    };
    assert!(pair(McpAccess::Auto).is_err());
    assert!(pair(McpAccess::ReadOnly).is_ok());
    assert!(pair(McpAccess::ReadOnly).is_err());
    assert_eq!(engine.pending_code_count(), 1);
    Ok(())
}
