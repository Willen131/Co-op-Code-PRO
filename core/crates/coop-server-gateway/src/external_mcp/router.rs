//! Serve external MCP and its OAuth consent flow on a dedicated listener.
//! Require a loopback peer and reject MCP Origin headers before authentication.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{ConnectInfo, DefaultBodyLimit, FromRequest, Request, State};
use axum::http::header::ORIGIN;
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use coop_mcp::{
    McpClientRegistration, McpError, McpOAuthUrls, McpServerRouter, McpSessionRegistry,
    McpTokenRequest,
};
use parking_lot::RwLock;
use reqwest::Url;
use serde_json::json;

use super::ExternalMcpContext;
use crate::http_auth_handlers::request_origin_info;
use crate::oauth_approval::{mcp_oauth_approval, mcp_oauth_authorize, mcp_oauth_decision};
use crate::{
    AUTH_MAX_BODY_BYTES, GatewayState, OriginGuardConfig, ServerMode, is_loopback_hostname,
    is_loopback_ip, origin_guard_middleware,
};

pub struct ExternalMcpRouter;

impl ExternalMcpRouter {
    pub fn build(ctx: Arc<ExternalMcpContext>) -> Router {
        let sessions = McpSessionRegistry::new(
            ctx.env_id.clone(),
            format!("http://127.0.0.1:{}/mcp", ctx.config.port),
        );
        let router = Arc::new(
            McpServerRouter::new_external(sessions)
                .with_client_authenticator(Arc::new(super::auth::Authenticator(ctx.clone()))),
        );
        super::register(&router, &ctx);

        // Funnel's public port can differ from the listener. Check the full origin per request.
        let guard = Arc::new(RwLock::new(OriginGuardConfig {
            server_mode: ServerMode::Web,
            bound_port: None,
            ..OriginGuardConfig::default()
        }));
        let oauth = Router::new()
            .route("/oauth/mcp/register", post(register_client))
            .route("/oauth/mcp/approval", post(mcp_oauth_approval))
            .route_layer(middleware::from_fn_with_state(
                Arc::clone(&ctx.state),
                crate::oauth_approval::limit_public_oauth,
            ))
            .route(
                "/.well-known/oauth-authorization-server",
                get(server_metadata),
            )
            .route(
                "/.well-known/oauth-protected-resource",
                get(resource_metadata),
            )
            .route(
                "/.well-known/oauth-protected-resource/mcp",
                get(resource_metadata),
            )
            .route("/oauth/mcp/authorize", get(mcp_oauth_authorize))
            .route("/oauth/mcp/decision", post(mcp_oauth_decision))
            .route("/oauth/mcp/token", post(exchange_token))
            .route("/connect-agent", get(super::auth::connect_agent))
            .layer(axum::Extension(ctx.clone()))
            .layer(axum::Extension(crate::oauth_approval::ExternalConsent))
            .layer(DefaultBodyLimit::max(AUTH_MAX_BODY_BYTES))
            .with_state(Arc::clone(&ctx.state));

        Router::new()
            .route("/mcp", any(transport))
            .with_state(router)
            .merge(oauth)
            .layer(middleware::from_fn_with_state(
                guard,
                origin_guard_middleware,
            ))
            .layer(middleware::from_fn(external_guard))
    }
}

async fn external_guard(req: Request, next: Next) -> Response {
    let Some(peer) = req.extensions().get::<ConnectInfo<SocketAddr>>() else {
        return StatusCode::FORBIDDEN.into_response();
    };
    if !is_loopback_ip(peer.0.ip()) || !valid_external_origin(req.headers()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(req).await
}

fn valid_external_origin(headers: &HeaderMap) -> bool {
    if [
        "host",
        "authorization",
        "x-forwarded-proto",
        "coop-mode-limit",
    ]
    .iter()
    .any(|name| headers.get_all(*name).iter().count() > 1)
    {
        return false;
    }
    let (origin, https) = request_origin_info(headers);
    let Ok(url) = Url::parse(&origin) else {
        return false;
    };
    if url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_matches(['[', ']']);
    if !(is_loopback_hostname(host) || (https && crate::is_tailnet_hostname(host))) {
        return false;
    }
    let values = headers.get_all(ORIGIN);
    let mut origins = values.iter();
    let Some(value) = origins.next() else {
        return true;
    };
    origins.next().is_none() && value.as_bytes() == url.origin().ascii_serialization().as_bytes()
}

fn oauth_urls(headers: &HeaderMap) -> McpOAuthUrls {
    McpOAuthUrls::from_origin(request_origin_info(headers).0)
}

async fn server_metadata(headers: HeaderMap) -> impl IntoResponse {
    Json(oauth_urls(&headers).authorization_server_metadata())
}

async fn resource_metadata(headers: HeaderMap) -> impl IntoResponse {
    Json(oauth_urls(&headers).protected_resource_metadata())
}

async fn register_client(
    State(state): State<Arc<GatewayState>>,
    body: Result<Json<McpClientRegistration>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Ok(Json(registration)) = body else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_client_metadata",
            "Invalid registration metadata.",
        );
    };
    match state.mcp_oauth.register(&registration) {
        Ok(client) => (StatusCode::CREATED, Json(client)).into_response(),
        Err(err) => oauth_failure(err),
    }
}

fn oauth_error(status: StatusCode, error: &str, description: &str) -> Response {
    (
        status,
        [("cache-control", "no-store"), ("pragma", "no-cache")],
        Json(json!({"error": error, "error_description": description})),
    )
        .into_response()
}

fn server_error() -> Response {
    oauth_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "server_error",
        "Unable to process the OAuth request.",
    )
}

fn oauth_failure(err: McpError) -> Response {
    match err {
        McpError::OAuth { error, description } if error != "server_error" => {
            oauth_error(StatusCode::BAD_REQUEST, &error, &description)
        }
        _ => server_error(),
    }
}

async fn exchange_token(
    axum::Extension(ctx): axum::Extension<Arc<ExternalMcpContext>>,
    headers: HeaderMap,
    body: Request,
) -> Response {
    let media_type = headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next())
        .unwrap_or_default()
        .trim();
    let invalid = |status| oauth_error(status, "invalid_request", "Invalid token request.");
    let request: McpTokenRequest =
        if media_type.eq_ignore_ascii_case("application/x-www-form-urlencoded") {
            let Ok(axum::Form(form)) = axum::Form::from_request(body, &()).await else {
                return invalid(StatusCode::BAD_REQUEST);
            };
            form
        } else if media_type.eq_ignore_ascii_case("application/json") {
            let Ok(Json(value)) = Json::from_request(body, &()).await else {
                return invalid(StatusCode::BAD_REQUEST);
            };
            value
        } else {
            return invalid(StatusCode::UNSUPPORTED_MEDIA_TYPE);
        };
    let urls = oauth_urls(&headers);
    let Ok(result) =
        tokio::task::spawn_blocking(move || super::grants::exchange(&ctx, &urls, &request)).await
    else {
        return server_error();
    };
    match result {
        Ok(token) => (
            [("cache-control", "no-store"), ("pragma", "no-cache")],
            Json(token),
        )
            .into_response(),
        Err(err) => oauth_failure(err),
    }
}

async fn transport(State(router): State<Arc<McpServerRouter>>, req: Request) -> Response {
    crate::http_routes::serve_mcp(&router, req, 42 * 1024 * 1024).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn internal_failures_do_not_expose_diagnostics() -> Result<(), Box<dyn std::error::Error>>
    {
        for error in [
            McpError::Bridge {
                message: "private/path".into(),
            },
            McpError::OAuth {
                error: "server_error".into(),
                description: "private/path".into(),
            },
        ] {
            let response = oauth_failure(error);
            assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
            let bytes = axum::body::to_bytes(response.into_body(), 1024).await?;
            let body: serde_json::Value = serde_json::from_slice(&bytes)?;
            assert_eq!(body["error"], "server_error");
            assert!(!body.to_string().contains("private/path"));
        }
        Ok(())
    }
}
