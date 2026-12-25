//! @layer L3
//! @purpose Validate MCP consent requests and exchange a single approval for a PKCE code.
//! @invariants Never redirect to an unregistered URI or trust client-supplied scopes.
//! @public-surface mcp_oauth_authorize, mcp_oauth_approval, mcp_oauth_decision

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Json;
use axum::extract::{ConnectInfo, OriginalUri, Query, State, rejection::JsonRejection};
use axum::http::{Extensions, HeaderMap, StatusCode, Uri, header};
use axum::response::{Html, IntoResponse, Response};
use coop_mcp::oauth::McpAccess;
use coop_mcp::{AuthorizationRequest, AuthorizeParams, McpError, McpOAuthEngine, McpOAuthUrls};
use reqwest::Url;
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::auth::{AuthService, AuthenticatedSession, time::db_expiry, unix_now_secs};
use crate::http_auth_handlers::{GatewayState, request_origin_info};

const PRIVATE: [(&str, &str); 2] = [
    ("cache-control", "no-store"),
    ("referrer-policy", "no-referrer"),
];

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Authorization {
    client_id: String,
    redirect_uri: String,
    response_type: String,
    code_challenge: String,
    code_challenge_method: String,
    resource: Option<String>,
    state: Option<String>,
}

#[derive(Deserialize)]
pub struct DecisionRequest {
    authorization: Authorization,
    decision: Decision,
}

#[derive(Deserialize)]
#[serde(tag = "_tag", rename_all = "kebab-case")]
enum Decision {
    Deny,
    PairingCode {
        access: McpAccess,
        code: String,
    },
    BrowserSession {
        access: McpAccess,
        #[serde(rename = "csrfToken")]
        csrf_token: String,
    },
}

struct Validated {
    auth: AuthorizationRequest,
    target: Url,
}

enum Failure {
    Invalid,
    Redirect(String),
}

fn callback(
    mut url: Url,
    outcome: (&str, &str),
    description: Option<&str>,
    state: Option<&str>,
    issuer: &str,
) -> String {
    let retained: Vec<_> = url
        .query_pairs()
        .filter(|(k, _)| {
            !matches!(
                k.as_ref(),
                "code" | "state" | "iss" | "error" | "error_description"
            )
        })
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let mut query = url.query_pairs_mut();
    query
        .clear()
        .extend_pairs(retained)
        .append_pair(outcome.0, outcome.1);
    if let Some(msg) = description {
        query.append_pair("error_description", msg);
    }
    if let Some(value) = state {
        query.append_pair("state", value);
    }
    query.append_pair("iss", issuer);
    drop(query);
    url.into()
}

fn validate(
    engine: &McpOAuthEngine,
    headers: &HeaderMap,
    input: Authorization,
) -> Result<Validated, Failure> {
    let urls = McpOAuthUrls::from_origin(request_origin_info(headers).0);
    let target = Url::parse(&input.redirect_uri).map_err(|_| Failure::Invalid)?;
    let params = AuthorizeParams {
        client_id: &input.client_id,
        redirect_uri: &input.redirect_uri,
        response_type: &input.response_type,
        code_challenge: &input.code_challenge,
        code_challenge_method: &input.code_challenge_method,
        resource: input.resource.as_deref(),
        state: input.state.clone(),
    };
    match engine.validate_authorization(&urls, params) {
        Ok(auth) => Ok(Validated { auth, target }),
        Err(McpError::OAuth { error, description })
            if matches!(
                error.as_str(),
                "unsupported_response_type" | "invalid_request" | "invalid_target"
            ) =>
        {
            Err(Failure::Redirect(callback(
                target,
                ("error", &error),
                Some(&description),
                input.state.as_deref(),
                &urls.issuer,
            )))
        }
        _ => Err(Failure::Invalid),
    }
}

fn invalid_page() -> Response {
    (StatusCode::BAD_REQUEST, PRIVATE, [("content-security-policy", "default-src 'none'; frame-ancestors 'none'")],
        Html("<!doctype html><title>Co-op Code</title><p>Invalid sign-in link. Start sign-in again from the app.</p>")).into_response()
}

pub async fn mcp_oauth_authorize(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
) -> Response {
    authorize(&state.mcp_oauth, &headers, uri)
}

fn authorize(engine: &McpOAuthEngine, headers: &HeaderMap, uri: Uri) -> Response {
    let Ok(Query(input)) = Query::<Authorization>::try_from_uri(&uri) else {
        return invalid_page();
    };
    let location = match validate(engine, headers, input) {
        Ok(_) => format!("/connect-agent?{}", uri.query().unwrap_or_default()),
        Err(Failure::Redirect(url)) => url,
        Err(Failure::Invalid) => return invalid_page(),
    };
    (StatusCode::FOUND, PRIVATE, [(header::LOCATION, location)]).into_response()
}

fn approval_error(message: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        PRIVATE,
        Json(json!({"_tag":"AuthMcpApprovalError", "message":message})),
    )
        .into_response()
}

fn redirect_to(url: String) -> Response {
    (PRIVATE, Json(json!({"redirectTo":url}))).into_response()
}

impl Failure {
    fn response(self) -> Response {
        match self {
            Self::Invalid => approval_error("Invalid sign-in link."),
            Self::Redirect(url) => redirect_to(url),
        }
    }
}

struct Approver {
    holder: String,
    session: AuthenticatedSession,
}

impl Approver {
    fn allows(&self, access: McpAccess) -> bool {
        access
            .scopes()
            .iter()
            .all(|scope| self.session.has_scope(scope))
    }
}

fn approver(
    service: &AuthService,
    headers: &HeaderMap,
    auth: &AuthorizationRequest,
    path: &str,
) -> Option<Approver> {
    let now = unix_now_secs();
    let htu = format!("{}{path}", auth.issuer);
    let mut session = service
        .authenticate_http_headers(headers, "POST", &htu, now)
        .ok()?;
    let current = service
        .load_active_session_by_id(&session.session_id, now)
        .ok()?;
    if session.jkt != current.jkt
        || session.subject != current.subject
        || session.is_mobile_access
        || session.is_mcp_client
    {
        return None;
    }
    session.scopes = current
        .scopes
        .iter()
        .filter(|s| session.has_scope(s))
        .cloned()
        .collect();
    if !session.has_scope("access:write") || !session.has_scope("orchestration:read") {
        return None;
    }
    let holder = match &session.jkt {
        Some(key)
            if headers
                .get(header::AUTHORIZATION)?
                .to_str()
                .ok()?
                .starts_with("DPoP ") =>
        {
            format!("dpop:{key}")
        }
        Some(_) => return None,
        None => format!("session:{}", session.session_id),
    };
    Some(Approver { holder, session })
}

fn details(
    engine: &McpOAuthEngine,
    service: &AuthService,
    headers: &HeaderMap,
    request: Validated,
) -> Value {
    let Validated { auth, target } = request;
    let mut data = json!({
        "clientName":auth.client.client_name,
        "redirectHost":target.authority(),
        "environmentHost":auth.issuer.split_once("://").map(|(_, host)| host).unwrap_or_default(),
    });
    if let Some(user) = approver(service, headers, &auth, "/oauth/mcp/approval")
        && let Ok(token) = engine.sign_csrf_token(&user.holder, &auth)
    {
        use McpAccess::*;
        let levels = [
            ReadOnly,
            ApprovalRequired,
            AutoAcceptEdits,
            Auto,
            FullAccess,
        ];
        data["csrfToken"] = json!(token);
        data["oneClickAccess"] = json!(
            levels
                .into_iter()
                .filter(|a| user.allows(*a))
                .collect::<Vec<_>>()
        );
    }
    data
}

pub async fn mcp_oauth_approval(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    body: Result<Json<Authorization>, JsonRejection>,
) -> Response {
    let Ok(Json(input)) = body else {
        return Failure::Invalid.response();
    };
    match validate(&state.mcp_oauth, &headers, input) {
        Ok(request) => (
            PRIVATE,
            Json(details(&state.mcp_oauth, &state.auth, &headers, request)),
        )
            .into_response(),
        Err(err) => err.response(),
    }
}

fn consume_pairing(
    service: &AuthService,
    code: &str,
    access: McpAccess,
    peer: bool,
    now: i64,
) -> bool {
    let code = code.trim();
    if code.is_empty() || code.len() > 512 || code.starts_with("sha256:") {
        return false;
    }
    let upper = code.to_ascii_uppercase();
    let tagged = upper.split_once('-').is_some_and(|(prefix, token)| {
        matches!(prefix, "READ" | "SUPERVISED" | "EDITS" | "AUTO" | "FULL")
            && token.len() == 12
            && token
                .chars()
                .all(|c| "23456789ABCDEFGHJKLMNPQRSTUVWXYZ".contains(c))
    });
    if peer && tagged {
        return false;
    }
    let code = if tagged { upper } else { code.to_owned() };
    let digest = format!("sha256:{:x}", Sha256::digest(code.as_bytes()));
    let prefix = if peer {
        "mcp-approval:peer-link:"
    } else {
        "mcp-approval:"
    };
    let allowed = format!("{prefix}{}", json!(access).as_str().unwrap_or_default());
    service.sqlite.submit_write(move |tx| {
        let row = tx.query_row(
            "SELECT id, scopes, expires_at FROM auth_pairing_links
             WHERE (credential = ?1 OR credential = ?2) AND method = 'one-time-token'
             AND (subject NOT LIKE 'mcp-approval:%' OR subject = ?3)
             AND subject != ?4 AND proof_key_thumbprint IS NULL
             AND requires_connect_approval = 0 AND connect_denied = 0
             AND revoked_at IS NULL AND consumed_at IS NULL",
            (&code, &digest, &allowed, coop_contracts::MOBILE_ACCESS_SUBJECT),
            |r| Ok((r.get::<_, String>(0)?,r.get::<_, String>(1)?,r.get::<_, String>(2)?))
        ).optional()?;
        let Some((id, raw, expiry)) = row else { return Ok(false) };
        let Ok(scopes) = serde_json::from_str::<Vec<String>>(&raw) else { return Ok(false) };
        if db_expiry(&expiry).is_none_or(|exp| exp <= now)
            || !access.scopes().iter().all(|s| scopes.iter().any(|held| held == s)) {
            return Ok(false);
        }
        Ok(tx.execute("UPDATE auth_pairing_links SET consumed_at = ?1 WHERE id = ?2 AND consumed_at IS NULL", (now.to_string(), id))? == 1)
    }).unwrap_or(false)
}

fn decide(
    engine: &McpOAuthEngine,
    service: &AuthService,
    headers: &HeaderMap,
    request: Validated,
    decision: Decision,
    rate_key: &str,
) -> Result<String, &'static str> {
    let Validated { auth, target } = request;
    let session = || approver(service, headers, &auth, "/oauth/mcp/decision");
    let cancel = || {
        if let Some(user) = session() {
            engine.cancel_approval(&user.holder, &auth);
        }
    };
    let access = match decision {
        Decision::Deny => {
            cancel();
            return Ok(callback(
                target,
                ("error", "access_denied"),
                None,
                auth.state.as_deref(),
                &auth.issuer,
            ));
        }
        Decision::BrowserSession { access, csrf_token } => {
            if !session().is_some_and(|user| {
                user.allows(access) && engine.consume_csrf_token(&user.holder, &auth, &csrf_token)
            }) {
                return Err(
                    "Your session cannot approve this request. Enter a pairing code instead.",
                );
            }
            access
        }
        Decision::PairingCode { code, access } => {
            let now = unix_now_secs();
            service
                .check_rate_limit(rate_key, now)
                .map_err(|_| "Too many pairing code attempts. Wait a minute and try again.")?;
            if !consume_pairing(service, &code, access, auth.client.peer_link, now) {
                return Err("Invalid, expired or insufficient pairing code.");
            }
            cancel();
            access
        }
    };
    let code = engine.approve_access(&auth, access);
    Ok(callback(
        target,
        ("code", &code),
        None,
        auth.state.as_deref(),
        &auth.issuer,
    ))
}

pub async fn mcp_oauth_decision(
    State(state): State<Arc<GatewayState>>,
    extensions: Extensions,
    headers: HeaderMap,
    body: Result<Json<DecisionRequest>, JsonRejection>,
) -> Response {
    let Ok(Json(input)) = body else {
        return Failure::Invalid.response();
    };
    let request = match validate(&state.mcp_oauth, &headers, input.authorization) {
        Ok(request) => request,
        Err(err) => return err.response(),
    };
    let peer = extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip().to_string())
        .unwrap_or_else(|| "local".into());
    match decide(
        &state.mcp_oauth,
        &state.auth,
        &headers,
        request,
        input.decision,
        &format!("mcp-decision:{peer}"),
    ) {
        Ok(url) => redirect_to(url),
        Err(message) => approval_error(message),
    }
}

#[cfg(test)]
#[path = "oauth_approval_tests.rs"]
mod tests;
