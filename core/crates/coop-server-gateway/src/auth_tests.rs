use super::*;
use std::path::PathBuf;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;
const NOW: i64 = 1_704_067_200;

struct TestDir(PathBuf);

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn service() -> TestResult<(TestDir, AuthService)> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../target/tmp");
    std::fs::create_dir_all(&root)?;
    let path = root.join(format!("auth-test-{}", random_hex(12)));
    std::fs::create_dir(&path)?;
    let dir = TestDir(path);
    let auth = AuthService::new(
        Arc::new(SqliteKernel::open(&dir.0.join("test.sqlite"))?),
        Arc::new(ServerSecretStore::new(dir.0.join("secrets"))?),
        "test",
        None,
        None,
    )?;
    Ok((dir, auth))
}

#[test]
fn session_deadlines_apply_to_tokens_and_tickets() -> TestResult {
    let (_dir, auth) = service()?;
    let (token, claims) =
        auth.issue_session("test", vec![], "browser-session-cookie", None, false, NOW)?;
    let session = auth.verify_session_token(&token, NOW)?;
    let (ticket, _) = auth.issue_ws_ticket(&session, WebSocketTicketUse::Rpc, NOW)?;
    let verify_ticket =
        |now| auth.verify_ws_ticket(&ticket, WebSocketTicketUse::Rpc, None, "GET", "/ws", now);
    for expiry in [
        "1704067260",
        "2024-01-01T00:01:00.123Z",
        "2024-01-01T00:01:00Z",
        "2024-01-01T00:01:00+00:00",
    ] {
        auth.sqlite.submit_write(move |tx| {
            tx.execute("UPDATE auth_sessions SET expires_at = ?1", [expiry])?;
            Ok(())
        })?;
        assert_eq!(auth.verify_session_token(&token, NOW)?.expires_at, NOW + 60);
        assert_eq!(verify_ticket(NOW)?.expires_at, NOW + 60);
        assert!(auth.verify_session_token(&token, NOW + 60).is_err());
        assert!(verify_ticket(NOW + 60).is_err());
    }
    assert!(auth.revoke_session(&claims.sid, NOW)?);
    assert!(auth.verify_session_token(&token, NOW).is_err());
    assert!(verify_ticket(NOW).is_err());
    Ok(())
}

#[test]
fn signed_millisecond_deadlines_cannot_outlive_the_token() -> TestResult {
    let (_dir, auth) = service()?;
    let (token, mut claims) =
        auth.issue_session("test", vec![], "browser-session-cookie", None, false, NOW)?;
    let session = auth.verify_session_token(&token, NOW)?;
    let (_, mut ws) = auth.issue_ws_ticket(&session, WebSocketTicketUse::Rpc, NOW)?;
    claims.v = 1;
    claims.iat = NOW * 1000;
    claims.exp = (NOW + 1) * 1000;
    ws.iat = claims.iat;
    ws.exp = claims.exp;
    let legacy = auth.signer.sign(&claims)?;
    let ticket = auth.signer.sign(&ws)?;
    assert_eq!(auth.verify_session_token(&legacy, NOW)?.expires_at, NOW + 1);
    assert!(auth.verify_session_token(&legacy, NOW + 1).is_err());
    let verify =
        |now| auth.verify_ws_ticket(&ticket, WebSocketTicketUse::Rpc, None, "GET", "/ws", now);
    verify(NOW)?;
    assert!(verify(NOW + 1).is_err());
    claims.iat = NOW;
    let mixed = auth.signer.sign(&claims)?;
    assert!(matches!(
        auth.verify_session_token(&mixed, NOW),
        Err(GatewayError::Unauthorized { .. })
    ));
    Ok(())
}

#[test]
fn legacy_mcp_tokens_never_become_browser_or_rpc_sessions() -> TestResult {
    let (_dir, auth) = service()?;
    let (raw, claims) = auth.issue_session(
        "mcp-client", vec!["orchestration:read".into()], "bearer-access-token", None, false, NOW
    )?;
    let restricted = auth.verify_session_token(&raw, NOW)?;
    assert!(restricted.is_mcp_client);
    assert!(auth.issue_ws_ticket(&restricted, WebSocketTicketUse::Rpc, NOW).is_err());
    let mut v = serde_json::to_value(claims)?;
    v["rtc"] = serde_json::json!("approval-required");
    let signed = auth.signer.sign(&v)?;
    assert!(auth.verify_session_token(&signed, NOW)?.is_mcp_client);
    let mut headers = axum::http::HeaderMap::new();
    headers.insert("authorization", format!("Bearer {signed}").parse()?);
    assert!(auth.authenticate_http_headers(&headers, "GET", "/api/auth/session", NOW).is_err());
    Ok(())
}

#[test]
fn pairing_checks_expiry_and_consumes_only_once() -> TestResult {
    let (_dir, auth) = service()?;
    let exchange = |credential: &str, now| {
        auth.exchange_pairing_credential(credential, None, "POST", "/pair", now)
    };
    for expiry in ["1704067260", "2024-01-01T00:01:00.000Z"] {
        let (_, key) = auth.create_pairing_credential("test", &[], 60, None, NOW)?;
        auth.sqlite.submit_write(move |tx| {
            tx.execute("UPDATE auth_pairing_links SET expires_at = ?1", [expiry])?;
            Ok(())
        })?;
        let stored: String = auth.sqlite.submit_write(|tx| {
            Ok(tx.query_row("SELECT credential FROM auth_pairing_links WHERE consumed_at IS NULL", [], |r| r.get(0))?)
        })?;
        use sha2::Digest;
        assert_eq!(stored, format!("sha256:{:x}", sha2::Sha256::digest(key.as_bytes())));
        assert!(exchange(&stored, NOW).is_err());
        assert!(exchange(&key, NOW + 60).is_err());
        exchange(&key, NOW)?;
        assert!(exchange(&key, NOW).is_err());
    }
    let (id, key) = auth.create_pairing_credential("test", &[], 60, None, NOW)?;
    assert!(auth.revoke_pairing_link(&id, NOW)?);
    assert!(exchange(&key, NOW).is_err());
    Ok(())
}

#[test]
fn legacy_pairing_restrictions_cannot_be_bypassed_by_plain_exchange() -> TestResult {
    let (_dir, auth) = service()?;
    auth.sqlite.submit_write(|tx| {
        tx.execute_batch(
            "INSERT INTO auth_pairing_links
             (id,credential,method,scopes,subject,created_at,expires_at,proof_key_thumbprint,requires_connect_approval)
             VALUES
             ('1','bound','one-time-token','[]','test','0','1800000000','bound-key',0),
             ('2','approval','one-time-token','[]','test','0','1800000000',NULL,1),
             ('3','peer','one-time-token','[]','mcp-approval:peer-link:test','0','1800000000',NULL,0),
             ('4','sha256:stored','one-time-token','[]','test','0','1800000000',NULL,0);"
        )?;
        Ok(())
    })?;
    for key in ["bound", "approval", "peer", "sha256:stored"] {
        assert!(
            auth.exchange_pairing_credential(key, None, "POST", "/pair", NOW)
                .is_err(),
            "{key}"
        );
    }
    Ok(())
}

#[test]
fn proof_bound_cookie_cannot_be_reused_as_browser_session() -> TestResult {
    let (_dir, auth) = service()?;
    let (raw, _) = auth.issue_session(
        "test", vec![], "dpop-access-token", Some("test-key".into()), false, NOW
    )?;
    let mut headers = axum::http::HeaderMap::new();
    headers.insert("cookie",format!("test={raw}").parse()?);
    assert!(auth.authenticate_http_headers(&headers, "GET", "/api/auth/session", NOW).is_err());
    Ok(())
}

#[test]
fn malformed_expiry_never_authorizes() -> TestResult {
    let (_dir, auth) = service()?;
    let (token, claims) =
        auth.issue_session("test", vec![], "browser-session-cookie", None, false, NOW)?;
    let (_, key) = auth.create_pairing_credential("test", &[], 60, None, NOW)?;
    for raw in [
        "2025-02-29T00:00:00Z",
        "2028-02-30T00:00:00Z",
        "2025-01-01T24:00:00Z",
        "2025-01-01T00:00:00",
        "2025-01-01T00:00:00.Z",
        "2025-01-01T00:00:00Z!",
        "+1800000000",
        "1704067200000",
        "9223372036854775808",
        "",
    ] {
        auth.sqlite.submit_write(move |tx| {
            tx.execute("UPDATE auth_sessions SET expires_at = ?1", [raw])?;
            tx.execute("UPDATE auth_pairing_links SET expires_at = ?1", [raw])?;
            Ok(())
        })?;
        for result in [
            auth.verify_session_token(&token, NOW).map(|_| ()),
            auth.load_active_session_by_id(&claims.sid, NOW).map(|_| ()),
            auth.exchange_pairing_credential(&key, None, "POST", "/pair", NOW)
                .map(|_| ()),
        ] {
            assert!(
                matches!(result, Err(GatewayError::Unauthorized { .. })),
                "{raw}"
            );
        }
    }
    Ok(())
}
