//! Validate MCP transports and route JSON-RPC calls
//! External routers accept client credentials and explicitly registered handlers only
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, OnceLock};

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::McpError;
use crate::catalog::{McpExtensionGroup, extension_group_tools, is_gateway_tool};
use crate::registry::{
    BoxFuture, COOP_TOOL_CALL_NAME, COOP_TOOL_HELP_NAME, ListedTool, MCP_TOOL_EXPOSURE_HEADER,
    McpInvocationScope, McpSessionRegistry, McpToolContext, McpToolExposure, McpToolHandler,
    TOOL_SEARCH_NAME, strip_coop_tool_prefix,
};

pub const MCP_PROTOCOL_LEGACY: &str = "2025-06-18";
pub const MCP_PROTOCOL_LATEST: &str = "2026-07-28";
pub const COOP_MODE_LIMIT_HEADER: &str = "coop-mode-limit";
pub const COOP_SENDER_THREAD_HEADER: &str = "coop-sender-thread";
pub const COOP_LINK_EXPIRES_AT_HEADER: &str = "coop-link-expires-at";

pub const JSON_RPC_PARSE_ERROR: i64 = -32700;
pub const JSON_RPC_INVALID_REQUEST: i64 = -32600;
pub const JSON_RPC_METHOD_NOT_FOUND: i64 = -32601;
pub const JSON_RPC_INVALID_PARAMS: i64 = -32602;
pub const JSON_RPC_INTERNAL_ERROR: i64 = -32603;
pub const JSON_RPC_FORBIDDEN: i64 = -32003;

pub fn negotiate_protocol_version(requested: Option<&str>) -> &'static str {
    match requested {
        Some(MCP_PROTOCOL_LATEST) => MCP_PROTOCOL_LATEST,
        Some(MCP_PROTOCOL_LEGACY) => MCP_PROTOCOL_LEGACY,
        _ => MCP_PROTOCOL_LEGACY,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpModeLimit {
    pub runtime_mode: String,
    pub interaction_mode: String,
}

impl McpModeLimit {
    fn rank(mode: &str) -> Option<usize> {
        ["approval-required","auto-accept-edits","auto","full-access"].iter().position(|m| *m == mode)
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let mut parts = raw.trim().split('/');
        let runtime_mode = parts.next()?;
        let interaction_mode = parts.next()?;
        if parts.next().is_some() || Self::rank(runtime_mode).is_none()
            || !matches!(interaction_mode, "default" | "plan") {
            return None;
        }
        Some(Self {
            runtime_mode: runtime_mode.to_owned(),
            interaction_mode: interaction_mode.to_owned(),
        })
    }
}

#[derive(Debug, Clone)]
pub struct McpHttpRequest {
    pub origin_url: String,
    pub method: String,
    pub path: String,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

impl McpHttpRequest {
    pub fn new(origin_url: impl Into<String>, body: Vec<u8>) -> Self {
        Self {
            origin_url: origin_url.into(),
            method: String::from("POST"),
            path: String::from("/mcp"),
            headers: BTreeMap::new(),
            body,
        }
    }

    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.insert(name.into().to_ascii_lowercase(), value.into());
        self
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        let lower = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(k, _)| k.to_ascii_lowercase() == lower)
            .map(|(_, v)| v.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpHttpResponse {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

impl McpHttpResponse {
    pub fn empty(status: u16) -> Self {
        Self {
            status,
            headers: BTreeMap::new(),
            body: Vec::new(),
        }
    }

    pub fn json(status: u16, value: &Value) -> Self {
        let body = serde_json::to_vec(value).unwrap_or_default();
        let mut headers = BTreeMap::new();
        headers.insert(String::from("content-type"), String::from("application/json"));
        headers.insert(String::from("cache-control"), String::from("no-store"));
        Self { status, headers, body }
    }

    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.insert(name.into().to_ascii_lowercase(), value.into());
        self
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        let lower = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(k, _)| k.to_ascii_lowercase() == lower)
            .map(|(_, v)| v.as_str())
    }

    pub fn json_body(&self) -> Option<Value> {
        serde_json::from_slice(&self.body).ok()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpSseEvent {
    pub event: Option<String>,
    pub id: Option<String>,
    pub data: String,
}

impl McpSseEvent {
    pub fn message(data: String) -> Self {
        Self {
            event: Some(String::from("message")),
            id: None,
            data,
        }
    }

    pub fn to_sse_frame(&self) -> String {
        let mut out = String::new();
        if let Some(ev) = &self.event {
            out.push_str("event: ");
            out.push_str(ev);
            out.push('\n');
        }
        if let Some(id) = &self.id {
            out.push_str("id: ");
            out.push_str(id);
            out.push('\n');
        }
        for line in self.data.lines() {
            out.push_str("data: ");
            out.push_str(line);
            out.push('\n');
        }
        out.push('\n');
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpResource {
    pub uri: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(rename = "mimeType", skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
}

pub trait McpResourceHandler: Send + Sync {
    fn list(&self, scope: &McpInvocationScope) -> BoxFuture<'_, Result<Vec<McpResource>, McpError>>;
    fn read<'a>(
        &'a self,
        scope: &'a McpInvocationScope,
        uri: &'a str,
    ) -> BoxFuture<'a, Result<Value, McpError>>;
}

pub trait McpClientAuthenticator: Send + Sync {
    fn authenticate(&self, raw_bearer_token: &str, expected_resource: &str) -> Option<McpInvocationScope>;
}

fn tool_descriptor(handler: &dyn McpToolHandler) -> Value {
    let mut tool = json!({
        "name": handler.name(),
        "description": handler.description(),
        "inputSchema": handler.input_schema()
    });
    if let Some(annotations) = handler.annotations() {
        tool["annotations"] = annotations;
    }
    tool
}

pub struct McpServerRouter {
    external: bool,
    sessions: McpSessionRegistry,
    exposure: McpToolExposure,
    client_auth: OnceLock<Arc<dyn McpClientAuthenticator>>,
    discovery: OnceLock<()>,
    tools: RwLock<HashMap<String, Arc<dyn McpToolHandler>>>,
    resources: RwLock<Option<Arc<dyn McpResourceHandler>>>,
    server_name: String,
    server_version: String,
}

impl McpServerRouter {
    /// Client-only catalog. Never resolve provider session credentials or built-in discovery.
    pub fn new_external(sessions: McpSessionRegistry) -> Self {
        Self { external: true, ..Self::new(sessions) }
    }

    pub fn new(sessions: McpSessionRegistry) -> Self {
        Self {
            external: false,
            sessions,
            exposure: McpToolExposure::new(),
            client_auth: OnceLock::new(),
            discovery: OnceLock::new(),
            tools: RwLock::new(HashMap::new()),
            resources: RwLock::new(None),
            server_name: String::from("coop-code"),
            server_version: String::from(env!("CARGO_PKG_VERSION")),
        }
    }

    pub fn with_client_authenticator(self, auth: Arc<dyn McpClientAuthenticator>) -> Self {
        self.set_client_authenticator(auth);
        self
    }

    pub fn set_client_authenticator(&self, auth: Arc<dyn McpClientAuthenticator>) -> bool {
        self.client_auth.set(auth).is_ok()
    }

    pub fn enable_tool_discovery(&self) {
        let _ = self.discovery.set(());
    }

    pub fn with_resource_handler(&self, handler: Arc<dyn McpResourceHandler>) {
        *self.resources.write() = Some(handler);
    }

    pub fn register_tool(&self, handler: Arc<dyn McpToolHandler>) {
        let name = handler.name().to_owned();
        self.tools.write().insert(name, handler);
    }

    pub fn exposure(&self) -> &McpToolExposure {
        &self.exposure
    }

    pub fn sessions(&self) -> &McpSessionRegistry {
        &self.sessions
    }

    pub async fn handle(&self, req: &McpHttpRequest) -> McpHttpResponse {
        let mut scope = match self.authenticate(req) {
            Ok(s) => s,
            Err(resp) => return resp,
        };
        if let Some(limit_raw) = req.header(COOP_MODE_LIMIT_HEADER)
            && let Some(client) = scope.client.as_mut()
        {
            match McpModeLimit::parse(limit_raw) {
                Some(limit) => {
                    if client.narrowed_runtime_mode.as_deref().is_none_or(|approved|
                        McpModeLimit::rank(&limit.runtime_mode) < McpModeLimit::rank(approved)) {
                        client.narrowed_runtime_mode = Some(limit.runtime_mode);
                    }
                    if client.narrowed_interaction_mode.as_deref() != Some("plan") {
                        client.narrowed_interaction_mode = Some(limit.interaction_mode);
                    }
                }
                None => {
                    return McpHttpResponse::json(
                        400,
                        &json!({
                            "error": "invalid_mode_limit",
                            "message": "Coop-Mode-Limit must be <runtimeMode>/<interactionMode>."
                        }),
                    );
                }
            }
        }
        let link_expires_at = scope.client.as_ref().and_then(|c| c.link_expires_at.clone());
        let deferred = req.header(MCP_TOOL_EXPOSURE_HEADER) == Some("deferred");
        let response = self.dispatch_body(&scope, &req.body, deferred).await;
        match link_expires_at {
            Some(ts) => response.with_header(COOP_LINK_EXPIRES_AT_HEADER, ts),
            None => response,
        }
    }

    fn authenticate(&self, req: &McpHttpRequest) -> Result<McpInvocationScope, McpHttpResponse> {
        // Refuse browser origins before credentials, including large-body preflight.
        if req.header("origin").is_some() {
            return Err(McpHttpResponse::empty(403));
        }
        if req.method != "POST" {
            return Err(McpHttpResponse::empty(405).with_header("allow", "POST"));
        }
        let Some(raw_token) = extract_bearer_token(req.header("authorization")) else {
            return Err(unauthorized_response(req, false, true));
        };
        let is_provider_token = looks_like_provider_token(raw_token);
        if is_provider_token && !self.external {
            if let Some(scope) = self.sessions.resolve(raw_token) {
                return Ok(scope);
            }
            // Omit resource_metadata for bare provider tokens so launched agents never trigger OAuth.
            return Err(unauthorized_response(req, true, false));
        }
        let expected_resource = format!("{}/mcp", req.origin_url.trim_end_matches('/'));
        if let Some(auth) = self.client_auth.get()
            && let Some(scope) = auth.authenticate(raw_token, &expected_resource)
            && scope.thread.is_none() && scope.client.is_some()
        {
            return Ok(scope);
        }
        Err(unauthorized_response(req, true, true))
    }

    async fn dispatch_body(
        &self,
        scope: &McpInvocationScope,
        body: &[u8],
        deferred: bool,
    ) -> McpHttpResponse {
        let Ok(payload) = serde_json::from_slice::<Value>(body) else {
            return json_rpc_error(Value::Null, JSON_RPC_PARSE_ERROR, "Parse error");
        };
        let Some(obj) = payload.as_object() else {
            return json_rpc_error(Value::Null, JSON_RPC_INVALID_REQUEST, "Invalid Request");
        };
        if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return json_rpc_error(Value::Null, JSON_RPC_INVALID_REQUEST, "Expected jsonrpc 2.0");
        }
        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            return json_rpc_error(Value::Null, JSON_RPC_INVALID_REQUEST, "Missing method");
        };
        let id = obj.get("id").cloned();
        let params = obj.get("params").cloned().unwrap_or(Value::Null);

        let Some(req_id) = id else {
            return McpHttpResponse::empty(202);
        };
        if self.external && !(req_id.is_number() || req_id.as_str().is_some_and(|s| s.len() <= 128)) {
            return json_rpc_error(Value::Null, JSON_RPC_INVALID_REQUEST, "Invalid request ID");
        }
        match method {
            "initialize" => self.handle_initialize(req_id, &params),
            "ping" => json_rpc_ok(req_id, json!({})),
            "tools/list" => self.handle_tools_list(req_id, scope, deferred),
            "tools/call" => self.handle_tools_call(req_id, scope, &params).await,
            "resources/list" => self.handle_resources_list(req_id, scope).await,
            "resources/read" => self.handle_resources_read(req_id, scope, &params).await,
            _ => json_rpc_error(req_id, JSON_RPC_METHOD_NOT_FOUND, "Method not found"),
        }
    }

    fn handle_initialize(&self, id: Value, params: &Value) -> McpHttpResponse {
        let requested = params.get("protocolVersion").and_then(Value::as_str);
        let negotiated = negotiate_protocol_version(requested);
        let capabilities = if self.external {
            json!({"tools": {"listChanged": false}})
        } else {
            json!({"tools": {"listChanged": true}, "resources": {}})
        };
        json_rpc_ok(
            id,
            json!({
                "protocolVersion": negotiated,
                "capabilities": capabilities,
                "serverInfo": {
                    "name": self.server_name,
                    "version": self.server_version
                }
            }),
        )
        .with_header("mcp-protocol-version", negotiated)
    }

    fn handle_tools_list(&self, id: Value, scope: &McpInvocationScope, deferred: bool) -> McpHttpResponse {
        let mut items: Vec<Value> = self
            .tools
            .read()
            .values()
            .filter(|handler| handler.available(scope) && (self.external ||
                scope.is_tool_visible_in_list(handler.name(), deferred, &self.exposure)))
            .map(|handler| tool_descriptor(handler.as_ref()))
            .collect();
        if self.discovery.get().is_some() && scope.thread.is_some() && !scope.is_read_only_leaf() {
            let discovery = if deferred {
                vec![(TOOL_SEARCH_NAME, json!({"query":{"type":"string"}}), vec!["query"])]
            } else {
                vec![
                    (COOP_TOOL_HELP_NAME, json!({"group":{"type":"string"},"tools":{"type":"array","items":{"type":"string"}}}), vec![]),
                    (COOP_TOOL_CALL_NAME, json!({"tool":{"type":"string"},"args":{"type":"object"}}), vec!["tool"]),
                ]
            };
            for (name, properties, required) in discovery {
                if scope.is_tool_visible_in_list(name, deferred, &self.exposure)
                    && let Some(spec) = crate::find_builtin_tool(name)
                {
                    items.push(json!({"name":name, "description":spec.description,
                        "inputSchema":{"type":"object","properties":properties,"required":required}}));
                }
            }
        }
        items.sort_by(|a, b| {
            let na = a.get("name").and_then(Value::as_str).unwrap_or("");
            let nb = b.get("name").and_then(Value::as_str).unwrap_or("");
            na.cmp(nb)
        });
        json_rpc_ok(id, json!({ "tools": items }))
    }

    async fn handle_tools_call(
        &self,
        id: Value,
        scope: &McpInvocationScope,
        params: &Value,
    ) -> McpHttpResponse {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return json_rpc_error(id, JSON_RPC_INVALID_PARAMS, "Missing tool name");
        };
        let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
        if self.external {
            return self.invoke_registered_tool(id, scope, name, args).await;
        }
        if name == TOOL_SEARCH_NAME {
            if scope.client.is_some() {
                return json_rpc_error(id, JSON_RPC_FORBIDDEN, "Tool search requires a provider session");
            }
            let query = args.get("query").and_then(Value::as_str).unwrap_or("");
            let catalog: Vec<ListedTool> = self
                .tools
                .read()
                .values()
                .filter(|h| h.available(scope) && scope.authorize_tool_call(h.name()).is_ok())
                .map(|h| ListedTool {
                    name: h.name().to_owned(),
                    description: h.description().to_owned(),
                })
                .collect();
            let found = self.exposure.search(scope.session_key(), query, &catalog);
            return json_rpc_ok(
                id,
                json!({
                    "content": [{ "type": "text", "text": serde_json::to_string(&found).unwrap_or_default() }],
                    "structuredContent": { "tools": found }
                }),
            );
        }
        if name == COOP_TOOL_HELP_NAME {
            return self.handle_gateway_help(id, scope, &args);
        }
        if name == COOP_TOOL_CALL_NAME {
            return self.handle_gateway_call(id, scope, &args).await;
        }
        if let Err(reason) = scope.authorize_tool_call(name) {
            return json_rpc_error(id, JSON_RPC_FORBIDDEN, &reason);
        }
        self.invoke_registered_tool(id, scope, name, args).await
    }

    fn handle_gateway_help(&self, id: Value, scope: &McpInvocationScope, args: &Value) -> McpHttpResponse {
        if let Err(reason) = scope.authorize_tool_call(COOP_TOOL_HELP_NAME) {
            return json_rpc_error(id, JSON_RPC_FORBIDDEN, &reason);
        }
        let requested_tools: Option<Vec<&str>> = args
            .get("tools")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).map(strip_coop_tool_prefix).collect());
        let group = args.get("group").and_then(Value::as_str);
        let mut items: Vec<Value> = self
            .tools
            .read()
            .values()
            .filter(|h| {
                let n = h.name();
                if !h.available(scope) || is_gateway_tool(n) || n == TOOL_SEARCH_NAME || scope.authorize_tool_call(n).is_err() {
                    return false;
                }
                let in_tools = requested_tools.as_ref().is_none_or(|list| list.contains(&n));
                let in_group = match group {
                    None | Some("all") => true,
                    Some("browser") => extension_group_tools(McpExtensionGroup::Browser).contains(&n),
                    Some("preview") => extension_group_tools(McpExtensionGroup::Preview).contains(&n),
                    Some("devices") => extension_group_tools(McpExtensionGroup::Devices).contains(&n),
                    Some(_) => false,
                };
                in_tools && in_group
            })
            .map(|h| match h.compact_signature() {
                Some(signature) => json!({"name":h.name(), "signature":signature}),
                None => tool_descriptor(h.as_ref()),
            })
            .collect();
        items.sort_by(|a, b| a["name"].as_str().unwrap_or("").cmp(b["name"].as_str().unwrap_or("")));
        let text = items.iter().map(|item| {
            item["signature"].as_str().map_or_else(|| item.to_string(), str::to_owned)
        }).collect::<Vec<_>>().join("\n");
        json_rpc_ok(id, json!({ "content": [{ "type": "text", "text": text }], "structuredContent": { "tools": items } }))
    }

    async fn handle_gateway_call(&self, id: Value, scope: &McpInvocationScope, args: &Value) -> McpHttpResponse {
        if let Err(reason) = scope.authorize_tool_call(COOP_TOOL_CALL_NAME) {
            return json_rpc_error(id, JSON_RPC_FORBIDDEN, &reason);
        }
        let Some(raw_target) = args.get("tool").or_else(|| args.get("name")).and_then(Value::as_str) else {
            return json_rpc_error(id, JSON_RPC_INVALID_PARAMS, "Missing target tool name");
        };
        let target = strip_coop_tool_prefix(raw_target);
        if is_gateway_tool(target) || target == TOOL_SEARCH_NAME {
            return json_rpc_error(id, JSON_RPC_INVALID_REQUEST, &format!("Recursive gateway call to \"{target}\" is not allowed."));
        }
        if let Err(reason) = scope.authorize_tool_call(target) {
            return json_rpc_error(id, JSON_RPC_FORBIDDEN, &reason);
        }
        let target_args = args.get("args").or_else(|| args.get("arguments")).cloned().unwrap_or_else(|| json!({}));
        if !self.tools.read().get(target).is_some_and(|h| h.available(scope)) {
            return json_rpc_error(id, JSON_RPC_INVALID_PARAMS, &format!("Unknown tool: {target}"));
        }
        self.exposure.activate(scope.session_key(), target);
        self.invoke_registered_tool(id, scope, target, target_args).await
    }

    async fn invoke_registered_tool(&self, id: Value, scope: &McpInvocationScope, name: &str, args: Value) -> McpHttpResponse {
        let Some(handler) = self.tools.read().get(name).cloned() else {
            return json_rpc_error(id, JSON_RPC_INVALID_PARAMS, &format!("Unknown tool: {name}"));
        };
        if !handler.available(scope) {
            handler.on_denied();
            return tool_denied(id, handler.as_ref());
        }
        let ctx = McpToolContext { scope: scope.clone(), tool_name: name.to_owned() };
        match handler.call(&ctx, args).await {
            Ok(result) => json_rpc_ok(id, result),
            Err(McpError::Forbidden { .. }) if handler.http_forbidden() => tool_denied(id, handler.as_ref()),
            Err(err) => json_rpc_ok(id, json!({ "isError": true, "content": [{ "type": "text", "text": err.to_string() }] })),
        }
    }

    async fn handle_resources_list(&self, id: Value, scope: &McpInvocationScope) -> McpHttpResponse {
        let handler = self.resources.read().clone();
        let Some(handler) = handler else {
            return json_rpc_ok(id, json!({ "resources": [] }));
        };
        match handler.list(scope).await {
            Ok(resources) => json_rpc_ok(id, json!({ "resources": resources })),
            Err(err) => json_rpc_error(id, JSON_RPC_INTERNAL_ERROR, &err.to_string()),
        }
    }

    async fn handle_resources_read(
        &self,
        id: Value,
        scope: &McpInvocationScope,
        params: &Value,
    ) -> McpHttpResponse {
        let Some(uri) = params.get("uri").and_then(Value::as_str) else {
            return json_rpc_error(id, JSON_RPC_INVALID_PARAMS, "Missing resource uri");
        };
        let handler = self.resources.read().clone();
        let Some(handler) = handler else {
            return json_rpc_error(id, JSON_RPC_INVALID_PARAMS, "Resource not found");
        };
        match handler.read(scope, uri).await {
            Ok(result) => json_rpc_ok(id, result),
            Err(err) => json_rpc_error(id, JSON_RPC_INTERNAL_ERROR, &err.to_string()),
        }
    }
}

#[path = "http_responses.rs"]
mod http_responses;
use http_responses::*;
