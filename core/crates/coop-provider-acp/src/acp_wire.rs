//! Dual ACP v1/v2 JSON-RPC NDJSON framing, initialize negotiation, MCP bridge env, and permission policy
//! Zero I/O; v2 is detected by response `info` presence rather than `protocolVersion` alone

use std::collections::HashMap;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::error::AcpProviderError;
pub use crate::policy::{
    AcpPermissionDisposition, build_acp_mcp_bridge_env, build_permission_response,
    evaluate_permission_policy, is_acp_read_kind, normalize_acp_frame, prefers_http_mcp_transport,
};

pub const ACP_PROTOCOL_VERSION_V1: u32 = 1;
pub const ACP_PROTOCOL_VERSION_V2: u32 = 2;
pub const ACP_MAX_LINE_BYTES: usize = 64 * 1024 * 1024;
pub const ACP_RAW_NOTIFICATION_LIMIT: usize = 32;
pub const ACP_RAW_NOTIFICATION_MAX_BYTES: usize = 16 * 1024 * 1024;

pub const COOP_CODE_ACP_MCP_ENDPOINT_ENV: &str = "COOP_CODE_ACP_MCP_ENDPOINT";
pub const COOP_CODE_ACP_MCP_AUTHORIZATION_ENV: &str = "COOP_CODE_ACP_MCP_AUTHORIZATION";
pub const COOP_CODE_ACP_MCP_NODE_ENV: &str = "COOP_CODE_ACP_MCP_NODE";
pub const COOP_CODE_ACP_MCP_ENTRYPOINT_ENV: &str = "COOP_CODE_ACP_MCP_ENTRYPOINT";
pub const COOP_CODE_THREAD_ID_ENV: &str = "COOP_CODE_THREAD_ID";
pub const ELECTRON_RUN_AS_NODE_ENV: &str = "ELECTRON_RUN_AS_NODE";

pub mod methods {
    pub const INITIALIZE: &str = "initialize";
    pub const AUTHENTICATE: &str = "authenticate";
    pub const AUTH_LOGIN: &str = "auth/login";
    pub const LOGOUT: &str = "logout";
    pub const AUTH_LOGOUT: &str = "auth/logout";
    pub const SESSION_NEW: &str = "session/new";
    pub const SESSION_LOAD: &str = "session/load";
    pub const SESSION_RESUME: &str = "session/resume";
    pub const SESSION_FORK: &str = "session/fork";
    pub const SESSION_DELETE: &str = "session/delete";
    pub const SESSION_SET_MODEL: &str = "session/set_model";
    pub const SESSION_SET_MODE: &str = "session/set_mode";
    pub const SESSION_SET_CONFIG_OPTION: &str = "session/set_config_option";
    pub const SESSION_PROMPT: &str = "session/prompt";
    pub const SESSION_CANCEL: &str = "session/cancel";
    pub const SESSION_UPDATE: &str = "session/update";
    pub const SESSION_REQUEST_PERMISSION: &str = "session/request_permission";
    pub const SESSION_REQUEST_USER_INPUT: &str = "session/request_user_input";
    pub const ELICITATION_CREATE: &str = "elicitation/create";
}

/// Form handling is a capability of our interactive client, independent of the
/// registry preset. Auth and probes negotiate separately.
pub fn build_turn_initialize_request(info: &AcpClientInfo) -> Value {
    build_negotiating_initialize_request(info, Some(&json!({"elicitation":{"form":{}}})), None)
}

/// A delegated agent can share the parent's session id. The context may
/// accompany a request, its tool call, or the nested session update.
pub fn is_root_frame(frame: &Value) -> bool {
    let params = frame.get("params").unwrap_or(frame);
    [frame, params, &params["update"], &params["toolCall"]].iter().all(|v| {
        v["_meta"]["cognition.ai/subagent_context"]["parentAgentId"].is_null()
            && v["_meta"]["parentAgentId"].is_null()
            && v["parentAgentId"].is_null()
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientRequest {
    Permission,
    UserInput,
    Elicitation,
    GrokQuestion,
    GrokExitPlan,
}

impl ClientRequest {
    pub fn classify(driver: &str, method: &str) -> Option<Self> {
        match method {
            methods::SESSION_REQUEST_PERMISSION => Some(Self::Permission),
            methods::SESSION_REQUEST_USER_INPUT | "session/requestUserInput" => Some(Self::UserInput),
            methods::ELICITATION_CREATE
            | "session/elicitation"
            | "session/elicitation/create"
            | "session/request_elicitation"
            | "session/requestElicitation" => Some(Self::Elicitation),
            m if driver == crate::GROK_DRIVER_KIND && crate::XAI_ASK_USER_QUESTION_METHODS.contains(&m) => {
                Some(Self::GrokQuestion)
            }
            m if driver == crate::GROK_DRIVER_KIND && crate::XAI_EXIT_PLAN_MODE_METHODS.contains(&m) => {
                Some(Self::GrokExitPlan)
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AcpProtocolGeneration {
    V1,
    V2,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpClientInfo {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpNameValue {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AcpMcpServerConfig {
    Http {
        #[serde(rename = "type")]
        transport_type: String,
        name: String,
        url: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        headers: Vec<AcpNameValue>,
    },
    Stdio {
        #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
        transport_type: Option<String>,
        name: String,
        command: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        env: Vec<AcpNameValue>,
        #[serde(rename = "_meta", default, skip_serializing_if = "Option::is_none")]
        meta: Option<Value>,
    },
}

impl AcpMcpServerConfig {
    pub fn stdio(name: impl Into<String>, command: impl Into<String>, args: Vec<String>, env: Vec<AcpNameValue>) -> Self {
        Self::Stdio {
            transport_type: None,
            name: name.into(),
            command: command.into(),
            args,
            env,
            meta: None,
        }
    }

    /// Injects `type: "stdio"` when targeting ACP v2 sessions.
    pub fn to_wire_json(&self, generation: AcpProtocolGeneration) -> Value {
        match (self, generation) {
            (
                Self::Stdio { transport_type, name, command, args, env, meta },
                AcpProtocolGeneration::V2,
            ) => {
                let mut map = Map::new();
                map.insert("type".to_owned(), json!(transport_type.as_deref().unwrap_or("stdio")));
                map.insert("name".to_owned(), json!(name));
                map.insert("command".to_owned(), json!(command));
                if !args.is_empty() {
                    map.insert("args".to_owned(), json!(args));
                }
                if !env.is_empty() {
                    map.insert("env".to_owned(), json!(env));
                }
                if let Some(m) = meta {
                    map.insert("_meta".to_owned(), m.clone());
                }
                Value::Object(map)
            }
            _ => serde_json::to_value(self).unwrap_or(Value::Null),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NegotiatedInitialize {
    pub generation: AcpProtocolGeneration,
    pub protocol_version: u32,
    pub agent_info: Option<Value>,
    pub agent_capabilities: Option<Value>,
    pub auth_methods: Vec<Value>,
    pub meta: Option<Value>,
}

impl NegotiatedInitialize {
    pub fn supports_session_delete(&self) -> bool {
        self.agent_capabilities
            .as_ref()
            .and_then(|c| c.get("sessionCapabilities"))
            .and_then(|s| s.get("delete"))
            .is_some_and(|v| !v.is_null())
    }
}

/// Builds a dual v1/v2 negotiating `initialize` request.
pub fn build_negotiating_initialize_request(
    client_info: &AcpClientInfo,
    client_capabilities: Option<&Value>,
    meta: Option<&Value>,
) -> Value {
    let caps = client_capabilities.cloned().unwrap_or_else(|| json!({}));
    let mut v2_caps = Map::new();
    if caps.pointer("/auth/terminal").and_then(Value::as_bool) == Some(true) {
        v2_caps.insert("auth".to_owned(), json!({ "terminal": {} }));
    }
    if let Some(elicit) = caps.get("elicitation").filter(|v| !v.is_null()) {
        v2_caps.insert("elicitation".to_owned(), elicit.clone());
    }
    if let Some(m) = caps.get("_meta") {
        v2_caps.insert("_meta".to_owned(), m.clone());
    }

    let mut req = Map::new();
    req.insert("protocolVersion".to_owned(), json!(ACP_PROTOCOL_VERSION_V2));
    req.insert("info".to_owned(), serde_json::to_value(client_info).unwrap_or_else(|_| json!({})));
    req.insert("capabilities".to_owned(), Value::Object(v2_caps));
    req.insert("clientInfo".to_owned(), serde_json::to_value(client_info).unwrap_or_else(|_| json!({})));
    req.insert("clientCapabilities".to_owned(), caps);
    if let Some(m) = meta {
        req.insert("_meta".to_owned(), m.clone());
    }
    Value::Object(req)
}

/// Detects ACP v2 strictly by response `info` presence rather than `protocolVersion` alone,
/// handling agents like Antigravity that report `protocolVersion: 2` with the v1 response shape.
pub fn negotiate_initialize_response(response: &Value) -> Result<NegotiatedInitialize, AcpProviderError> {
    let obj = response.as_object().ok_or_else(|| AcpProviderError::MalformedFrame {
        reason: "initialize response must be a JSON object".to_owned(),
    })?;
    let protocol_version = obj
        .get("protocolVersion")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(ACP_PROTOCOL_VERSION_V1);

    let is_v2 = obj.contains_key("info");
    let generation = if is_v2 {
        AcpProtocolGeneration::V2
    } else {
        AcpProtocolGeneration::V1
    };

    let (agent_info, agent_capabilities) = if is_v2 {
        (obj.get("info").cloned(), obj.get("capabilities").cloned())
    } else {
        (obj.get("agentInfo").cloned(), obj.get("agentCapabilities").cloned())
    };
    let auth_methods = obj
        .get("authMethods")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    Ok(NegotiatedInitialize {
        generation,
        protocol_version,
        agent_info,
        agent_capabilities,
        auth_methods,
        meta: obj.get("_meta").cloned(),
    })
}

#[derive(Debug, Clone, PartialEq)]
pub enum AcpJsonRpcFrame {
    Request { id: Value, method: String, params: Value },
    Notification { method: String, params: Value },
    Response { id: Value, result: Value },
    ErrorResponse { id: Value, code: i64, message: String, data: Option<Value> },
}

pub fn build_jsonrpc_request(id: impl Into<Value>, method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id.into(), "method": method, "params": params })
}

pub fn build_jsonrpc_notification(method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "method": method, "params": params })
}

pub fn build_jsonrpc_response(id: impl Into<Value>, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id.into(), "result": result })
}

pub fn build_jsonrpc_error(id: impl Into<Value>, code: i64, message: &str, data: Option<Value>) -> Value {
    let mut err = Map::new();
    err.insert("code".to_owned(), json!(code));
    err.insert("message".to_owned(), json!(message));
    if let Some(d) = data {
        err.insert("data".to_owned(), d);
    }
    json!({ "jsonrpc": "2.0", "id": id.into(), "error": Value::Object(err) })
}

/// Parses a single JSON-RPC 2.0 NDJSON line, enforcing the 64 MiB line limit.
pub fn parse_jsonrpc_frame(line: &str) -> Result<AcpJsonRpcFrame, AcpProviderError> {
    if line.len() > ACP_MAX_LINE_BYTES {
        return Err(AcpProviderError::MalformedFrame {
            reason: format!("frame exceeds max line size of {ACP_MAX_LINE_BYTES} bytes"),
        });
    }
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Err(AcpProviderError::MalformedFrame {
            reason: "empty JSON-RPC line".to_owned(),
        });
    }
    let value: Value = serde_json::from_str(trimmed).map_err(|e| AcpProviderError::MalformedFrame {
        reason: e.to_string(),
    })?;
    let obj = value.as_object().ok_or_else(|| AcpProviderError::MalformedFrame {
        reason: "JSON-RPC frame must be an object".to_owned(),
    })?;

    let id = obj.get("id").cloned();
    if let Some(method) = obj.get("method").and_then(Value::as_str) {
        let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));
        return Ok(match id {
            Some(req_id) => AcpJsonRpcFrame::Request { id: req_id, method: method.to_owned(), params },
            None => AcpJsonRpcFrame::Notification { method: method.to_owned(), params },
        });
    }
    let resp_id = id.ok_or_else(|| AcpProviderError::MalformedFrame {
        reason: "JSON-RPC response missing `id` field".to_owned(),
    })?;
    if let Some(err) = obj.get("error").and_then(Value::as_object) {
        let code = err.get("code").and_then(Value::as_i64).unwrap_or(-32603);
        let message = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown JSON-RPC error")
            .to_owned();
        return Ok(AcpJsonRpcFrame::ErrorResponse {
            id: resp_id,
            code,
            message,
            data: err.get("data").cloned(),
        });
    }
    let result = obj.get("result").cloned().unwrap_or(Value::Null);
    Ok(AcpJsonRpcFrame::Response { id: resp_id, result })
}

pub fn build_auth_request_method(generation: AcpProtocolGeneration) -> &'static str {
    match generation {
        AcpProtocolGeneration::V1 => methods::AUTHENTICATE,
        AcpProtocolGeneration::V2 => methods::AUTH_LOGIN,
    }
}

pub fn build_session_new_request(
    generation: AcpProtocolGeneration,
    cwd: &str,
    mcp_servers: &[AcpMcpServerConfig],
    meta: Option<&Value>,
) -> (&'static str, Value) {
    let servers: Vec<Value> = mcp_servers.iter().map(|s| s.to_wire_json(generation)).collect();
    let mut params = Map::new();
    params.insert("cwd".to_owned(), json!(cwd));
    params.insert("mcpServers".to_owned(), Value::Array(servers));
    if let Some(m) = meta {
        params.insert("_meta".to_owned(), m.clone());
    }
    (methods::SESSION_NEW, Value::Object(params))
}

/// Maps v1 `session/load` <-> v2 `session/resume` with `replayFrom: { type: "start" }`.
pub fn build_session_load_or_resume_request(
    generation: AcpProtocolGeneration,
    session_id: &str,
    cwd: &str,
    mcp_servers: &[AcpMcpServerConfig],
    replay_from: Option<&Value>,
    load_replay: bool,
) -> (&'static str, Value) {
    let servers: Vec<Value> = mcp_servers.iter().map(|s| s.to_wire_json(generation)).collect();
    let mut params = Map::new();
    params.insert("sessionId".to_owned(), json!(session_id));
    params.insert("cwd".to_owned(), json!(cwd));
    if !servers.is_empty() {
        params.insert("mcpServers".to_owned(), Value::Array(servers));
    }
    match generation {
        AcpProtocolGeneration::V1 => {
            let method = if load_replay { methods::SESSION_LOAD } else { methods::SESSION_RESUME };
            (method, Value::Object(params))
        }
        AcpProtocolGeneration::V2 => {
            if let Some(cursor) = replay_from {
                params.insert("replayFrom".to_owned(), cursor.clone());
            } else if load_replay {
                params.insert("replayFrom".to_owned(), json!({ "type": "start" }));
            }
            (methods::SESSION_RESUME, Value::Object(params))
        }
    }
}

pub fn build_session_fork_request(
    generation: AcpProtocolGeneration,
    session_id: &str,
    cwd: &str,
    mcp_servers: &[AcpMcpServerConfig],
    meta: Option<&Value>,
) -> (&'static str, Value) {
    let servers: Vec<Value> = mcp_servers.iter().map(|s| s.to_wire_json(generation)).collect();
    let mut params = Map::new();
    params.insert("sessionId".to_owned(), json!(session_id));
    params.insert("cwd".to_owned(), json!(cwd));
    if !servers.is_empty() {
        params.insert("mcpServers".to_owned(), Value::Array(servers));
    }
    if let Some(m) = meta {
        params.insert("_meta".to_owned(), m.clone());
    }
    (methods::SESSION_FORK, Value::Object(params))
}

pub fn build_session_set_model_request(
    generation: AcpProtocolGeneration,
    session_id: &str,
    model_id: &str,
) -> (&'static str, Value) {
    match generation {
        AcpProtocolGeneration::V1 => (
            methods::SESSION_SET_MODEL,
            json!({ "sessionId": session_id, "modelId": model_id }),
        ),
        AcpProtocolGeneration::V2 => (
            methods::SESSION_SET_CONFIG_OPTION,
            json!({ "sessionId": session_id, "configId": "model", "value": model_id }),
        ),
    }
}

pub fn build_session_set_mode_request(
    generation: AcpProtocolGeneration,
    session_id: &str,
    mode_id: &str,
) -> (&'static str, Value) {
    match generation {
        AcpProtocolGeneration::V1 => (
            methods::SESSION_SET_MODE,
            json!({ "sessionId": session_id, "modeId": mode_id }),
        ),
        AcpProtocolGeneration::V2 => (
            methods::SESSION_SET_CONFIG_OPTION,
            json!({ "sessionId": session_id, "configId": "mode", "value": mode_id }),
        ),
    }
}

pub fn build_session_set_config_option_request(
    session_id: &str,
    config_id: &str,
    value: &str,
) -> (&'static str, Value) {
    (
        methods::SESSION_SET_CONFIG_OPTION,
        json!({ "sessionId": session_id, "configId": config_id, "value": value }),
    )
}

pub fn build_session_prompt_request(
    session_id: &str,
    prompt_blocks: Vec<Value>,
    meta: Option<&Value>,
) -> (&'static str, Value) {
    let mut params = Map::new();
    params.insert("sessionId".to_owned(), json!(session_id));
    params.insert("prompt".to_owned(), Value::Array(prompt_blocks));
    if let Some(m) = meta {
        params.insert("_meta".to_owned(), m.clone());
    }
    (methods::SESSION_PROMPT, Value::Object(params))
}

pub fn build_session_cancel_notification(session_id: &str) -> Value {
    build_jsonrpc_notification(methods::SESSION_CANCEL, json!({ "sessionId": session_id }))
}

/// Tracks active prompts for ACP v1 RPC `stopReason` vs v2 `state_update: idle` settlement.
#[derive(Debug, Default)]
pub struct AcpPromptCompletionTracker {
    active_sessions: Mutex<HashMap<String, Option<String>>>,
}

impl AcpPromptCompletionTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn begin_prompt(&self, session_id: &str) -> Result<(), AcpProviderError> {
        let mut guard = self.active_sessions.lock();
        if guard.contains_key(session_id) {
            return Err(AcpProviderError::ActivePromptConflict {
                session_id: session_id.to_owned(),
            });
        }
        guard.insert(session_id.to_owned(), None);
        Ok(())
    }

    pub fn has_active_prompt(&self, session_id: &str) -> bool {
        self.active_sessions.lock().contains_key(session_id)
    }

    /// Completes a v1 prompt directly from RPC response `stopReason`.
    pub fn complete_v1_rpc(&self, session_id: &str, response: &Value) -> Option<String> {
        let mut guard = self.active_sessions.lock();
        guard.remove(session_id)?;
        Some(
            response
                .get("stopReason")
                .and_then(Value::as_str)
                .unwrap_or("end_turn")
                .to_owned(),
        )
    }

    /// Completes a v2 prompt when `session/update` reports `state_update` with `state: "idle"`.
    pub fn observe_v2_update(&self, notification_params: &Value) -> Option<(String, String)> {
        if !is_root_frame(notification_params) {
            return None;
        }
        let session_id = notification_params.get("sessionId").and_then(Value::as_str)?;
        let update = notification_params.get("update")?;
        if update.get("sessionUpdate").and_then(Value::as_str) != Some("state_update") {
            return None;
        }
        if update.get("state").and_then(Value::as_str) != Some("idle") {
            return None;
        }
        let mut guard = self.active_sessions.lock();
        guard.remove(session_id)?;
        let stop_reason = update
            .get("stopReason")
            .and_then(Value::as_str)
            .unwrap_or("end_turn")
            .to_owned();
        Some((session_id.to_owned(), stop_reason))
    }

    pub fn release_session(&self, session_id: &str) -> bool {
        self.active_sessions.lock().remove(session_id).is_some()
    }
}


