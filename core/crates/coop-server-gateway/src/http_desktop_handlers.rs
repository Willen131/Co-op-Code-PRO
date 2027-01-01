//! Desktop readiness proof, mobile and Gemini access controls, and phone HTTP handlers
//! Enforces local loopback transport on `/api/desktop/mobile-access`, PhoneGrant on `/api/mobile/*`, and constant-time HMAC proofs

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, Query, State};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE};
use axum::http::{Extensions, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use coop_contracts::MobileFileRequest;
use serde_json::{Value, json};

use crate::GatewayError;
use crate::auth::{SessionGuard, constant_time_eq, unix_now_secs};
use crate::auth_schema::{DESKTOP_READINESS_CHALLENGE_MAX_LEN, compute_desktop_readiness_proof};
use crate::external_mcp::control;
use crate::http_auth_handlers::{GatewayState, gateway_err_response, request_origin_info};
use crate::mobile_files::{
    BLOCKED_PRIVATE, FILE_CHANGED, MOBILE_FILES_BODY_CAP_BYTES, MobileFileResponse, OUTSIDE_ROOTS,
};
#[path = "mobile_access.rs"]
mod mobile_access;
use crate::origin_guard::{MobileRequestClass, classify_mobile_request};
pub(crate) use mobile_access::MobileControl;
pub use mobile_access::{restore_mobile_access, shutdown_mobile_access};

#[cfg(test)]
#[path = "mobile_access_tests.rs"]
mod tests;

pub fn desktop_mobile_access_token(secret: &str) -> Option<String> {
    use hmac::{Hmac, Mac};
    use std::fmt::Write;
    if secret.is_empty() {
        return None;
    }
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).ok()?;
    mac.update(b"coop-desktop-mobile-access");
    let mut token = String::with_capacity(64);
    for b in mac.finalize().into_bytes() {
        write!(&mut token, "{b:02x}").ok()?;
    }
    Some(token)
}

fn direct_desktop_request(port: u16, extensions: &Extensions, headers: &HeaderMap) -> bool {
    let Some(ConnectInfo(peer)) = extensions.get::<ConnectInfo<SocketAddr>>() else {
        return false;
    };
    let host = format!("127.0.0.1:{port}");
    peer.ip() == std::net::Ipv4Addr::LOCALHOST
        && headers.get_all("host").iter().count() == 1
        && headers.get("host").is_some_and(|h| h == host.as_str())
        // Native IPC sends a fixed header set. Reject all proxy and browser metadata.
        && headers.keys().all(|key| {
            matches!(key.as_str(), "host" | "authorization" | "content-type" | "content-length"
                | "connection" | "accept" | "accept-encoding" | "user-agent")
        })
}

#[test]
fn desktop_control_accepts_only_direct_native_requests() -> Result<(), Box<dyn std::error::Error>> {
    let mut ext = Extensions::new();
    let mut headers = HeaderMap::new();
    headers.insert("host", HeaderValue::from_static("127.0.0.1:4567"));
    assert!(!direct_desktop_request(4567, &ext, &headers));
    ext.insert(ConnectInfo("192.0.2.1:4321".parse::<SocketAddr>()?));
    assert!(!direct_desktop_request(4567, &ext, &headers));
    ext.insert(ConnectInfo("127.0.0.1:4321".parse::<SocketAddr>()?));
    assert!(direct_desktop_request(4567, &ext, &headers));
    assert!(!direct_desktop_request(4568, &ext, &headers));
    for key in [
        "origin",
        "forwarded",
        "via",
        "x-forwarded-for",
        "x-real-ip",
        "tailscale-user-login",
        "tailscale-funnel-request",
        "host",
    ] {
        let mut forwarded = headers.clone();
        forwarded.append(key, HeaderValue::from_static("example"));
        assert!(!direct_desktop_request(4567, &ext, &forwarded), "{key}");
    }
    Ok(())
}

pub async fn desktop_mobile_access(
    State(state): State<Arc<GatewayState>>,
    extensions: Extensions,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !direct_desktop_request(state.server_port, &extensions, &headers)
        || !mobile_access::supported(&state)
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let provided = headers
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "));
    if headers.get_all(AUTHORIZATION).iter().count() != 1
        || !matches!((state.desktop_mobile_token.as_deref(), provided), (Some(expected),Some(actual))
        if expected.len()==64 && constant_time_eq(expected.as_bytes(), actual.as_bytes()))
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    // Finish accepted route changes and rollback even if the desktop disconnects.
    let task = match body.get("target") {
        Some(target) if target == "geminiMcp" => {
            tokio::spawn(async move { control::execute(&state, body).await })
        }
        Some(_) => return StatusCode::BAD_REQUEST.into_response(),
        None => {
            let Ok(command) = mobile_access::decode(body) else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            tokio::spawn(async move {
                if matches!(command, mobile_access::Command::Shutdown) {
                    let (mobile, gemini) = tokio::join!(
                        mobile_access::execute(&state, command),
                        control::shutdown(&state)
                    );
                    gemini?;
                    mobile
                } else {
                    mobile_access::execute(&state, command).await
                }
            })
        }
    };
    match task.await {
        Ok(Ok(view)) => (
            [(axum::http::header::CACHE_CONTROL, "no-store")],
            Json(view),
        )
            .into_response(),
        Ok(Err(err)) => gateway_err_response(err),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

pub async fn desktop_readiness(
    State(state): State<Arc<GatewayState>>,
    Query(query): Query<BTreeMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let challenge = query
        .get("challenge")
        .map(String::as_str)
        .or_else(|| {
            headers
                .get("x-coop-readiness-challenge")
                .and_then(|v| v.to_str().ok())
        })
        .unwrap_or("");
    if challenge.len() > DESKTOP_READINESS_CHALLENGE_MAX_LEN {
        return gateway_err_response(GatewayError::BadRequest {
            reason: format!(
                "readiness challenge exceeds {DESKTOP_READINESS_CHALLENGE_MAX_LEN} bytes"
            ),
        });
    }
    let proof = state
        .desktop_readiness_secret
        .as_deref()
        .and_then(|secret| compute_desktop_readiness_proof(secret, challenge));
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "ready": true,
            "environmentId": state.environment_id,
            "proof": proof,
        })),
    )
        .into_response()
}

fn phone_transport(state: &GatewayState, extensions: &Extensions, headers: &HeaderMap) -> bool {
    if !*state.mobile_enabled.read() {
        return false;
    }
    let cfg = state.origin_guard.read();
    extensions
        .get::<ConnectInfo<SocketAddr>>()
        .is_some_and(|peer| {
            classify_mobile_request(peer.0.ip(), headers, &cfg) == Ok(MobileRequestClass::Mobile)
                && headers.get("origin").and_then(|h| h.to_str().ok())
                    == cfg.paired_mobile_origin.as_deref()
        })
}

pub async fn mobile_api_delegation(
    State(state): State<Arc<GatewayState>>,
    extensions: Extensions,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !phone_transport(&state, &extensions, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let now = unix_now_secs();
    let (origin, _) = request_origin_info(&headers);
    let htu = format!("{origin}/api/mobile/api-delegation");
    let _session = match state
        .auth
        .authenticate_http_headers(&headers, "POST", &htu, now)
    {
        Ok(s) if s.is_mobile_access && state.allows_session(&s) => s,
        Ok(_) => {
            return gateway_err_response(GatewayError::Forbidden {
                reason: String::from("PhoneGrant session required"),
            });
        }
        Err(err) => return gateway_err_response(err),
    };
    let Some(enabled) = body
        .as_object()
        .filter(|o| o.len() == 1)
        .and_then(|o| o.get("enabled"))
        .and_then(Value::as_bool)
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    match state.ws_rpc.dispatcher.set_mobile_delegation(enabled) {
        Ok(true) => (
            StatusCode::NO_CONTENT,
            [(axum::http::header::CACHE_CONTROL, "no-store")],
        )
            .into_response(),
        Ok(false) => StatusCode::CONFLICT.into_response(),
        Err(error) => gateway_err_response(error),
    }
}

fn mobile_file_error(status: StatusCode, code: &'static str) -> Response {
    (status, Json(json!({ "code": code }))).into_response()
}

fn mobile_gateway_error(err: GatewayError) -> Response {
    let (status, code) = match err {
        GatewayError::NotFound { reason } => {
            let code = match reason.as_str() {
                OUTSIDE_ROOTS => OUTSIDE_ROOTS,
                BLOCKED_PRIVATE => BLOCKED_PRIVATE,
                FILE_CHANGED => FILE_CHANGED,
                _ => "not_found",
            };
            (StatusCode::NOT_FOUND, code)
        }
        GatewayError::PayloadTooLarge { .. } => (StatusCode::PAYLOAD_TOO_LARGE, "too_large"),
        GatewayError::BadRequest { .. } => (StatusCode::BAD_REQUEST, "invalid_request"),
        GatewayError::Unauthorized { .. } => (StatusCode::UNAUTHORIZED, "unauthorized"),
        GatewayError::HostRejected { .. }
        | GatewayError::OriginRejected { .. }
        | GatewayError::MissingScope { .. }
        | GatewayError::Forbidden { .. } => (StatusCode::FORBIDDEN, "unauthorized"),
        GatewayError::RateLimited { .. } => (StatusCode::TOO_MANY_REQUESTS, "unavailable"),
        GatewayError::Internal { .. } => (StatusCode::INTERNAL_SERVER_ERROR, "unavailable"),
        _ => (StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
    };
    mobile_file_error(status, code)
}

pub async fn mobile_files_handler(
    State(state): State<Arc<GatewayState>>,
    extensions: Extensions,
    headers: HeaderMap,
    body: Result<Bytes, axum::extract::rejection::BytesRejection>,
) -> Response {
    if !phone_transport(&state, &extensions, &headers) {
        return mobile_file_error(StatusCode::FORBIDDEN, "unauthorized");
    }
    let body = match body {
        Ok(body) => body,
        Err(err) if err.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            return mobile_file_error(StatusCode::PAYLOAD_TOO_LARGE, "too_large");
        }
        Err(_) => return mobile_file_error(StatusCode::BAD_REQUEST, "invalid_request"),
    };
    if body.len() > MOBILE_FILES_BODY_CAP_BYTES {
        return mobile_file_error(StatusCode::PAYLOAD_TOO_LARGE, "too_large");
    }
    let now = unix_now_secs();
    let (origin, _) = request_origin_info(&headers);
    let htu = format!("{origin}/api/mobile/files");
    let events = state.auth.subscribe_invalidation();
    let session = match state
        .auth
        .authenticate_http_headers(&headers, "POST", &htu, now)
    {
        Ok(s) if s.is_mobile_access => s,
        Ok(_) => return mobile_file_error(StatusCode::FORBIDDEN, "unauthorized"),
        Err(err) => return mobile_gateway_error(err),
    };
    let Some(mut access) = SessionGuard::authorize(session, Some(&state), events) else {
        return mobile_file_error(StatusCode::FORBIDDEN, "unauthorized");
    };
    let req: MobileFileRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(_) => return mobile_file_error(StatusCode::BAD_REQUEST, "invalid_request"),
    };
    let response = state.mobile_files.handle_request(req).await;
    // File reads can wait on a permit or a blocking worker across a revocation.
    if !access.active() || access.session.expires_at <= unix_now_secs() {
        return mobile_file_error(StatusCode::FORBIDDEN, "unauthorized");
    }
    match response {
        Ok(MobileFileResponse::Json(val)) => (StatusCode::OK, Json(val)).into_response(),
        Ok(MobileFileResponse::Bytes {
            content_type,
            bytes,
            revision,
        }) => {
            let mut resp = (StatusCode::OK, bytes).into_response();
            resp.headers_mut()
                .insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
            if let Ok(rev) = HeaderValue::from_str(&revision) {
                resp.headers_mut().insert("x-coop-file-revision", rev);
            }
            resp
        }
        Err(err) => mobile_gateway_error(err),
    }
}
