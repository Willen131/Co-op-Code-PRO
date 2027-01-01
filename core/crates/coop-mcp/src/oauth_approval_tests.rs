//! Regression tests for oauth.
use super::*;

#[test]
fn approval_is_bound_to_state_and_issuer() -> Result<(), McpError> {
    let now = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let clock = now.clone();
    let engine = McpOAuthEngine::with_clock(vec![42; 32], false, Arc::new(move || {
        clock.load(std::sync::atomic::Ordering::Relaxed)
    }));
    let redirect = "http://localhost:4312/cb";
    let client = engine.register(&McpClientRegistration {
        redirect_uris: vec![redirect.into()],
        ..Default::default()
    })?;
    let mut auth = AuthorizationRequest {
        client,
        redirect_uri: redirect.into(),
        code_challenge: compute_pkce_challenge(&"v".repeat(43)),
        state: Some("original".into()),
        resource: "https://example.test/mcp".into(),
        issuer: "https://example.test".into(),
    };
    let token = engine.sign_csrf_token("session", &auth)?;
    auth.state = None;
    assert!(!engine.verify_csrf_token("session", &auth, &token));
    auth.state = Some("original".into());
    auth.issuer = "https://other.test".into();
    assert!(!engine.verify_csrf_token("session", &auth, &token));
    auth.issuer = "https://example.test".into();
    assert!(engine.consume_csrf_token("session", &auth, &token));
    assert!(!engine.consume_csrf_token("session", &auth, &token));
    let fresh = engine.sign_csrf_token("session", &auth)?;
    assert_ne!(fresh, token);
    engine.cancel_approval("session", &auth);
    assert!(!engine.consume_csrf_token("session", &auth, &fresh));
    let expired = engine.sign_csrf_token("session", &auth)?;
    now.store(APPROVAL_TTL_MS, std::sync::atomic::Ordering::Relaxed);
    assert!(!engine.consume_csrf_token("session", &auth, &expired));
    Ok(())
}
