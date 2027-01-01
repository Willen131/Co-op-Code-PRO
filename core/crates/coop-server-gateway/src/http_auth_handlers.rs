//! HTTP handlers for `/api/auth/*`, `/oauth/token`, `/oauth/mcp/*`, `/api/desktop/*`, and `/api/mobile/*`
//! Enforces 30/60s rate limit on auth exchange, revokes SQLite sessions on `/api/auth/logout`, and checks `PhoneGrant` on mobile routes

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::header::{CONTENT_TYPE, HOST, SET_COOKIE};
use axum::http::{Extensions, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use coop_mcp::{McpOAuthEngine, McpServerRouter};
use parking_lot::RwLock;
use serde::Deserialize;
use serde_json::json;

use crate::GatewayError;
use crate::auth::{
    AuthService, AuthenticatedSession, DEFAULT_SESSION_TTL_SECS, WebSocketTicketUse,
    build_session_cookie, unix_now_secs,
};
use crate::auth_schema::{
    AUTH_ACCESS_TOKEN_TYPE, AUTH_ENV_BOOTSTRAP_TOKEN_TYPE, build_auth_descriptor,
    expand_contract_scopes, format_unix_secs_rfc3339, normalize_session_method,
    parse_oauth_token_body,
};
use crate::mobile_files::MobileFilesService;
use crate::origin_guard::{MobileRequestClass, OriginGuardConfig, classify_mobile_request};
use crate::tailscale::TailscaleController;
use crate::ws_rpc::WsRpcHub;
use crate::ws_voice::{DeviceHubProxy, VoiceWsState};

pub use crate::auth_schema::OAuthTokenBody;
pub use crate::http_desktop_handlers::{
    desktop_mobile_access, desktop_readiness, mobile_api_delegation, mobile_files_handler,
};

pub struct GatewayState {
    pub environment_id: String,
    pub server_port: u16,
    pub origin_guard: Arc<RwLock<OriginGuardConfig>>,
    pub auth: Arc<AuthService>,
    pub ws_rpc: Arc<WsRpcHub>,
    pub ws_voice: Arc<VoiceWsState>,
    pub device_hub: Arc<DeviceHubProxy>,
    pub mobile_files: Arc<MobileFilesService>,
    pub tailscale: Arc<TailscaleController>,
    pub mcp_oauth: Arc<McpOAuthEngine>,
    pub mcp_router: Option<Arc<McpServerRouter>>,
    pub desktop_mobile_token: Option<String>,
    pub desktop_readiness_secret: Option<String>,
    pub mobile_enabled: Arc<RwLock<bool>>,
}

impl GatewayState {
    pub(crate) fn allows_session(&self, session: &AuthenticatedSession) -> bool {
        !session.is_mobile_access || *self.mobile_enabled.read()
    }

    fn mobile_request(&self, extensions: &Extensions, headers: &HeaderMap) -> bool {
        let Some(peer) = extensions.get::<ConnectInfo<SocketAddr>>() else {
            return false;
        };
        let cfg = self.origin_guard.read();
        *self.mobile_enabled.read()
            && classify_mobile_request(peer.0.ip(), headers, &cfg) == Ok(MobileRequestClass::Mobile)
    }
}

pub(crate) fn gateway_err_response(err: GatewayError) -> Response {
    let status = match err {
        GatewayError::HostRejected { .. }
        | GatewayError::OriginRejected { .. }
        | GatewayError::MissingScope { .. }
        | GatewayError::Forbidden { .. } => StatusCode::FORBIDDEN,
        GatewayError::Unauthorized { .. } => StatusCode::UNAUTHORIZED,
        GatewayError::BadRequest { .. }
        | GatewayError::UnknownMethod { .. }
        | GatewayError::RpcFailure { .. } => StatusCode::BAD_REQUEST,
        GatewayError::NotFound { .. } => StatusCode::NOT_FOUND,
        GatewayError::PayloadTooLarge { .. } => StatusCode::PAYLOAD_TOO_LARGE,
        GatewayError::RateLimited { .. } => StatusCode::TOO_MANY_REQUESTS,
        GatewayError::ServiceUnavailable { .. } | GatewayError::Tailscale { .. } => {
            StatusCode::SERVICE_UNAVAILABLE
        }
        GatewayError::Internal { .. } => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (status, Json(json!({ "error": err.to_string() }))).into_response()
}

pub(crate) fn request_origin_info(headers: &HeaderMap) -> (String, bool) {
    let host = headers
        .get(HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("127.0.0.1");
    let is_https = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|p| p.eq_ignore_ascii_case("https"));
    let scheme = if is_https { "https" } else { "http" };
    (format!("{scheme}://{host}"), is_https)
}

fn peer_ip_string(ext: &Extensions) -> String {
    ext.get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip().to_string())
        .unwrap_or_else(|| String::from("127.0.0.1"))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserSessionExchangeBody {
    pub credential: Option<String>,
    #[serde(default, alias = "dev_token")]
    pub dev_token: Option<String>,
    #[serde(
        default,
        alias = "desktop_bootstrap_token",
        alias = "desktop_bootstrap"
    )]
    pub desktop_bootstrap_token: Option<String>,
}

pub async fn auth_browser_session(
    State(state): State<Arc<GatewayState>>,
    extensions: Extensions,
    headers: HeaderMap,
    Json(body): Json<BrowserSessionExchangeBody>,
) -> Response {
    let now = unix_now_secs();
    let ip = peer_ip_string(&extensions);
    if let Err(err) = state.auth.check_rate_limit(&ip, now) {
        return gateway_err_response(err);
    }
    let (origin, is_https) = request_origin_info(&headers);
    let htu = format!("{origin}/api/auth/browser-session");
    let dpop = headers.get("dpop").and_then(|v| v.to_str().ok());
    let exchanged = if let Some(boot) = body.desktop_bootstrap_token.as_deref() {
        state
            .auth
            .exchange_desktop_bootstrap(boot, "browser-session-cookie", now)
    } else if let Some(cred) = body.credential.as_deref() {
        if state.auth.matches_desktop_bootstrap_credential(cred, now) {
            state
                .auth
                .exchange_desktop_bootstrap(cred, "browser-session-cookie", now)
        } else {
            state.auth.exchange_pairing_for_gateway(
                cred,
                dpop,
                "POST",
                &htu,
                now,
                *state.mobile_enabled.read(),
            )
        }
    } else if let Some(dev_tok) = body.dev_token.as_deref() {
        state.auth.exchange_dev_auth_token(dev_tok, now)
    } else {
        Err(GatewayError::BadRequest {
            reason: String::from("credential, desktopBootstrapToken, or devToken required"),
        })
    };
    match exchanged {
        Ok((token, claims)) => {
            let cookie = build_session_cookie(
                state.auth.cookie_name(),
                &token,
                DEFAULT_SESSION_TTL_SECS,
                is_https,
            );
            let permissions = expand_contract_scopes(&claims.scopes);
            let mut resp = (
                StatusCode::OK,
                Json(json!({
                    "authenticated": true,
                    "sessionId": claims.sid,
                    "subject": claims.sub,
                    "scopes": permissions,
                    "permissions": permissions,
                    "sessionMethod": normalize_session_method(&claims.method),
                    "expiresAt": format_unix_secs_rfc3339(claims.exp),
                    "token": token,
                })),
            )
                .into_response();
            if let Ok(val) = HeaderValue::from_str(&cookie) {
                resp.headers_mut().append(SET_COOKIE, val);
            }
            resp
        }
        Err(err) => gateway_err_response(err),
    }
}

pub async fn auth_logout(State(state): State<Arc<GatewayState>>, headers: HeaderMap) -> Response {
    let now = unix_now_secs();
    let (origin, is_https) = request_origin_info(&headers);
    let htu = format!("{origin}/api/auth/logout");
    let revoked = match state
        .auth
        .authenticate_http_headers(&headers, "POST", &htu, now)
    {
        Ok(session) => state
            .auth
            .revoke_session(&session.session_id, now)
            .unwrap_or(false),
        Err(_) => false,
    };
    let mut resp = (
        StatusCode::OK,
        Json(json!({ "ok": true, "revoked": revoked })),
    )
        .into_response();
    for cookie in state.auth.logout_cookie_headers(is_https) {
        if let Ok(val) = HeaderValue::from_str(&cookie) {
            resp.headers_mut().append(SET_COOKIE, val);
        }
    }
    resp
}

pub async fn auth_session_info(
    State(state): State<Arc<GatewayState>>,
    extensions: Extensions,
    headers: HeaderMap,
) -> Response {
    let now = unix_now_secs();
    let (origin, _) = request_origin_info(&headers);
    let htu = format!("{origin}/api/auth/session");
    let auth_desc = build_auth_descriptor(&state);
    match state
        .auth
        .authenticate_http_headers(&headers, "GET", &htu, now)
    {
        Ok(s) if state.allows_session(&s) => {
            let permissions = expand_contract_scopes(&s.scopes);
            let role = if permissions.iter().any(|p| p == "relay:configure") {
                "admin"
            } else {
                "member"
            };
            (
                StatusCode::OK,
                Json(json!({
                    "authenticated": true,
                    "mobileAccess": s.is_mobile_access,
                    "environmentId": state.environment_id,
                    "sessionId": s.session_id,
                    "subject": s.subject,
                    "role": role,
                    "auth": auth_desc,
                    "scopes": permissions,
                    "permissions": permissions,
                    "sessionMethod": normalize_session_method(&s.method),
                    "expiresAt": format_unix_secs_rfc3339(s.expires_at),
                    "jkt": s.jkt,
                })),
            )
                .into_response()
        }
        _ => (
            StatusCode::OK,
            Json(json!({
                "authenticated": false,
                "mobileAccess": state.mobile_request(&extensions, &headers),
                "environmentId": state.environment_id,
                "auth": auth_desc,
            })),
        )
            .into_response(),
    }
}

#[path = "http_pairing.rs"]
mod pairing;
pub use pairing::{
    PairingTokenBody, RevokeIdBody, auth_pairing_token, auth_revoke_client,
    auth_revoke_pairing_link,
};

// Consume even an optional POST payload before issuing a ticket. Returning
// while a split body is still in flight can reset the TCP connection. Both
// ticket routes are bounded by the authentication router's body limit.
pub async fn auth_ws_ticket(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    _body: Bytes,
) -> Response {
    issue_ws_ticket_response(
        state,
        headers,
        WebSocketTicketUse::Rpc,
        "/api/auth/websocket-ticket",
    )
}

pub async fn auth_ws_ticket_for(
    State(state): State<Arc<GatewayState>>,
    Path(use_raw): Path<String>,
    headers: HeaderMap,
    _body: Bytes,
) -> Response {
    let Some(use_kind) = WebSocketTicketUse::parse(&use_raw) else {
        return gateway_err_response(GatewayError::BadRequest {
            reason: format!("invalid websocket ticket use `{use_raw}`"),
        });
    };
    let path = format!("/api/auth/websocket-ticket/{use_raw}");
    issue_ws_ticket_response(state, headers, use_kind, &path)
}

fn issue_ws_ticket_response(
    state: Arc<GatewayState>,
    headers: HeaderMap,
    use_kind: WebSocketTicketUse,
    path: &str,
) -> Response {
    let now = unix_now_secs();
    let (origin, _) = request_origin_info(&headers);
    let htu = format!("{origin}{path}");
    let session = match state
        .auth
        .authenticate_http_headers(&headers, "POST", &htu, now)
    {
        Ok(s) if state.allows_session(&s) => s,
        Ok(_) => return StatusCode::FORBIDDEN.into_response(),
        Err(err) => return gateway_err_response(err),
    };
    match state.auth.issue_ws_ticket(&session, use_kind, now) {
        Ok((ticket, claims)) => (
            StatusCode::OK,
            Json(json!({
                "ticket": ticket,
                "use": claims.aud,
                "jktBound": claims.jkt.is_some(),
                "expiresAt": format_unix_secs_rfc3339(claims.exp),
            })),
        )
            .into_response(),
        Err(err) => gateway_err_response(err),
    }
}

fn oauth_token_success_response(
    access_token: String,
    claims: &crate::auth::SessionClaims,
    token_type: &str,
    now: i64,
) -> Response {
    let scope = expand_contract_scopes(&claims.scopes).join(" ");
    (
        StatusCode::OK,
        Json(json!({
            "access_token": access_token,
            "issued_token_type": AUTH_ACCESS_TOKEN_TYPE,
            "token_type": token_type,
            "expires_in": claims.exp.saturating_sub(now),
            "scope": scope,
        })),
    )
        .into_response()
}

pub async fn oauth_token(
    State(state): State<Arc<GatewayState>>,
    extensions: Extensions,
    headers: HeaderMap,
    raw_body: Bytes,
) -> Response {
    let content_type = headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok());
    let body = match parse_oauth_token_body(content_type, &raw_body) {
        Ok(parsed) => parsed,
        Err(err) => return gateway_err_response(err),
    };
    let now = unix_now_secs();
    let (origin, _) = request_origin_info(&headers);
    let htu = format!("{origin}/oauth/token");
    let dpop = headers.get("dpop").and_then(|v| v.to_str().ok());
    let stt = body.subject_token_type.as_deref();
    if matches!(stt, Some("access_token" | AUTH_ACCESS_TOKEN_TYPE)) {
        let Some(tok) = body.subject_token.as_deref() else {
            return gateway_err_response(GatewayError::BadRequest {
                reason: String::from("subject_token required for renewal"),
            });
        };
        let Some(dpop_jwt) = dpop else {
            return gateway_err_response(GatewayError::Unauthorized {
                reason: String::from("DPoP header required for access token renewal"),
            });
        };
        return match state.auth.renew_dpop_for_gateway(
            tok,
            dpop_jwt,
            "POST",
            &htu,
            now,
            *state.mobile_enabled.read(),
        ) {
            Ok((access_token, claims)) => {
                oauth_token_success_response(access_token, &claims, "DPoP", now)
            }
            Err(err) => gateway_err_response(err),
        };
    }
    let ip = peer_ip_string(&extensions);
    if let Err(err) = state.auth.check_rate_limit(&ip, now) {
        return gateway_err_response(err);
    }
    if let Some(boot) = body.desktop_bootstrap_token.as_deref() {
        return match state
            .auth
            .exchange_desktop_bootstrap(boot, "bearer-access-token", now)
        {
            Ok((token, claims)) => oauth_token_success_response(token, &claims, "Bearer", now),
            Err(err) => gateway_err_response(err),
        };
    }
    let candidate = body.subject_token.as_deref().or(body.credential.as_deref());
    let Some(cred) = candidate else {
        return gateway_err_response(GatewayError::BadRequest {
            reason: String::from("subject_token, credential, or desktopBootstrapToken required"),
        });
    };
    let explicit_bootstrap = matches!(
        body.grant_type.as_deref(),
        Some("desktop_bootstrap" | "desktop-bootstrap")
    ) || matches!(stt, Some("desktop_bootstrap" | "desktop-bootstrap"));
    if explicit_bootstrap
        || (matches!(stt, Some(AUTH_ENV_BOOTSTRAP_TOKEN_TYPE) | None)
            && state.auth.matches_desktop_bootstrap_credential(cred, now))
    {
        return match state
            .auth
            .exchange_desktop_bootstrap(cred, "bearer-access-token", now)
        {
            Ok((token, claims)) => oauth_token_success_response(token, &claims, "Bearer", now),
            Err(err) => gateway_err_response(err),
        };
    }
    match state.auth.exchange_pairing_for_gateway(
        cred,
        dpop,
        "POST",
        &htu,
        now,
        *state.mobile_enabled.read(),
    ) {
        Ok((token, claims)) => {
            let tok_type = if claims.jkt.is_some() {
                "DPoP"
            } else {
                "Bearer"
            };
            oauth_token_success_response(token, &claims, tok_type, now)
        }
        Err(err) => gateway_err_response(err),
    }
}
