//! HTTP boundary shared by the built-in and external MCP listeners.
use axum::body::{Body, to_bytes};
use axum::http::{HeaderName, HeaderValue, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use coop_mcp::{McpHttpRequest, McpServerRouter};

use crate::http_auth_handlers::request_origin_info;

pub(crate) async fn serve_mcp(
    router: &McpServerRouter,
    req: Request<Body>,
    limit: usize,
) -> Response {
    let headers = req.headers();
    if headers.contains_key("origin") {
        return StatusCode::FORBIDDEN.into_response();
    }
    if req.method() != axum::http::Method::POST {
        return (StatusCode::METHOD_NOT_ALLOWED, [("allow", "POST")]).into_response();
    }
    // Validate singleton fields before converting HeaderMap into a string map.
    let mut request = McpHttpRequest::new(request_origin_info(headers).0, Vec::new());
    request.method = req.method().to_string();
    request.path = req.uri().path().to_owned();
    for name in [
        "host",
        "x-forwarded-proto",
        "authorization",
        "content-length",
        "coop-mode-limit",
        "coop-sender-thread",
        "coop-tool-exposure",
        "mcp-session-id",
        "mcp-protocol-version",
    ] {
        let mut values = headers.get_all(name).iter();
        if let Some(value) = values.next() {
            let Ok(text) = value.to_str() else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            if values.next().is_some() || text.contains(',') {
                return StatusCode::BAD_REQUEST.into_response();
            }
            request.headers.insert(name.to_owned(), text.to_owned());
        }
    }
    // Check before polling even a chunked body. Dispatch rechecks the grant
    // because a client may be revoked during the upload.
    let result = if let Some(rejection) = router.preflight_rejection(&request) {
        rejection
    } else {
        if let Some(raw) = request.header("content-length") {
            let Ok(length) = raw.parse::<u64>() else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            if length > limit as u64 {
                return StatusCode::PAYLOAD_TOO_LARGE.into_response();
            }
        }
        let Ok(body) = to_bytes(req.into_body(), limit).await else {
            return StatusCode::PAYLOAD_TOO_LARGE.into_response();
        };
        request.body = body.to_vec();
        drop(body);
        router.handle(&request).await
    };
    let Ok(status) = StatusCode::from_u16(result.status) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let mut response = (status, result.body).into_response();
    for (key, value) in result.headers {
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(key.as_bytes()),
            HeaderValue::from_str(&value),
        ) {
            response.headers_mut().insert(name, value);
        }
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Bytes;
    use coop_mcp::{McpSessionRegistry, McpSessionRequest};
    use std::time::Duration;

    type Test = Result<(), Box<dyn std::error::Error>>;

    fn router() -> McpServerRouter {
        McpServerRouter::new(McpSessionRegistry::new("env", "http://127.0.0.1/mcp"))
    }

    fn stalled_upload() -> Body {
        Body::from_stream(futures_util::stream::pending::<Result<Bytes, std::io::Error>>())
    }

    #[tokio::test]
    async fn mcp_rejects_before_polling_unknown_length_and_large_uploads() -> Test {
        let router = router();
        for size in [None, Some("16777217")] {
            let mut post = Request::post("/mcp").header("host", "127.0.0.1");
            if let Some(size) = size {
                post = post.header("content-length", size);
            }
            let response = tokio::time::timeout(
                Duration::from_secs(2),
                serve_mcp(
                    &router,
                    post.body(stalled_upload())?,
                    super::super::DEFAULT_MAX_BODY_BYTES,
                ),
            )
            .await?;
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            assert!(
                response.headers()["www-authenticate"]
                    .to_str()?
                    .contains("resource_metadata")
            );
        }
        let req = Request::post("/mcp")
            .header("origin", "null")
            .body(stalled_upload())?;
        let response =
            tokio::time::timeout(Duration::from_secs(2), serve_mcp(&router, req, 64)).await?;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        Ok(())
    }

    #[tokio::test]
    async fn mcp_rejects_ambiguous_headers_and_enforces_stream_limit() -> Test {
        let router = router();
        let session = router
            .sessions()
            .issue(McpSessionRequest::new("thread", "p"));
        let authorized = || {
            Request::post("/mcp").header("authorization", format!("Bearer {}", session.raw_token))
        };
        let body = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        for name in [
            "host",
            "authorization",
            "x-forwarded-proto",
            "coop-mode-limit",
            "coop-tool-exposure",
            "content-length",
        ] {
            let req = authorized()
                .header(name, "1")
                .header(name, "2")
                .body(Body::from(body))?;
            assert_eq!(
                serve_mcp(&router, req, body.len()).await.status(),
                StatusCode::BAD_REQUEST,
                "{name}"
            );
        }
        let req = authorized()
            .header("coop-mode-limit", HeaderValue::from_bytes(&[0xff])?)
            .body(Body::from(body))?;
        assert_eq!(
            serve_mcp(&router, req, body.len()).await.status(),
            StatusCode::BAD_REQUEST
        );
        let req = authorized().body(Body::from(body))?;
        let result = serve_mcp(&router, req, body.len()).await;
        assert_eq!(result.status(), StatusCode::OK);
        let reply: serde_json::Value =
            serde_json::from_slice(&to_bytes(result.into_body(), 4096).await?)?;
        assert_eq!(reply["id"], 1);
        assert_eq!(reply["result"], serde_json::json!({}));
        let req = authorized().body(Body::from(body))?;
        assert_eq!(
            serve_mcp(&router, req, body.len() - 1).await.status(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
        let req = authorized()
            .header("content-length", "16777217")
            .body(stalled_upload())?;
        let response = tokio::time::timeout(
            Duration::from_secs(2),
            serve_mcp(&router, req, super::super::DEFAULT_MAX_BODY_BYTES),
        )
        .await?;
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        Ok(())
    }

    #[tokio::test]
    async fn mcp_rechecks_credentials_after_upload() -> Test {
        let router = router();
        let session = router
            .sessions()
            .issue(McpSessionRequest::new("thread", "p"));
        let registry = router.sessions().clone();
        let upload = futures_util::stream::once(async move {
            registry.revoke_provider_session(&session.provider_session_id);
            Ok::<_, std::io::Error>(Bytes::from_static(
                br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#,
            ))
        });
        let req = Request::post("/mcp")
            .header("authorization", format!("Bearer {}", session.raw_token))
            .body(Body::from_stream(upload))?;
        let response = serve_mcp(&router, req, 1024).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(router.sessions().resolve(&session.raw_token).is_none());
        Ok(())
    }
}
