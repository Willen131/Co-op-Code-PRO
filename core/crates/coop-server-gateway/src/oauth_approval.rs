//! Validate MCP consent requests and exchange a single approval for a PKCE code.
//! Never redirect to an unregistered URI or trust client-supplied scopes.

#[cfg(test)]
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use axum::Json;
#[cfg(test)]
use axum::extract::ConnectInfo;
use axum::extract::{OriginalUri, Query, State, rejection::JsonRejection};
use axum::http::{Extensions, HeaderMap, StatusCode, Uri, header};
use axum::response::{Html, IntoResponse, Response};
use coop_mcp::oauth::McpAccess;
use coop_mcp::{AuthorizationRequest, AuthorizeParams, McpError, McpOAuthEngine, McpOAuthUrls};
use reqwest::Url;
use serde::Deserialize;
use serde_json::{Value, json};

mod approver;
use approver::approver;
mod limits;
pub(crate) use limits::PairingLimits;
#[cfg(test)]
use limits::{INVALID, LIMITED, MAX_FAILURES, Source};
use limits::{consume_pairing, source};

use crate::auth::{AuthService, unix_now_secs};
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
    external: bool,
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
        Ok(auth) => Ok(Validated {
            auth,
            target,
            external: false,
        }),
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
    extensions: Extensions,
) -> Response {
    authorize_for(
        &state.mcp_oauth,
        &headers,
        uri,
        extensions.get::<ExternalConsent>().is_some(),
    )
}

fn authorize_for(
    engine: &McpOAuthEngine,
    headers: &HeaderMap,
    uri: Uri,
    external: bool,
) -> Response {
    let Ok(Query(input)) = Query::<Authorization>::try_from_uri(&uri) else {
        return invalid_page();
    };
    let location = match validate(engine, headers, input) {
        Ok(valid) if external && valid.auth.client.peer_link => return invalid_page(),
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

fn details(
    engine: &McpOAuthEngine,
    service: &AuthService,
    headers: &HeaderMap,
    request: Validated,
) -> Value {
    let Validated {
        auth,
        target,
        external,
    } = request;
    let mut data = json!({
        "clientName":auth.client.client_name,
        "redirectHost":target.authority(),
        "environmentHost":auth.issuer.split_once("://").map(|(_, host)| host).unwrap_or_default(),
    });
    if !external
        && let Some(user) = approver(service, headers, &auth, "/oauth/mcp/approval")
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
    extensions: Extensions,
    body: Result<Json<Authorization>, JsonRejection>,
) -> Response {
    let Ok(Json(input)) = body else {
        return Failure::Invalid.response();
    };
    match validate(&state.mcp_oauth, &headers, input) {
        Ok(mut request) => {
            request.external = extensions.get::<ExternalConsent>().is_some();
            if request.external && request.auth.client.peer_link {
                return Failure::Invalid.response();
            }
            (
                PRIVATE,
                Json(details(&state.mcp_oauth, &state.auth, &headers, request)),
            )
                .into_response()
        }
        Err(err) => err.response(),
    }
}

fn decide(
    engine: &McpOAuthEngine,
    service: &AuthService,
    headers: &HeaderMap,
    request: Validated,
    decision: Decision,
    extensions: &Extensions,
) -> Result<String, &'static str> {
    let Validated {
        auth,
        target,
        external,
    } = request;
    let _guard = external.then(|| service.external_grants.lock());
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
            consume_pairing(
                service,
                &code,
                access,
                auth.client.peer_link,
                external,
                source(headers, extensions),
                unix_now_secs(),
            )?;
            cancel();
            access
        }
    };
    let code = if external {
        engine.approve_external_access(&auth, access)
    } else {
        engine.approve_access(&auth, access)
    };
    Ok(callback(
        target,
        ("code", &code),
        None,
        auth.state.as_deref(),
        &auth.issuer,
    ))
}

#[derive(Clone)]
pub(crate) struct ExternalConsent;

// Rate limit before extracting a body. Keep this separate from decision attempts and phone auth.
pub(crate) async fn limit_public_oauth(
    State(state): State<Arc<GatewayState>>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let path = request.uri().path();
    let caller = limits::public_oauth_source(request.headers(), request.extensions());
    if state
        .auth
        .pairing_limits
        .admit_public_oauth(path, caller, unix_now_secs())
    {
        return next.run(request).await;
    }
    let error = if path == "/oauth/mcp/approval" {
        json!({"_tag":"AuthMcpApprovalError","message":"Too many approval requests. Try again later."})
    } else {
        json!({"error":"temporarily_unavailable","error_description":"Too many registration requests. Try again later."})
    };
    (
        StatusCode::TOO_MANY_REQUESTS,
        PRIVATE,
        [(
            header::RETRY_AFTER,
            crate::AUTH_RATE_LIMIT_WINDOW_SECS.to_string(),
        )],
        Json(error),
    )
        .into_response()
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
    let mut request = match validate(&state.mcp_oauth, &headers, input.authorization) {
        Ok(request) => request,
        Err(err) => return err.response(),
    };
    request.external = extensions.get::<ExternalConsent>().is_some();
    if request.external
        && (request.auth.client.peer_link
            || matches!(input.decision, Decision::BrowserSession { .. }))
    {
        return Failure::Invalid.response();
    }
    match decide(
        &state.mcp_oauth,
        &state.auth,
        &headers,
        request,
        input.decision,
        &extensions,
    ) {
        Ok(url) => redirect_to(url),
        Err(message) => approval_error(message),
    }
}

#[cfg(test)]
#[path = "oauth_approval_tests.rs"]
mod tests;
