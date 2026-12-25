//! @layer L3
//! @purpose Desktop readiness HMAC proof, desktop mobile-access toggle, and mobile delegation/files HTTP handlers
//! @invariants Enforces local loopback transport on `/api/desktop/mobile-access`, PhoneGrant on `/api/mobile/*`, and constant-time HMAC proofs
//! @public-surface desktop_mobile_access, desktop_readiness, mobile_api_delegation, mobile_files_handler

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
use crate::auth::{constant_time_eq, unix_now_secs};
use crate::auth_schema::{DESKTOP_READINESS_CHALLENGE_MAX_LEN, compute_desktop_readiness_proof};
use crate::http_auth_handlers::{GatewayState, gateway_err_response, request_origin_info};
use crate::mobile_files::{MOBILE_FILES_BODY_CAP_BYTES, MobileFileResponse};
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

pub async fn desktop_mobile_access(
    State(state): State<Arc<GatewayState>>,
    extensions: Extensions,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let cfg = state.origin_guard.read().clone();
    let local = extensions
        .get::<ConnectInfo<SocketAddr>>()
        .is_some_and(|peer| {
            classify_mobile_request(peer.0.ip(), &headers, &cfg) == Ok(MobileRequestClass::Local)
        });
    if !local
        || !mobile_access::supported(&state)
        || headers.contains_key("forwarded")
        || headers
            .keys()
            .any(|key| key.as_str().starts_with("tailscale-"))
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let provided = headers
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "));
    if !matches!((state.desktop_mobile_token.as_deref(), provided), (Some(expected),Some(actual))
        if expected.len()==64 && constant_time_eq(expected.as_bytes(), actual.as_bytes()))
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Ok(command) = mobile_access::decode(body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    // Finish an accepted Serve change and its rollback even if the desktop disconnects.
    match tokio::spawn(async move { mobile_access::execute(&state, command).await }).await {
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
    if cfg.paired_mobile_origin.is_none() {
        return state.desktop_mobile_token.is_none();
    }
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
        Ok(s) if s.is_mobile_access => s,
        Ok(_) => {
            return gateway_err_response(GatewayError::Forbidden {
                reason: String::from("PhoneGrant session required"),
            });
        }
        Err(err) => return gateway_err_response(err),
    };
    let Some(enabled) = body.as_object().filter(|o| o.len() == 1)
        .and_then(|o| o.get("enabled")).and_then(Value::as_bool) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    match state.ws_rpc.dispatcher.set_mobile_delegation(enabled) {
        Ok(true) => (StatusCode::NO_CONTENT, [(axum::http::header::CACHE_CONTROL, "no-store")]).into_response(),
        Ok(false) => StatusCode::CONFLICT.into_response(),
        Err(error) => gateway_err_response(error),
    }
}

pub async fn mobile_files_handler(
    State(state): State<Arc<GatewayState>>,
    extensions: Extensions,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !phone_transport(&state, &extensions, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if body.len() > MOBILE_FILES_BODY_CAP_BYTES {
        return gateway_err_response(GatewayError::PayloadTooLarge {
            max_bytes: MOBILE_FILES_BODY_CAP_BYTES,
        });
    }
    let now = unix_now_secs();
    let (origin, _) = request_origin_info(&headers);
    let htu = format!("{origin}/api/mobile/files");
    match state
        .auth
        .authenticate_http_headers(&headers, "POST", &htu, now)
    {
        Ok(s) if s.is_mobile_access => {}
        Ok(_) => {
            return gateway_err_response(GatewayError::Forbidden {
                reason: String::from("PhoneGrant session required for /api/mobile/files"),
            });
        }
        Err(err) => return gateway_err_response(err),
    }
    let req: MobileFileRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(err) => {
            return gateway_err_response(GatewayError::BadRequest {
                reason: format!("invalid mobile files request: {err}"),
            });
        }
    };
    match state.mobile_files.handle_request(req).await {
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
        Err(err) => gateway_err_response(err),
    }
}
