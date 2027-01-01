//! Parse authorization headers and encode challenge and JSON-RPC responses.
use super::*;

impl McpServerRouter {
    /// Allow a transport to reject an unauthenticated upload before reading its body.
    pub fn preflight_rejection(&self, req: &McpHttpRequest) -> Option<McpHttpResponse> {
        self.authenticate(req).err()
    }
}

pub(super) fn tool_denied(id: Value, handler: &dyn McpToolHandler) -> McpHttpResponse {
    let mut response = json_rpc_error(id, JSON_RPC_FORBIDDEN, "Tool unavailable for this caller");
    if handler.http_forbidden() {
        response.status = 403;
    }
    response
}

pub(super) fn looks_like_provider_token(token: &str) -> bool {
    !token.is_empty() && !token.contains('.')
}

pub(super) fn extract_bearer_token(header: Option<&str>) -> Option<&str> {
    let raw = header?.trim();
    let (scheme, token) = raw.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let trimmed = token.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

pub(super) fn unauthorized_response(req: &McpHttpRequest, presented_token: bool, offer_oauth: bool) -> McpHttpResponse {
    let mut parts = Vec::new();
    if offer_oauth {
        let origin = req.origin_url.trim_end_matches('/');
        parts.push(format!("resource_metadata=\"{origin}/.well-known/oauth-protected-resource/mcp\""));
    }
    if presented_token {
        parts.push(String::from("error=\"invalid_token\""));
    }
    let challenge = if parts.is_empty() {
        String::from("Bearer")
    } else {
        format!("Bearer {}", parts.join(", "))
    };
    McpHttpResponse::json(
        401,
        &json!({
            "error": "invalid_mcp_credential",
            "message": "A valid Co-op Code MCP credential is required."
        }),
    )
    .with_header("www-authenticate", challenge)
}

pub(super) fn json_rpc_ok(id: Value, result: Value) -> McpHttpResponse {
    McpHttpResponse::json(200, &json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

pub(super) fn json_rpc_error(id: Value, code: i64, message: &str) -> McpHttpResponse {
    McpHttpResponse::json(
        200,
        &json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message }
        }),
    )
}
