//! MCP tool registry, JSON-RPC and SSE transport, OAuth and stdio bridge
//! Strict Origin rejection on every transport; never imports another L2 crate

pub mod catalog;
pub mod oauth;
pub mod oauth_util;
pub mod registry;
pub mod stdio_bridge;
pub mod transport_http;

pub use catalog::{
    BUILTIN_TOOLS, McpExtensionGroup, McpProfileTier, McpToolSpec, McpToolkit,
    extension_group_tools, find_builtin_tool, is_core_tool, is_gateway_tool,
    is_readonly_leaf_tool, is_subagent_hidden_tool, tool_count_by_toolkit,
};
pub use oauth::{
    AUTHORIZATION_CODE_TTL_MS, AuthorizationRequest, AuthorizeParams, CLIENT_SESSION_TTL_SECS,
    DEFAULT_CLIENT_NAME, MAX_CLIENT_ID_LENGTH, MAX_CLIENT_NAME_LENGTH, MAX_REDIRECT_URIS,
    MAX_REDIRECT_URI_LENGTH, MAX_UNBOUNDED_CLIENT_ID_REDIRECT_URIS, MCP_OAUTH_SCOPES,
    MCP_PEER_LINK_SOFTWARE_ID, McpAuthorizationServerMetadata, McpBearerClaims,
    McpClientRegistration, McpOAuthClient, McpOAuthEngine, McpOAuthUrls,
    McpProtectedResourceMetadata, McpTokenRequest, McpTokenResponse, redirect_matches,
};
pub use registry::{
    COOP_TOOL_CALL_NAME, COOP_TOOL_HELP_NAME, DEFAULT_LIVENESS_WINDOW_MS, DIRECT_DEFERRED_TOOLS,
    MAX_EXPOSURE_SESSIONS, MAX_SEARCH_RESULTS, MCP_TOOL_EXPOSURE_HEADER, McpCapability,
    McpClientScope, McpInvocationScope, McpIssuedSession, McpSessionRequest, McpSessionRegistry,
    McpThreadScope, McpToolContext, McpToolExposure, McpToolHandler, STALE_RECORD_WINDOWS,
    TOOL_SEARCH_NAME, strip_coop_tool_prefix,
};
pub use stdio_bridge::{
    AcpMcpStdioBridge, BridgeError, McpAppBackend, McpAppCallToolInput, McpAppCallToolResult,
    McpAppReadResourceInput, McpAppReadResourceResult, McpAppRequestError,
    McpAppRequestErrorReason, McpAppRequests, McpAppToolInfo, McpAppToolInfoInput,
    McpAppTurnItemRecord, McpAppUpdateModelContextInput, extract_sse_payloads,
};
pub use transport_http::{
    COOP_LINK_EXPIRES_AT_HEADER, COOP_MODE_LIMIT_HEADER, COOP_SENDER_THREAD_HEADER,
    JSON_RPC_FORBIDDEN, JSON_RPC_INVALID_PARAMS, JSON_RPC_INVALID_REQUEST,
    JSON_RPC_METHOD_NOT_FOUND, JSON_RPC_PARSE_ERROR, MCP_PROTOCOL_LATEST, MCP_PROTOCOL_LEGACY,
    McpClientAuthenticator, McpHttpRequest, McpHttpResponse, McpModeLimit, McpResource,
    McpResourceHandler, McpServerRouter, McpSseEvent, negotiate_protocol_version,
};

#[derive(Debug, thiserror::Error)]
pub enum McpError {
    #[error("unknown MCP tool: {name}")]
    UnknownTool { name: String },
    #[error("unknown MCP resource: {uri}")]
    UnknownResource { uri: String },
    #[error("tool call failed for {name}: {message}")]
    ToolFailed { name: String, message: String },
    #[error("invalid JSON-RPC request: {reason}")]
    InvalidRequest { reason: String },
    #[error("unauthorized MCP request: {reason}")]
    Unauthorized { reason: String },
    #[error("forbidden MCP request: {reason}")]
    Forbidden { reason: String },
    #[error("OAuth error ({error}): {description}")]
    OAuth { error: String, description: String },
    #[error("bridge error: {message}")]
    Bridge { message: String },
    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

#[cfg(test)]
mod tool_listing_tests {
    use std::sync::Arc;

    use super::*;
    use crate::registry::BoxFuture;
    use serde_json::{Value, json};

    struct AnnotatedTool;

    impl McpToolHandler for AnnotatedTool {
        fn name(&self) -> &str {
            "task_status"
        }

        fn description(&self) -> &str {
            "Read status"
        }

        fn input_schema(&self) -> Value {
            json!({"type": "object"})
        }

        fn annotations(&self) -> Option<Value> {
            Some(json!({"readOnlyHint": true, "destructiveHint": false}))
        }

        fn call<'a>(
            &'a self,
            _: &'a McpToolContext,
            _: Value,
        ) -> BoxFuture<'a, Result<Value, McpError>> {
            Box::pin(async { Ok(Value::Null) })
        }
    }

    struct PlainTool;

    impl McpToolHandler for PlainTool {
        fn name(&self) -> &str {
            "task_plan"
        }

        fn description(&self) -> &str {
            "Update plan"
        }

        fn input_schema(&self) -> Value {
            json!({"type": "object"})
        }

        fn call<'a>(
            &'a self,
            _: &'a McpToolContext,
            _: Value,
        ) -> BoxFuture<'a, Result<Value, McpError>> {
            Box::pin(async { Ok(Value::Null) })
        }
    }

    #[tokio::test]
    async fn tools_list_includes_only_explicit_annotations() -> Result<(), McpError> {
        let sessions = McpSessionRegistry::new("env", "https://example.test/mcp");
        let session = sessions.issue(McpSessionRequest::new("thread", "provider"));
        let router = McpServerRouter::new(sessions);
        router.register_tool(Arc::new(AnnotatedTool));
        router.register_tool(Arc::new(PlainTool));

        let body = serde_json::to_vec(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}))?;
        let request = McpHttpRequest::new("https://example.test", body)
            .with_header("authorization", format!("Bearer {}", session.raw_token));
        let deferred = request
            .clone()
            .with_header(MCP_TOOL_EXPOSURE_HEADER, "deferred");
        for req in [&request, &deferred] {
            let response = router.handle(req).await;
            assert_eq!(response.status, 200);
            let body: Value = serde_json::from_slice(&response.body)?;
            assert_eq!(
                body["result"]["tools"],
                json!([
                    {"name": "task_plan", "description": "Update plan", "inputSchema": {"type": "object"}},
                    {
                        "name": "task_status",
                        "description": "Read status",
                        "inputSchema": {"type": "object"},
                        "annotations": {"readOnlyHint": true, "destructiveHint": false}
                    }
                ])
            );
        }
        Ok(())
    }
}
