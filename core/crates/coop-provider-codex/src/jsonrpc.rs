//! @layer L2
//! @purpose Shared-instance NDJSON JSON-RPC router, launch args, and single-flight initialize gate
//! @invariants Numeric outbound IDs start at 1; inbound accepts number or string IDs; 128 MiB line cap; 100 consecutive stray lines tolerated
//! @public-surface codex_app_server_args, JsonRpcId, JsonRpcError, InboundFrame, JsonRpcRouter, InitializeState, InitializeAction, InitializeGate

use std::collections::HashMap;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::CodexProviderError;

pub const MAX_INCOMING_MESSAGE_BYTES: usize = 128 * 1024 * 1024;
pub const MAX_CONSECUTIVE_STRAY_LINES: usize = 100;
pub const CODEX_INITIALIZE_TIMEOUT: Duration = Duration::from_secs(30);
pub const CODEX_OPT_OUT_NOTIFICATIONS: &[&str] = &["turn/diff/updated"];
pub const CODEX_CLIENT_INFO_NAME: &str = "coop_code";
pub const JSONRPC_INVALID_REQUEST_CODE: i64 = -32600;
pub const ALREADY_INITIALIZED_MESSAGE: &str = "Already initialized";

/// Builds `codex app-server -c thread_unload_delay_secs=0` followed by user launch args.
pub fn codex_app_server_args(user_args: &[String]) -> Vec<String> {
    let mut args = Vec::with_capacity(4 + user_args.len());
    args.push(String::from("app-server"));
    args.push(String::from("-c"));
    args.push(String::from("thread_unload_delay_secs=0"));
    args.extend(user_args.iter().cloned());
    args
}

/// JSON-RPC identifier supporting outbound numeric IDs and inbound numeric or string IDs.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum JsonRpcId {
    Number(i64),
    String(String),
}

impl JsonRpcId {
    pub fn key(&self) -> String {
        match self {
            Self::Number(n) => n.to_string(),
            Self::String(s) => s.clone(),
        }
    }

    pub fn from_value(value: &Value) -> Option<Self> {
        match value {
            Value::Number(n) => n.as_i64().map(Self::Number),
            Value::String(s) if !s.is_empty() => Some(Self::String(s.clone())),
            _ => None,
        }
    }
}

/// Wire-level JSON-RPC error object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// Classified inbound JSON-RPC frame preserving unknown fields in `extra`.
#[derive(Debug, Clone, PartialEq)]
pub enum InboundFrame {
    Request {
        id: JsonRpcId,
        method: String,
        params: Option<Value>,
        extra: Map<String, Value>,
    },
    Notification {
        method: String,
        params: Option<Value>,
        extra: Map<String, Value>,
    },
    Response {
        id: JsonRpcId,
        method: Option<String>,
        result: Option<Value>,
        error: Option<JsonRpcError>,
        extra: Map<String, Value>,
    },
}

/// Shared-instance NDJSON multiplex router with stray-line tolerance and byte cap.
#[derive(Debug)]
pub struct JsonRpcRouter {
    max_line_bytes: usize,
    next_id: Mutex<i64>,
    pending: Mutex<HashMap<String, String>>,
    consecutive_stray_lines: Mutex<usize>,
}

impl Default for JsonRpcRouter {
    fn default() -> Self {
        Self::new(MAX_INCOMING_MESSAGE_BYTES)
    }
}

impl JsonRpcRouter {
    pub fn new(max_line_bytes: usize) -> Self {
        Self {
            max_line_bytes,
            next_id: Mutex::new(1),
            pending: Mutex::new(HashMap::new()),
            consecutive_stray_lines: Mutex::new(0),
        }
    }

    pub fn next_id(&self) -> JsonRpcId {
        let mut guard = self.next_id.lock();
        let id = *guard;
        *guard = guard.saturating_add(1);
        JsonRpcId::Number(id)
    }

    pub fn pending_count(&self) -> usize {
        self.pending.lock().len()
    }

    pub fn consecutive_stray_lines(&self) -> usize {
        *self.consecutive_stray_lines.lock()
    }

    pub fn encode_request(
        &self,
        method: &str,
        params: Option<Value>,
    ) -> Result<(JsonRpcId, String), CodexProviderError> {
        let id = self.next_id();
        self.pending.lock().insert(id.key(), method.to_owned());
        let mut obj = Map::new();
        obj.insert(String::from("id"), serde_json::to_value(&id)?);
        obj.insert(String::from("method"), Value::String(method.to_owned()));
        if let Some(p) = params {
            obj.insert(String::from("params"), p);
        }
        let line = serde_json::to_string(&Value::Object(obj))?;
        Ok((id, line))
    }

    pub fn encode_notification(
        &self,
        method: &str,
        params: Option<Value>,
    ) -> Result<String, CodexProviderError> {
        let mut obj = Map::new();
        obj.insert(String::from("method"), Value::String(method.to_owned()));
        if let Some(p) = params {
            obj.insert(String::from("params"), p);
        }
        Ok(serde_json::to_string(&Value::Object(obj))?)
    }

    pub fn encode_response(
        &self,
        id: &JsonRpcId,
        result: Value,
    ) -> Result<String, CodexProviderError> {
        let mut obj = Map::new();
        obj.insert(String::from("id"), serde_json::to_value(id)?);
        obj.insert(String::from("result"), result);
        Ok(serde_json::to_string(&Value::Object(obj))?)
    }

    pub fn encode_error_response(
        &self,
        id: &JsonRpcId,
        error: &JsonRpcError,
    ) -> Result<String, CodexProviderError> {
        let mut obj = Map::new();
        obj.insert(String::from("id"), serde_json::to_value(id)?);
        obj.insert(String::from("error"), serde_json::to_value(error)?);
        Ok(serde_json::to_string(&Value::Object(obj))?)
    }

    pub fn cancel_pending(&self, id: &JsonRpcId) -> Option<String> {
        self.pending.lock().remove(&id.key())
    }

    /// Parses one NDJSON line (without trailing LF), enforcing byte cap and 100-line noise budget.
    pub fn ingest_line(&self, raw_line: &str) -> Result<Option<InboundFrame>, CodexProviderError> {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.len() > self.max_line_bytes {
            return Err(CodexProviderError::FrameTooLarge {
                limit: self.max_line_bytes,
                actual: line.len(),
            });
        }
        if line.trim().is_empty() {
            return Ok(None);
        }
        let parsed: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => return self.record_stray_line(),
        };
        let Some(mut map) = parsed.as_object().cloned() else {
            return self.record_stray_line();
        };

        let frame = self.classify_object(&mut map);
        match frame {
            Some(parsed_frame) => {
                *self.consecutive_stray_lines.lock() = 0;
                Ok(Some(parsed_frame))
            }
            None => self.record_stray_line(),
        }
    }

    fn record_stray_line(&self) -> Result<Option<InboundFrame>, CodexProviderError> {
        let mut count = self.consecutive_stray_lines.lock();
        *count = count.saturating_add(1);
        if *count > MAX_CONSECUTIVE_STRAY_LINES {
            return Err(CodexProviderError::StrayLineLimitExceeded {
                limit: MAX_CONSECUTIVE_STRAY_LINES,
            });
        }
        Ok(None)
    }

    fn classify_object(&self, map: &mut Map<String, Value>) -> Option<InboundFrame> {
        let has_id = map.contains_key("id");
        let method = map.get("method").and_then(Value::as_str).map(str::to_owned);
        if let Some(method_name) = method {
            let params = map.remove("params");
            map.remove("method");
            if has_id {
                let id_val = map.remove("id")?;
                let id = JsonRpcId::from_value(&id_val)?;
                return Some(InboundFrame::Request {
                    id,
                    method: method_name,
                    params,
                    extra: std::mem::take(map),
                });
            }
            return Some(InboundFrame::Notification {
                method: method_name,
                params,
                extra: std::mem::take(map),
            });
        }

        if has_id && (map.contains_key("result") || map.contains_key("error")) {
            let id_val = map.remove("id")?;
            let id = JsonRpcId::from_value(&id_val)?;
            let matched_method = self.pending.lock().remove(&id.key());
            let result = map.remove("result");
            let error = match map.remove("error") {
                Some(v) => Some(serde_json::from_value::<JsonRpcError>(v).ok()?),
                None => None,
            };
            return Some(InboundFrame::Response {
                id,
                method: matched_method,
                result,
                error,
                extra: std::mem::take(map),
            });
        }
        None
    }
}

/// Lifecycle state of the single-flight Codex `initialize` -> `initialized` handshake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InitializeState {
    Idle,
    InFlight {
        request_id: JsonRpcId,
        started_at: Instant,
    },
    Initialized {
        user_agent: Option<String>,
    },
    TimedOut,
}

/// Action emitted by [`InitializeGate`] so callers drive transport I/O cleanly.
#[derive(Debug, Clone, PartialEq)]
pub enum InitializeAction {
    SendRequest { id: JsonRpcId, line: String },
    AlreadyInitialized,
    InFlight,
    TimedOut,
}

/// Single-flight initialize handshake gate enforcing 30s timeout and `-32600` recovery.
#[derive(Debug)]
pub struct InitializeGate {
    timeout: Duration,
    state: Mutex<InitializeState>,
}

impl Default for InitializeGate {
    fn default() -> Self {
        Self::new(CODEX_INITIALIZE_TIMEOUT)
    }
}

impl InitializeGate {
    pub fn new(timeout: Duration) -> Self {
        Self {
            timeout,
            state: Mutex::new(InitializeState::Idle),
        }
    }

    pub fn state(&self) -> InitializeState {
        self.state.lock().clone()
    }

    pub fn build_initialize_params(
        client_name: &str,
        client_title: &str,
        client_version: &str,
    ) -> Value {
        serde_json::json!({
            "clientInfo": {
                "name": client_name,
                "title": client_title,
                "version": client_version,
            },
            "capabilities": {
                "experimentalApi": true,
                "optOutNotificationMethods": CODEX_OPT_OUT_NOTIFICATIONS,
            }
        })
    }

    pub fn begin(
        &self,
        router: &JsonRpcRouter,
        params: Value,
        now: Instant,
    ) -> Result<InitializeAction, CodexProviderError> {
        let mut guard = self.state.lock();
        match &*guard {
            InitializeState::Initialized { .. } => return Ok(InitializeAction::AlreadyInitialized),
            InitializeState::TimedOut => return Ok(InitializeAction::TimedOut),
            InitializeState::InFlight { started_at, .. } => {
                if now.saturating_duration_since(*started_at) >= self.timeout {
                    *guard = InitializeState::TimedOut;
                    return Ok(InitializeAction::TimedOut);
                }
                return Ok(InitializeAction::InFlight);
            }
            InitializeState::Idle => {}
        }
        let (id, line) = router.encode_request("initialize", Some(params))?;
        *guard = InitializeState::InFlight {
            request_id: id.clone(),
            started_at: now,
        };
        Ok(InitializeAction::SendRequest { id, line })
    }

    pub fn check_timeout(&self, now: Instant) -> Result<(), CodexProviderError> {
        let mut guard = self.state.lock();
        if let InitializeState::InFlight { started_at, .. } = &*guard
            && now.saturating_duration_since(*started_at) >= self.timeout
        {
            *guard = InitializeState::TimedOut;
            return Err(CodexProviderError::InitializeTimeout {
                secs: self.timeout.as_secs(),
            });
        }
        if matches!(&*guard, InitializeState::TimedOut) {
            return Err(CodexProviderError::InitializeTimeout {
                secs: self.timeout.as_secs(),
            });
        }
        Ok(())
    }

    /// Completes the handshake and returns the `initialized` notification NDJSON line (no params).
    pub fn handle_response(
        &self,
        router: &JsonRpcRouter,
        result: Result<&Value, &JsonRpcError>,
    ) -> Result<String, CodexProviderError> {
        let mut guard = self.state.lock();
        if matches!(&*guard, InitializeState::TimedOut) {
            return Err(CodexProviderError::InitializeTimeout {
                secs: self.timeout.as_secs(),
            });
        }
        let user_agent = match result {
            Ok(val) => val
                .get("userAgent")
                .and_then(Value::as_str)
                .map(str::to_owned),
            Err(err)
                if err.code == JSONRPC_INVALID_REQUEST_CODE
                    && err.message == ALREADY_INITIALIZED_MESSAGE =>
            {
                None
            }
            Err(err) => {
                *guard = InitializeState::Idle;
                return Err(CodexProviderError::RpcError {
                    code: err.code,
                    message: err.message.clone(),
                    data: err.data.clone(),
                });
            }
        };
        let notification = router.encode_notification("initialized", None)?;
        *guard = InitializeState::Initialized { user_agent };
        Ok(notification)
    }
}
