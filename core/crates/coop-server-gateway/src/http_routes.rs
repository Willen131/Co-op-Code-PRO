//! @layer L3
//! @purpose Axum `GatewayRouter` assembling all 42+ `EnvironmentHttpApi` routes, `/ws`, `/ws/voice`, `/mcp`, and `/api/device-hub/*`
//! @invariants Wraps every route with `origin_guard_middleware` so Host validation and `/mcp` 403 Origin blocking run before auth
//! @public-surface GatewayRouter, GATEWAY_ROUTE_TABLE, DEFAULT_MAX_BODY_BYTES, AUTH_MAX_BODY_BYTES

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::header::WWW_AUTHENTICATE;
use axum::http::{HeaderMap, HeaderValue, Method, Request, StatusCode};
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use coop_contracts::generated::http_routes::{
    MOBILE_ACCESS_CONTROL_PATH, MOBILE_DELEGATION_PATH, MOBILE_FILES_PATH,
};
use coop_mcp::{
    McpClientRegistration, McpHttpRequest, McpOAuthUrls, McpTokenRequest,
};
use serde_json::{Value, json};

use crate::GatewayError;
use crate::auth::unix_now_secs;
use crate::auth_schema::{
    DESKTOP_READINESS_ALIAS_PATH, DESKTOP_READINESS_LEGACY_PATH, DESKTOP_READINESS_PATH,
    build_environment_descriptor,
};
use crate::http_auth_handlers::{
    GatewayState, auth_browser_session, auth_logout, auth_pairing_token, auth_revoke_client,
    auth_revoke_pairing_link, auth_session_info, auth_ws_ticket, auth_ws_ticket_for,
    desktop_mobile_access, desktop_readiness, gateway_err_response, mobile_api_delegation,
    mobile_files_handler, oauth_token, request_origin_info,
};
use crate::oauth_approval::{mcp_oauth_approval, mcp_oauth_authorize, mcp_oauth_decision};
use crate::origin_guard::origin_guard_middleware;
use crate::preview::{stream as preview_stream, tunnel as preview_tunnel, upload as preview_upload};
use crate::projection_sql_history::{
    BoundedQuery, HistoryQuery, load_bounded_thread_snapshot, load_thread_history_page,
    load_thread_transcript,
};
use crate::projection_sql_shell::{load_projects_snapshot, load_client_shell};
use crate::static_assets::{StaticAssetsState, assets_handler, spa_fallback_handler};
use crate::ws_rpc::handle_ws_upgrade;
use crate::ws_voice::{handle_device_hub_proxy, handle_voice_http, handle_voice_ws_upgrade};

pub const DEFAULT_MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
pub const AUTH_MAX_BODY_BYTES: usize = 64 * 1024;

/// HTTP/WS routes registered in `GatewayRouter`.
pub const GATEWAY_ROUTE_TABLE: &[(&str, &str)] = &[
    ("GET", "/.well-known/coop/environment"),
    ("GET", "/.well-known/oauth-authorization-server"),
    ("GET", "/.well-known/oauth-protected-resource"),
    ("GET", "/.well-known/oauth-protected-resource/mcp"),
    ("POST", "/api/auth/browser-session"),
    ("POST", "/api/auth/clients/revoke"),
    ("POST", "/api/auth/logout"),
    ("POST", "/api/auth/pairing-links/revoke"),
    ("POST", "/api/auth/pairing-token"),
    ("GET", "/api/auth/session"),
    ("POST", "/api/auth/websocket-ticket"),
    ("POST", "/api/auth/websocket-ticket/{use}"),
    ("GET", "/api/hooks/{hookId}/{token}"),
    ("PATCH", "/api/hooks/{hookId}/{token}"),
    ("POST", "/api/hooks/{hookId}/{token}"),
    ("PUT", "/api/hooks/{hookId}/{token}"),
    ("GET", "/api/orchestration/shell"),
    ("GET", "/api/orchestration/threads/{threadId}/bounded"),
    ("GET", "/api/orchestration/threads/{threadId}/history"),
    ("GET", "/api/orchestration/threads/{threadId}/transcript"),
    ("GET", "/api/projects"),
    ("GET", "/api/preview/tunnel"),
    ("GET", "/api/preview-stream/{*path}"),
    ("POST", "/api/preview-stream/upload"),
    ("POST", "/api/projects/mutate"),
    ("POST", "/api/pull-requests/diff"),
    ("POST", "/api/voice/acceleration"),
    ("POST", "/api/voice/model-unload-timeout"),
    ("GET", "/api/voice/models"),
    ("POST", "/api/voice/models/cancel"),
    ("POST", "/api/voice/models/download"),
    ("POST", "/api/voice/models/link"),
    ("POST", "/api/voice/models/remove"),
    ("POST", "/api/voice/models/select"),
    ("POST", "/api/voice/post-process"),
    ("GET", "/api/voice/status"),
    ("POST", "/api/voice/transcribe"),
    ("POST", "/oauth/mcp/approval"),
    ("GET", "/oauth/mcp/authorize"),
    ("POST", "/oauth/mcp/decision"),
    ("POST", "/oauth/mcp/register"),
    ("POST", "/oauth/mcp/token"),
    ("POST", "/oauth/token"),
    ("POST", MOBILE_ACCESS_CONTROL_PATH),
    ("POST", MOBILE_DELEGATION_PATH),
    ("POST", MOBILE_FILES_PATH),
    ("GET", DESKTOP_READINESS_PATH),
    ("GET", DESKTOP_READINESS_LEGACY_PATH),
    ("GET", DESKTOP_READINESS_ALIAS_PATH),
    ("GET", "/api/assets/{*path}"),
    ("POST", "/api/attachments/upload/{token}"),
    ("ANY", "/api/device-hub/{*path}"),
    ("ANY", "/mcp"),
    ("GET", "/ws"),
    ("GET", "/ws/voice"),
];

pub struct GatewayRouter;

impl GatewayRouter {
    pub fn build(state: Arc<GatewayState>) -> Router {
        Self::build_with_static_assets(state, None)
    }

    pub fn build_with_static_assets(
        state: Arc<GatewayState>,
        static_assets_dir: Option<PathBuf>,
    ) -> Router {
        let static_assets = Arc::new(StaticAssetsState::new(static_assets_dir));
        if let Some(settings) = state.ws_rpc.dispatcher.settings() {
            let _ = settings.hub.set(Arc::clone(&state.device_hub));
            let _ = state.device_hub.enabled.set(settings.device_enabled.subscribe());
        }
        let auth_limited = Router::new()
            .route("/api/auth/browser-session", post(auth_browser_session))
            .route("/api/auth/clients/revoke", post(auth_revoke_client))
            .route("/api/auth/logout", post(auth_logout))
            .route("/api/auth/pairing-links/revoke", post(auth_revoke_pairing_link))
            .route("/api/auth/pairing-token", post(auth_pairing_token))
            .route("/api/auth/session", get(auth_session_info))
            .route("/api/auth/websocket-ticket", post(auth_ws_ticket))
            .route("/api/auth/websocket-ticket/{use}", post(auth_ws_ticket_for))
            .route("/oauth/token", post(oauth_token))
            .route("/oauth/mcp/register", post(mcp_oauth_register))
            .route("/oauth/mcp/authorize", get(mcp_oauth_authorize))
            .route("/oauth/mcp/approval", post(mcp_oauth_approval))
            .route("/oauth/mcp/decision", post(mcp_oauth_decision))
            .route("/oauth/mcp/token", post(mcp_oauth_token))
            .route(MOBILE_ACCESS_CONTROL_PATH, post(desktop_mobile_access))
            .route(MOBILE_DELEGATION_PATH, post(mobile_api_delegation))
            .route(MOBILE_FILES_PATH, post(mobile_files_handler))
            .layer(DefaultBodyLimit::max(AUTH_MAX_BODY_BYTES))
            .with_state(Arc::clone(&state));

        let api_routes = Router::new()
            .route("/.well-known/coop/environment", get(well_known_environment))
            .route("/.well-known/oauth-authorization-server", get(well_known_oauth_server))
            .route("/.well-known/oauth-protected-resource", get(well_known_oauth_resource))
            .route("/.well-known/oauth-protected-resource/mcp", get(well_known_oauth_resource))
            .route(
                "/api/hooks/{hookId}/{token}",
                get(webhook_ingress)
                    .post(webhook_ingress)
                    .put(webhook_ingress)
                    .patch(webhook_ingress),
            )
            .route("/api/orchestration/shell", get(orchestration_shell))
            .route("/api/orchestration/threads/{threadId}/bounded", get(orchestration_bounded))
            .route("/api/orchestration/threads/{threadId}/history", get(orchestration_history))
            .route("/api/orchestration/threads/{threadId}/transcript", get(orchestration_transcript))
            .route("/api/projects", get(projects_snapshot))
            .route("/api/preview/tunnel", get(preview_tunnel))
            .route("/api/projects/mutate", post(projects_mutate))
            .route("/api/pull-requests/diff", post(pull_requests_diff))
            .route("/api/voice/acceleration", post(handle_voice_http))
            .route("/api/voice/model-unload-timeout", post(handle_voice_http))
            .route("/api/voice/models", get(handle_voice_http))
            .route("/api/voice/models/cancel", post(handle_voice_http))
            .route("/api/voice/models/download", post(handle_voice_http))
            .route("/api/voice/models/link", post(handle_voice_http))
            .route("/api/voice/models/remove", post(handle_voice_http))
            .route("/api/voice/models/select", post(handle_voice_http))
            .route("/api/voice/post-process", post(handle_voice_http))
            .route("/api/voice/status", get(handle_voice_http))
            .route("/api/voice/transcribe", post(handle_voice_http))
            .route(DESKTOP_READINESS_PATH, get(desktop_readiness))
            .route(DESKTOP_READINESS_LEGACY_PATH, get(desktop_readiness))
            .route(DESKTOP_READINESS_ALIAS_PATH, get(desktop_readiness))
            .route(
                "/api/attachments/upload/{token}",
                post(attachment_upload).put(attachment_upload),
            )
            .route("/mcp", any(mcp_transport_handler))
            .layer(DefaultBodyLimit::max(DEFAULT_MAX_BODY_BYTES))
            .with_state(Arc::clone(&state));

        let ws_router = Router::new()
            .route("/ws", get(handle_ws_upgrade))
            .layer(axum::Extension(Arc::clone(&state.mobile_files)))
            .with_state(Arc::clone(&state.ws_rpc));

        let preview_router = Router::new()
            .route("/api/preview-stream/{*path}", get(preview_stream))
            .route("/api/preview-stream/upload", post(preview_upload))
            .layer(DefaultBodyLimit::max(100 * 1024 * 1024))
            .with_state(Arc::clone(&state));

        let voice_ws_router = Router::new()
            .route("/ws/voice", get(handle_voice_ws_upgrade))
            .with_state(Arc::clone(&state.ws_voice));

        let device_hub_router = Router::new()
            .route("/api/device-hub/{*path}", any(handle_device_hub_proxy))
            .with_state(Arc::clone(&state.device_hub));

        let assets_router = Router::new()
            .route("/api/assets/{*path}", get(serve_asset).head(serve_asset))
            .with_state((Arc::clone(&static_assets), state.ws_rpc.dispatcher.attachments()));

        let fallback_router = Router::new()
            .fallback(spa_fallback_handler)
            .with_state(static_assets);

        Router::new()
            .merge(auth_limited)
            .merge(api_routes)
            .merge(assets_router)
            .merge(ws_router)
            .merge(preview_router)
            .merge(voice_ws_router)
            .merge(device_hub_router)
            .fallback_service(fallback_router)
            .layer(middleware::from_fn_with_state(
                Arc::clone(&state.origin_guard),
                origin_guard_middleware,
            ))
    }
}

async fn well_known_environment(State(state): State<Arc<GatewayState>>) -> impl IntoResponse {
    Json(build_environment_descriptor(&state))
}

async fn well_known_oauth_server(headers: HeaderMap) -> impl IntoResponse {
    let (origin, _) = request_origin_info(&headers);
    let urls = McpOAuthUrls::from_origin(origin);
    Json(urls.authorization_server_metadata())
}

async fn well_known_oauth_resource(headers: HeaderMap) -> impl IntoResponse {
    let (origin, _) = request_origin_info(&headers);
    let urls = McpOAuthUrls::from_origin(origin);
    Json(urls.protected_resource_metadata())
}

async fn require_api_auth(
    state: &GatewayState,
    headers: &HeaderMap,
    method: &str,
    path: &str,
) -> Result<crate::auth::AuthenticatedSession, Response> {
    let (origin, _) = request_origin_info(headers);
    let htu = format!("{origin}{path}");
    match state
        .auth
        .authenticate_http_headers(headers, method, &htu, unix_now_secs())
    {
        Ok(s) if path.starts_with("/api/orchestration/") && !s.has_scope("orchestration:read") =>
            Err(gateway_err_response(GatewayError::Forbidden {
                reason: "orchestration snapshot requires orchestration:read".into(),
            })),
        Ok(s) if !s.is_mcp_client => Ok(s),
        Ok(_) => Err(gateway_err_response(GatewayError::Forbidden {
            reason: String::from("mcp-client tokens are restricted to /mcp"),
        })),
        Err(err) => Err(gateway_err_response(err)),
    }
}

async fn webhook_ingress(
    State(state): State<Arc<GatewayState>>,
    Path((hook_id, token)): Path<(String, String)>,
    request: Request<Body>,
) -> Response {
    match state.ws_rpc.dispatcher.scheduled() {
        Some(tasks) => tasks.webhook(hook_id, token, request).await,
        None => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

async fn orchestration_shell(
    State(state): State<Arc<GatewayState>>,
    Query(q): Query<BTreeMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_api_auth(&state, &headers, "GET", "/api/orchestration/shell").await {
        return resp;
    }
    let omit_idle = q.get("omitIdleSubagents").is_some_and(|v| v == "1");
    if let Some(cursor) = q.get("resumeFrom").and_then(|s| s.parse::<u64>().ok())
        && crate::projection_sql_shell::read_application_sequence(&state.auth.sqlite).ok() == Some(cursor)
    {
        return Json(serde_json::json!({"resumable":true})).into_response();
    }
    match load_client_shell(&state.auth.sqlite, 0, omit_idle) {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(err) => gateway_err_response(err),
    }
}

async fn orchestration_bounded(
    State(state): State<Arc<GatewayState>>,
    Path(thread_id): Path<String>,
    Query(q): Query<BTreeMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let path = format!("/api/orchestration/threads/{thread_id}/bounded");
    if let Err(resp) = require_api_auth(&state, &headers, "GET", &path).await {
        return resp;
    }
    let query = BoundedQuery {
        compact_turn_items: q.get("compactTurnItems").is_some_and(|v| v == "1"),
        dedupe_bodies: q.get("dedupeBodies").is_some_and(|v| v == "1"),
        compact_ids: q.get("compactIds").is_some_and(|v| v == "1"),
        defer_work: q.get("deferWork").is_some_and(|v| v == "1"),
    };
    match load_bounded_thread_snapshot(&state.auth.sqlite, &thread_id, 0, &query) {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(err) => gateway_err_response(err),
    }
}

async fn orchestration_history(
    State(state): State<Arc<GatewayState>>,
    Path(thread_id): Path<String>,
    Query(q): Query<BTreeMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let path = format!("/api/orchestration/threads/{thread_id}/history");
    if let Err(resp) = require_api_auth(&state, &headers, "GET", &path).await {
        return resp;
    }
    let query = HistoryQuery {
        cursor: q.get("cursor").cloned(),
        through_entry_id: q.get("throughEntryId").cloned(),
        view: q.get("view").cloned(),
        compact_ids: q.get("compactIds").is_some_and(|v| v == "1"),
        defer_work: q.get("deferWork").is_some_and(|v| v == "1"),
    };
    match load_thread_history_page(&state.auth.sqlite, &thread_id, 0, &query) {
        Ok(page) => Json(page).into_response(),
        Err(err) => gateway_err_response(err),
    }
}

async fn orchestration_transcript(
    State(state): State<Arc<GatewayState>>,
    Path(thread_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let path = format!("/api/orchestration/threads/{thread_id}/transcript");
    if let Err(resp) = require_api_auth(&state, &headers, "GET", &path).await {
        return resp;
    }
    match load_thread_transcript(&state.auth.sqlite, &thread_id) {
        Ok(transcript) => Json(transcript).into_response(),
        Err(err) => gateway_err_response(err),
    }
}

async fn projects_snapshot(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
) -> Response {
    match require_api_auth(&state, &headers, "GET", "/api/projects").await {
        Err(resp) => return resp,
        Ok(session) if !session.has_scope("orchestration:read") => {
            return gateway_err_response(GatewayError::Forbidden {
                reason: "project snapshot requires orchestration:read".into(),
            });
        }
        Ok(_) => {}
    }
    match load_projects_snapshot(&state.auth.sqlite) {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(err) => gateway_err_response(err),
    }
}

async fn projects_mutate(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let session = match require_api_auth(&state, &headers, "POST", "/api/projects/mutate").await {
        Ok(session) => session,
        Err(resp) => return resp,
    };
    let Some(projects) = state.ws_rpc.dispatcher.projects() else {
        return gateway_err_response(GatewayError::ServiceUnavailable {
            reason: "project service is unavailable".into(),
        });
    };
    match projects.execute(body, &session).await {
        Ok(project) => Json(project).into_response(),
        Err(err) => gateway_err_response(err),
    }
}

#[path = "http_pr_diff.rs"]
mod http_pr_diff;
use http_pr_diff::pull_requests_diff;

async fn mcp_oauth_register(
    State(state): State<Arc<GatewayState>>,
    Json(reg): Json<McpClientRegistration>,
) -> Response {
    match state.mcp_oauth.register(&reg) {
        Ok(client) => (StatusCode::CREATED, Json(client)).into_response(),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err.to_string() }))).into_response(),
    }
}

async fn mcp_oauth_token(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    Json(req): Json<McpTokenRequest>,
) -> Response {
    let (origin, _) = request_origin_info(&headers);
    let urls = McpOAuthUrls::from_origin(origin);
    match state.mcp_oauth.exchange_code(&urls, &req) {
        Ok(tok) => Json(tok).into_response(),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err.to_string() }))).into_response(),
    }
}

async fn attachment_upload(
    State(state): State<Arc<GatewayState>>, token: Path<String>, headers: HeaderMap, body: Body,
) -> Response {
    let Some(store) = state.ws_rpc.dispatcher.attachments() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    crate::attachments::attachment_upload(State(store), token, headers, body).await
}

type AssetSources = (Arc<StaticAssetsState>, Option<Arc<crate::attachments::AttachmentStore>>);

async fn serve_asset(
    State((assets, store)): State<AssetSources>, method: Method, path: Path<String>, headers: HeaderMap,
) -> Response {
    if let Some((token, _)) = path.0.split_once('/')
        && token.contains('.') && token.len() > 43
        && let Some(store) = store
    {
        return crate::attachments::attachment_asset(State(store), method, path, headers).await;
    }
    assets_handler(State(assets), method, path, headers).await
}

async fn mcp_transport_handler(
    State(state): State<Arc<GatewayState>>,
    req: Request<Body>,
) -> Response {
    let (origin, _) = request_origin_info(req.headers());
    if let Some(router) = &state.mcp_router {
        let method = req.method().as_str().to_owned();
        let path = req.uri().path().to_owned();
        let mut hdrs = BTreeMap::new();
        for (k, v) in req.headers() {
            if let Ok(s) = v.to_str() {
                hdrs.insert(k.as_str().to_ascii_lowercase(), s.to_owned());
            }
        }
        let body = axum::body::to_bytes(req.into_body(), DEFAULT_MAX_BODY_BYTES)
            .await
            .map(|b| b.to_vec())
            .unwrap_or_default();
        let mcp_req = McpHttpRequest {
            origin_url: origin,
            method,
            path,
            headers: hdrs,
            body,
        };
        let mcp_resp = router.handle(&mcp_req).await;
        let status = StatusCode::from_u16(mcp_resp.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let mut resp = (status, mcp_resp.body).into_response();
        for (k, v) in mcp_resp.headers {
            if let (Ok(name), Ok(val)) = (
                axum::http::header::HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(&v),
            ) {
                resp.headers_mut().insert(name, val);
            }
        }
        return resp;
    }
    let urls = McpOAuthUrls::from_origin(origin);
    let mut resp = (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" }))).into_response();
    let www = format!("Bearer resource_metadata=\"{}\"", urls.resource_metadata_url());
    if let Ok(val) = HeaderValue::from_str(&www) {
        resp.headers_mut().insert(WWW_AUTHENTICATE, val);
    }
    resp
}
