use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::McpError;
use crate::registry::BoxFuture;
use crate::transport_http::{JSON_RPC_METHOD_NOT_FOUND, MCP_PROTOCOL_LEGACY, McpHttpRequest};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("ACP MCP bridge error: {message}")]
pub struct BridgeError {
    pub message: String,
}

const STDIO_BUFFER_COMPACT_THRESHOLD: usize = 64 * 1024;

#[derive(Debug, Clone)]
pub struct AcpMcpStdioBridge {
    endpoint: String,
    authorization: String,
    session_id: Option<String>,
    protocol_version: Option<String>,
    buffer: String,
    cursor: usize,
}

impl AcpMcpStdioBridge {
    pub fn new(endpoint: impl Into<String>, authorization: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            authorization: authorization.into(),
            session_id: None,
            protocol_version: None,
            buffer: String::new(),
            cursor: 0,
        }
    }

    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    pub fn protocol_version(&self) -> Option<&str> {
        self.protocol_version.as_deref()
    }

    /// Buffers raw stdio bytes/text and yields complete trimmed non-empty JSON-RPC lines.
    pub fn push_chunk(&mut self, chunk: &str) -> Vec<String> {
        self.buffer.push_str(chunk);
        let mut lines = Vec::new();
        let mut cursor = self.cursor;
        while let Some(rel_pos) = self.buffer[cursor..].find('\n') {
            let newline_pos = cursor + rel_pos;
            let line = self.buffer[cursor..newline_pos].trim();
            if !line.is_empty() {
                lines.push(line.to_owned());
            }
            cursor = newline_pos + 1;
        }
        if cursor == self.buffer.len() {
            self.buffer.clear();
            if self.buffer.capacity() > STDIO_BUFFER_COMPACT_THRESHOLD {
                self.buffer.shrink_to_fit();
            }
            self.cursor = 0;
        } else if cursor >= STDIO_BUFFER_COMPACT_THRESHOLD && cursor >= self.buffer.len() / 2 {
            self.buffer.drain(..cursor);
            self.cursor = 0;
        } else {
            self.cursor = cursor;
        }
        lines
    }

    /// Flushes any trailing line without a newline at EOF.
    pub fn finish(&mut self) -> Option<String> {
        let trimmed = self.buffer[self.cursor..].trim();
        let out = (!trimmed.is_empty()).then(|| trimmed.to_owned());
        self.buffer.clear();
        if self.buffer.capacity() > STDIO_BUFFER_COMPACT_THRESHOLD {
            self.buffer.shrink_to_fit();
        }
        self.cursor = 0;
        out
    }

    pub fn build_http_request(&self, json_line: &str) -> Result<McpHttpRequest, BridgeError> {
        let parsed: Value = serde_json::from_str(json_line)
            .map_err(|err| BridgeError { message: format!("invalid JSON-RPC line: {err}") })?;
        let body = serde_json::to_vec(&parsed)
            .map_err(|err| BridgeError { message: format!("failed to encode request: {err}") })?;
        let origin_url = origin_from_endpoint(&self.endpoint);
        let mut req = McpHttpRequest::new(origin_url, body)
            .with_header("content-type", "application/json")
            .with_header("accept", "application/json, text/event-stream")
            .with_header("authorization", self.authorization.clone());
        if let Some(sid) = &self.session_id {
            req = req.with_header("mcp-session-id", sid.clone());
        }
        let version = self.protocol_version.as_deref().unwrap_or(MCP_PROTOCOL_LEGACY);
        req = req.with_header("mcp-protocol-version", version);
        Ok(req)
    }

    /// Processes an HTTP/SSE response, tracking session/protocol headers and returning
    /// stdio JSON-RPC lines to write plus any server-request replies to POST back.
    pub fn ingest_response(
        &mut self,
        content_type: Option<&str>,
        session_id_header: Option<&str>,
        body: &str,
    ) -> Result<(Vec<Value>, Vec<Value>), BridgeError> {
        if let Some(sid) = session_id_header.filter(|s| !s.is_empty()) {
            self.session_id = Some(sid.to_owned());
        }
        let is_sse = content_type
            .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/event-stream"));
        let raw_payloads = if is_sse {
            extract_sse_payloads(body)
        } else if body.trim().is_empty() {
            Vec::new()
        } else {
            vec![body.trim().to_owned()]
        };

        let mut messages = Vec::new();
        let mut server_replies = Vec::new();
        for raw in raw_payloads {
            let value: Value = serde_json::from_str(&raw)
                .map_err(|err| BridgeError { message: format!("invalid MCP payload: {err}") })?;
            if let Some(version) = extract_protocol_version(&value) {
                self.protocol_version = Some(version);
            }
            if is_server_request(&value) {
                server_replies.push(reply_to_server_request(&value));
            } else {
                messages.push(value);
            }
        }
        Ok((messages, server_replies))
    }

    pub fn format_output_line(message: &Value) -> Result<String, McpError> {
        let mut encoded = serde_json::to_string(message)?;
        encoded.push('\n');
        Ok(encoded)
    }
}

pub fn extract_sse_payloads(body: &str) -> Vec<String> {
    let mut payloads = Vec::new();
    let mut current = Vec::new();
    for line in body.lines() {
        let trimmed_cr = line.strip_suffix('\r').unwrap_or(line);
        if trimmed_cr.is_empty() {
            if !current.is_empty() {
                payloads.push(current.join("\n"));
                current.clear();
            }
            continue;
        }
        if let Some(data) = trimmed_cr.strip_prefix("data:") {
            current.push(data.strip_prefix(' ').unwrap_or(data));
        }
    }
    if !current.is_empty() {
        payloads.push(current.join("\n"));
    }
    payloads
}

fn origin_from_endpoint(endpoint: &str) -> String {
    let Some((scheme, rest)) = endpoint.split_once("://") else {
        return endpoint.to_owned();
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    format!("{scheme}://{}", &rest[..end])
}

fn extract_protocol_version(entry: &Value) -> Option<String> {
    entry
        .get("result")
        .and_then(|r| r.get("protocolVersion"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

fn is_server_request(entry: &Value) -> bool {
    entry.get("method").is_some_and(Value::is_string)
        && entry.get("id").is_some_and(|id| !id.is_null())
}

fn reply_to_server_request(entry: &Value) -> Value {
    let id = entry.get("id").cloned().unwrap_or(Value::Null);
    if entry.get("method").and_then(Value::as_str) == Some("ping") {
        json!({ "jsonrpc": "2.0", "id": id, "result": {} })
    } else {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": JSON_RPC_METHOD_NOT_FOUND, "message": "Method not found" }
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum McpAppRequestErrorReason {
    NotAnApp,
    SessionStopped,
    ProviderUnsupported,
    RequestFailed,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("MCP app request failed for thread {thread_id}: {reason:?}")]
pub struct McpAppRequestError {
    pub thread_id: String,
    pub reason: McpAppRequestErrorReason,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpAppTurnItemRecord {
    pub item_type: String,
    pub server: Option<String>,
    pub provider_thread_id: Option<String>,
    pub session_running: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpAppCallToolInput {
    pub thread_id: String,
    pub item_id: String,
    pub tool_name: String,
    pub arguments: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpAppCallToolResult {
    pub content: Value,
    pub is_error: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpAppToolInfoInput {
    pub thread_id: String,
    pub item_id: String,
    pub tool_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpAppToolInfo {
    pub name: String,
    pub title: Option<String>,
    pub read_only_hint: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpAppReadResourceInput {
    pub thread_id: String,
    pub item_id: String,
    pub uri: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpAppReadResourceResult {
    pub contents: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpAppUpdateModelContextInput {
    pub thread_id: String,
    pub item_id: String,
    pub context: Value,
}

pub trait McpAppBackend: Send + Sync {
    fn get_turn_item<'a>(
        &'a self,
        thread_id: &'a str,
        item_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<McpAppTurnItemRecord>, McpAppRequestError>>;

    fn call_tool<'a>(
        &'a self,
        provider_thread_id: &'a str,
        server: &'a str,
        tool_name: &'a str,
        arguments: Value,
    ) -> BoxFuture<'a, Result<McpAppCallToolResult, McpAppRequestError>>;

    fn tool_info<'a>(
        &'a self,
        provider_thread_id: &'a str,
        server: &'a str,
        tool_name: &'a str,
    ) -> BoxFuture<'a, Result<McpAppToolInfo, McpAppRequestError>>;

    fn read_resource<'a>(
        &'a self,
        provider_thread_id: &'a str,
        server: &'a str,
        uri: &'a str,
    ) -> BoxFuture<'a, Result<McpAppReadResourceResult, McpAppRequestError>>;

    fn update_model_context<'a>(
        &'a self,
        thread_id: &'a str,
        item_id: &'a str,
        context: Value,
    ) -> BoxFuture<'a, Result<(), McpAppRequestError>>;
}

pub struct McpAppRequests {
    backend: Arc<dyn McpAppBackend>,
}

impl McpAppRequests {
    pub fn new(backend: Arc<dyn McpAppBackend>) -> Self {
        Self { backend }
    }

    async fn resolve_app(
        &self,
        thread_id: &str,
        item_id: &str,
        require_running_session: bool,
    ) -> Result<(String, String), McpAppRequestError> {
        let item = self.backend.get_turn_item(thread_id, item_id).await?;
        let Some(item) = item else {
            return Err(McpAppRequestError {
                thread_id: thread_id.to_owned(),
                reason: McpAppRequestErrorReason::NotAnApp,
            });
        };
        if item.item_type != "dynamic_tool" {
            return Err(McpAppRequestError {
                thread_id: thread_id.to_owned(),
                reason: McpAppRequestErrorReason::NotAnApp,
            });
        }
        let (Some(provider_thread_id), Some(server)) = (item.provider_thread_id, item.server) else {
            return Err(McpAppRequestError {
                thread_id: thread_id.to_owned(),
                reason: McpAppRequestErrorReason::NotAnApp,
            });
        };
        if require_running_session && !item.session_running {
            return Err(McpAppRequestError {
                thread_id: thread_id.to_owned(),
                reason: McpAppRequestErrorReason::SessionStopped,
            });
        }
        Ok((provider_thread_id, server))
    }

    pub async fn call_tool(
        &self,
        input: McpAppCallToolInput,
    ) -> Result<McpAppCallToolResult, McpAppRequestError> {
        let (provider_thread_id, server) =
            self.resolve_app(&input.thread_id, &input.item_id, true).await?;
        self.backend
            .call_tool(&provider_thread_id, &server, &input.tool_name, input.arguments)
            .await
    }

    pub async fn tool_info(
        &self,
        input: McpAppToolInfoInput,
    ) -> Result<McpAppToolInfo, McpAppRequestError> {
        let (provider_thread_id, server) =
            self.resolve_app(&input.thread_id, &input.item_id, true).await?;
        self.backend
            .tool_info(&provider_thread_id, &server, &input.tool_name)
            .await
    }

    pub async fn read_resource(
        &self,
        input: McpAppReadResourceInput,
    ) -> Result<McpAppReadResourceResult, McpAppRequestError> {
        let (provider_thread_id, server) =
            self.resolve_app(&input.thread_id, &input.item_id, true).await?;
        self.backend
            .read_resource(&provider_thread_id, &server, &input.uri)
            .await
    }

    pub async fn update_model_context(
        &self,
        input: McpAppUpdateModelContextInput,
    ) -> Result<(), McpAppRequestError> {
        self.resolve_app(&input.thread_id, &input.item_id, false).await?;
        self.backend
            .update_model_context(&input.thread_id, &input.item_id, input.context)
            .await
    }
}
