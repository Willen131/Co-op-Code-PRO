//! @layer L2
//! @purpose MCP tool registry, JSON-RPC and SSE transport, OAuth and stdio bridge
//! @invariants Strict Origin rejection on every transport; never imports another L2 crate
//! @public-surface McpServerRouter, McpSessionRegistry, McpOAuthEngine, McpToolHandler, McpError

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
