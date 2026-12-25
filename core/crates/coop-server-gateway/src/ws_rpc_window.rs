//! @layer L3
//! @purpose WS RPC 219-method permission checks, `withRecordIdTable` transforms, `withOutputWindow` ACK flow control, and default dispatcher
//! @invariants Enforces `CLIENT_GUARDED_RPC_SCOPES` & `paired_phone_rpc_scope`, 8-chunk / 64 KiB terminal byte cap, and rejects `mcp-client` on `/ws`
//! @public-surface ORCHESTRATION_PROTOCOL_VERSION, WS_OUTPUT_WINDOW_MAX_CHUNKS, TERMINAL_OUTPUT_WINDOW_MAX_BYTES, OutputWindowState, WsRpcOutcome, WsRpcDispatcher, DefaultWsRpcDispatcher, is_known_ws_method, check_rpc_permission, apply_record_id_table

use std::collections::VecDeque;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;

use coop_contracts::generated::ws_methods::{ALL_WS_METHODS, paired_phone_rpc_scope};
use coop_contracts::{EffectExit, encode_with_id_table};
use serde_json::{Value, json};

use crate::GatewayError;
use crate::auth::AuthenticatedSession;

pub const ORCHESTRATION_PROTOCOL_VERSION: u32 = 2;
pub const WS_OUTPUT_WINDOW_MAX_CHUNKS: usize = 8;
pub const TERMINAL_OUTPUT_WINDOW_MAX_BYTES: usize = 64 * 1024;
pub const MAX_ACTIVE_STREAMS_PER_SOCKET: usize = 64;
pub const MAX_PENDING_STREAM_BYTES: usize = 8 * 1024 * 1024;

pub fn is_known_ws_method(method: &str) -> bool {
    ALL_WS_METHODS.binary_search(&method).is_ok()
}

struct ByteCounter(usize);

impl io::Write for ByteCounter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 = self.0.saturating_add(buf.len());
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn json_encoded_len(value: &impl serde::Serialize) -> usize {
    let mut counter = ByteCounter(0);
    serde_json::to_writer(&mut counter, value).map_or(0, |()| counter.0)
}

/// Checks 219-method WS RPC scopes, `paired_phone_rpc_scope`, and mobile-denied rules.
pub fn check_rpc_permission(
    method: &str,
    session: &AuthenticatedSession,
) -> Result<(), GatewayError> {
    if session.is_mcp_client {
        return Err(GatewayError::Forbidden {
            reason: String::from("mcp-client tokens are forbidden on /ws"),
        });
    }
    if !is_known_ws_method(method) {
        return Err(GatewayError::UnknownMethod {
            method: method.to_owned(),
        });
    }
    if session.is_mobile_access && crate::rpc_permissions::is_mobile_denied_method(method) {
        return Err(GatewayError::Forbidden {
            reason: format!("method `{method}` is unavailable to mobile sessions"),
        });
    }
    let required_scope = if session.is_mobile_access {
        paired_phone_rpc_scope(method)
            .or_else(|| crate::rpc_permissions::static_required_scope(method))
    } else {
        crate::rpc_permissions::static_required_scope(method)
    };
    if let Some(scope) = required_scope
        && !session.has_scope(scope)
    {
        return Err(GatewayError::Forbidden {
            reason: format!("method `{method}` requires scope `{scope}`"),
        });
    }
    if method == "server.deleteThreadWithScratchFolder" && !session.has_scope("orchestration:operate") {
        return Err(GatewayError::Forbidden {
            reason: String::from("method `server.deleteThreadWithScratchFolder` requires scope `orchestration:operate`"),
        });
    }
    Ok(())
}

pub(crate) fn apply_record_id_table_owned(value: Value) -> Value {
    let needs_table = value.as_object().is_some_and(|obj| {
        obj.get("idTable").and_then(Value::as_bool) == Some(true)
            || obj.get("projection").and_then(Value::as_object).is_some_and(|p| p.get("idTable").and_then(Value::as_bool) == Some(true))
            || obj.get("snapshot").and_then(Value::as_object).is_some_and(|s| s.get("idTable").and_then(Value::as_bool) == Some(true))
    });
    if needs_table { apply_record_id_table(&value) } else { value }
}

fn encode_nested_container(
    obj: &serde_json::Map<String, Value>,
    value: &Value,
    container_key: &str,
) -> Value {
    if let Some(inner) = obj.get(container_key).and_then(Value::as_object)
        && inner.get("idTable").and_then(Value::as_bool) == Some(true)
    {
        let mut cloned = obj.clone();
        cloned.insert(String::from("idTable"), Value::Bool(true));
        if let Some(Value::Object(inner_mut)) = cloned.get_mut(container_key) {
            inner_mut.remove("idTable");
        }
        return encode_with_id_table(&Value::Object(cloned), Some(container_key));
    }
    encode_with_id_table(value, Some(container_key))
}

/// Applies `withRecordIdTable` to `BoundedSnapshot`, `HistoryPage`, and `ThreadStreamItem[snapshot]`.
pub fn apply_record_id_table(value: &Value) -> Value {
    let Some(obj) = value.as_object() else {
        return value.clone();
    };
    let is_stream_snapshot = matches!(
        obj.get("kind").and_then(Value::as_str),
        Some("snapshot" | "bounded-snapshot")
    );
    if (is_stream_snapshot || obj.get("kind").is_none())
        && obj.get("projection").is_some_and(Value::is_object)
    {
        return encode_nested_container(obj, value, "projection");
    }
    if obj.get("type").and_then(Value::as_str) == Some("snapshot")
        && obj.get("snapshot").is_some_and(Value::is_object)
    {
        return encode_nested_container(obj, value, "snapshot");
    }
    encode_with_id_table(value, None)
}

/// Per-stream `withOutputWindow` flow controller (max 8 unacked chunks; 64 KiB byte cap on terminal streams).
#[derive(Debug, Clone)]
pub struct OutputWindowState {
    pub is_terminal: bool,
    in_flight_sizes: VecDeque<usize>,
    in_flight_bytes: usize,
    pending_chunks: VecDeque<(Vec<Value>, usize)>,
    pending_bytes: usize,
    completed_exit: Option<EffectExit>,
}

impl OutputWindowState {
    pub fn new(is_terminal: bool) -> Self {
        Self {
            is_terminal,
            in_flight_sizes: VecDeque::new(),
            in_flight_bytes: 0,
            pending_chunks: VecDeque::new(),
            pending_bytes: 0,
            completed_exit: None,
        }
    }

    pub fn in_flight_chunks(&self) -> usize {
        self.in_flight_sizes.len()
    }

    pub fn in_flight_bytes(&self) -> usize {
        self.in_flight_bytes
    }

    pub fn pending_bytes(&self) -> usize {
        self.pending_bytes
    }

    pub fn can_send(&self, chunk_bytes: usize) -> bool {
        if self.in_flight_sizes.len() >= WS_OUTPUT_WINDOW_MAX_CHUNKS {
            return false;
        }
        if self.is_terminal
            && !self.in_flight_sizes.is_empty()
            && self.in_flight_bytes.saturating_add(chunk_bytes) > TERMINAL_OUTPUT_WINDOW_MAX_BYTES
        {
            return false;
        }
        true
    }

    pub fn enqueue_chunk(&mut self, values: Vec<Value>) -> Option<Vec<Value>> {
        let encoded_len = json_encoded_len(&values);
        if self.pending_chunks.is_empty() && self.can_send(encoded_len) {
            self.in_flight_sizes.push_back(encoded_len);
            self.in_flight_bytes = self.in_flight_bytes.saturating_add(encoded_len);
            Some(values)
        } else {
            self.pending_bytes = self.pending_bytes.saturating_add(encoded_len);
            self.pending_chunks.push_back((values, encoded_len));
            None
        }
    }

    pub fn set_exit(&mut self, exit: EffectExit) -> Option<EffectExit> {
        if self.pending_chunks.is_empty() {
            Some(exit)
        } else {
            self.completed_exit = Some(exit);
            None
        }
    }

    pub fn on_ack(&mut self) -> (Vec<Vec<Value>>, Option<EffectExit>) {
        if let Some(released) = self.in_flight_sizes.pop_front() {
            self.in_flight_bytes = self.in_flight_bytes.saturating_sub(released);
        }
        let mut ready = Vec::new();
        while let Some((_, next_bytes)) = self.pending_chunks.front() {
            if !self.can_send(*next_bytes) {
                break;
            }
            if let Some((vals, bytes)) = self.pending_chunks.pop_front() {
                self.pending_bytes = self.pending_bytes.saturating_sub(bytes);
                self.in_flight_sizes.push_back(bytes);
                self.in_flight_bytes = self.in_flight_bytes.saturating_add(bytes);
                ready.push(vals);
            }
        }
        let exit = if self.pending_chunks.is_empty() {
            self.completed_exit.take()
        } else {
            None
        };
        (ready, exit)
    }

    pub fn is_finished(&self) -> bool {
        self.pending_chunks.is_empty() && self.completed_exit.is_none()
    }
}

/// Pre-serialized single-encode stream window enforcing `MAX_PENDING_STREAM_BYTES` per stream.
#[derive(Debug, Clone)]
pub(crate) struct SerializedStreamWindow {
    is_terminal: bool,
    in_flight_sizes: VecDeque<usize>,
    in_flight_bytes: usize,
    pending_frames: VecDeque<(Arc<str>, usize)>,
    pending_bytes: usize,
    completed_exit: Option<EffectExit>,
}

impl SerializedStreamWindow {
    pub(crate) fn new(is_terminal: bool) -> Self {
        Self {
            is_terminal,
            in_flight_sizes: VecDeque::new(),
            in_flight_bytes: 0,
            pending_frames: VecDeque::new(),
            pending_bytes: 0,
            completed_exit: None,
        }
    }

    fn can_send(&self, frame_bytes: usize) -> bool {
        if self.in_flight_sizes.len() >= WS_OUTPUT_WINDOW_MAX_CHUNKS {
            return false;
        }
        !(self.is_terminal
            && !self.in_flight_sizes.is_empty()
            && self.in_flight_bytes.saturating_add(frame_bytes) > TERMINAL_OUTPUT_WINDOW_MAX_BYTES)
    }

    pub(crate) fn enqueue_frame(
        &mut self,
        wire_json: Arc<str>,
    ) -> Result<Option<Arc<str>>, GatewayError> {
        let len = wire_json.len();
        if self.pending_frames.is_empty() && self.can_send(len) {
            self.in_flight_sizes.push_back(len);
            self.in_flight_bytes = self.in_flight_bytes.saturating_add(len);
            return Ok(Some(wire_json));
        }
        if self.pending_bytes.saturating_add(len) > MAX_PENDING_STREAM_BYTES {
            return Err(GatewayError::PayloadTooLarge {
                max_bytes: MAX_PENDING_STREAM_BYTES,
            });
        }
        self.pending_bytes = self.pending_bytes.saturating_add(len);
        self.pending_frames.push_back((wire_json, len));
        Ok(None)
    }

    pub(crate) fn set_exit(&mut self, exit: EffectExit) -> Option<EffectExit> {
        if self.pending_frames.is_empty() {
            Some(exit)
        } else {
            self.completed_exit = Some(exit);
            None
        }
    }

    pub(crate) fn on_ack(&mut self) -> (Vec<Arc<str>>, Option<EffectExit>) {
        if let Some(released) = self.in_flight_sizes.pop_front() {
            self.in_flight_bytes = self.in_flight_bytes.saturating_sub(released);
        }
        let mut ready = Vec::new();
        while let Some((_, next_bytes)) = self.pending_frames.front() {
            if !self.can_send(*next_bytes) {
                break;
            }
            if let Some((frame, bytes)) = self.pending_frames.pop_front() {
                self.pending_bytes = self.pending_bytes.saturating_sub(bytes);
                self.in_flight_sizes.push_back(bytes);
                self.in_flight_bytes = self.in_flight_bytes.saturating_add(bytes);
                ready.push(frame);
            }
        }
        let exit = if self.pending_frames.is_empty() {
            self.completed_exit.take()
        } else {
            None
        };
        (ready, exit)
    }

    pub(crate) fn is_finished(&self) -> bool {
        self.pending_frames.is_empty() && self.completed_exit.is_none()
    }
}

pub enum WsRpcOutcome {
    Unary(Value),
    UnaryVoid,
    Stream {
        chunks: Vec<Value>,
        is_terminal: bool,
    },
    LiveStream {
        initial_chunks: Vec<Value>,
        rx: tokio::sync::mpsc::Receiver<Value>,
        is_terminal: bool,
    },
}

impl std::fmt::Debug for WsRpcOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unary(v) => f.debug_tuple("Unary").field(v).finish(),
            Self::UnaryVoid => f.write_str("UnaryVoid"),
            Self::Stream { chunks, is_terminal } => f
                .debug_struct("Stream")
                .field("chunk_count", &chunks.len())
                .field("is_terminal", is_terminal)
                .finish(),
            Self::LiveStream {
                initial_chunks,
                is_terminal,
                ..
            } => f
                .debug_struct("LiveStream")
                .field("initial_chunk_count", &initial_chunks.len())
                .field("is_terminal", is_terminal)
                .finish(),
        }
    }
}

pub trait WsRpcDispatcher: Send + Sync {
    fn scheduled(&self) -> Option<&crate::scheduled::ScheduledTasks> {
        None
    }

    fn set_mobile_delegation(&self, _enabled: bool) -> Result<bool, GatewayError> {
        Err(GatewayError::ServiceUnavailable { reason: "settings service unavailable".into() })
    }

    fn attachments(&self) -> Option<Arc<crate::attachments::AttachmentStore>> {
        None
    }

    fn projects(&self) -> Option<&crate::project_mutation::ProjectMutations> {
        None
    }

    fn settings(&self) -> Option<Arc<crate::ws_rpc_settings::SettingsStore>> {
        None
    }

    fn dispatch<'a>(
        &'a self,
        method: &'a str,
        payload: Value,
        session: &'a AuthenticatedSession,
    ) -> Pin<Box<dyn Future<Output = Result<WsRpcOutcome, GatewayError>> + Send + 'a>>;
}

#[derive(Debug, Default)]
pub struct DefaultWsRpcDispatcher;

impl WsRpcDispatcher for DefaultWsRpcDispatcher {
    fn dispatch<'a>(
        &'a self,
        method: &'a str,
        payload: Value,
        session: &'a AuthenticatedSession,
    ) -> Pin<Box<dyn Future<Output = Result<WsRpcOutcome, GatewayError>> + Send + 'a>> {
        Box::pin(async move {
            if !is_known_ws_method(method) {
                return Err(GatewayError::UnknownMethod {
                    method: method.to_owned(),
                });
            }
            match method {
                "server.probe" => Ok(WsRpcOutcome::Unary(json!({
                    "ok": true,
                    "protocol": ORCHESTRATION_PROTOCOL_VERSION,
                    "methodCount": ALL_WS_METHODS.len(),
                    "sessionId": session.session_id,
                }))),
                "orchestration.subscribeThread" => {
                    let thread_id = payload
                        .get("threadId")
                        .and_then(Value::as_str)
                        .unwrap_or("thread_default");
                    let snapshot = json!({
                        "type": "snapshot",
                        "idTable": true,
                        "snapshot": {
                            "thread": { "id": thread_id, "projectId": "proj_1" },
                            "messages": [
                                { "id": "msg_1", "threadId": thread_id, "projectId": "proj_1" }
                            ]
                        }
                    });
                    Ok(WsRpcOutcome::Stream {
                        chunks: vec![snapshot],
                        is_terminal: false,
                    })
                }
                "terminal.attach" | "terminal.observe" => {
                    let count = payload
                        .get("demoChunks")
                        .and_then(Value::as_u64)
                        .unwrap_or(1)
                        .min(32);
                    let chunk_size = payload
                        .get("demoChunkBytes")
                        .and_then(Value::as_u64)
                        .unwrap_or(16)
                        .min(32_768);
                    let text = "x".repeat(usize::try_from(chunk_size).unwrap_or(16));
                    let chunks = (0..count)
                        .map(|seq| json!({ "seq": seq, "data": text }))
                        .collect();
                    Ok(WsRpcOutcome::Stream {
                        chunks,
                        is_terminal: true,
                    })
                }
                _ => Ok(WsRpcOutcome::Unary(json!({
                    "ok": true,
                    "method": method,
                    "echo": payload,
                }))),
            }
        })
    }
}

pub(crate) enum LiveStreamMsg {
    Chunk(Value),
    End,
}

pub(crate) struct StreamEntry {
    pub(crate) wire_id: Value,
    pub(crate) window: SerializedStreamWindow,
    pub(crate) is_live: bool,
    pub(crate) ended: bool,
    pub(crate) pump: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for StreamEntry {
    fn drop(&mut self) {
        if let Some(handle) = self.pump.take() {
            handle.abort();
        }
    }
}

pub(crate) fn request_id_key(id: &Value) -> Option<String> {
    match id {
        Value::String(s) => Some(format!("s:{s}")),
        Value::Number(n) => Some(format!("n:{n}")),
        _ => None,
    }
}

pub(crate) fn encode_chunk_json(wire_id: &Value, value: Value) -> Option<String> {
    serde_json::to_string(&json!({ "_tag": "Chunk", "requestId": wire_id, "values": [value] }))
        .ok()
}

pub(crate) fn encode_exit_success_json(wire_id: &Value, value: Option<Value>) -> Option<String> {
    let exit = match value {
        Some(v) => json!({ "_tag": "Success", "value": v }),
        None => json!({ "_tag": "Success" }),
    };
    serde_json::to_string(&json!({ "_tag": "Exit", "requestId": wire_id, "exit": exit })).ok()
}

pub(crate) fn encode_exit_failure_json(wire_id: &Value, code: &str, message: &str) -> Option<String> {
    let reason = if code == "Forbidden" {
        json!({
            "_tag": "Fail",
            "error": {
                "_tag": "EnvironmentAuthorizationError",
                "message": message,
                "requiredScope": "orchestration:read",
            }
        })
    } else {
        json!({ "_tag": "Die", "defect": { "code": code, "message": message } })
    };
    serde_json::to_string(&json!({
        "_tag": "Exit",
        "requestId": wire_id,
        "exit": { "_tag": "Failure", "cause": [reason] },
    }))
    .ok()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use coop_contracts::decode_with_id_table;
    use coop_contracts::generated::ws_methods::ALL_WS_METHODS;
    use serde_json::{Value, json};

    use super::{
        MAX_PENDING_STREAM_BYTES, SerializedStreamWindow, WS_OUTPUT_WINDOW_MAX_CHUNKS,
        apply_record_id_table, is_known_ws_method,
    };

    #[test]
    fn ws_methods_are_sorted_and_stream_queue_is_byte_capped() {
        assert!(ALL_WS_METHODS.is_sorted());
        for method in ALL_WS_METHODS {
            assert!(is_known_ws_method(method));
        }
        let mut win = SerializedStreamWindow::new(false);
        let tiny: Arc<str> = Arc::from("{}");
        for _ in 0..WS_OUTPUT_WINDOW_MAX_CHUNKS {
            assert!(win.enqueue_frame(Arc::clone(&tiny)).ok().flatten().is_some());
        }
        let big: Arc<str> = Arc::from("x".repeat(MAX_PENDING_STREAM_BYTES + 1));
        assert!(win.enqueue_frame(big).is_err());
    }

    #[test]
    fn interns_thread_stream_snapshot_and_bounded_snapshot_projection()
    -> Result<(), Box<dyn std::error::Error>> {
        for kind in ["snapshot", "bounded-snapshot"] {
            let raw = json!({
                "kind": kind,
                "snapshotSequence": 42,
                "idTable": true,
                "projection": {
                    "thread": { "id": "t_1", "projectId": "p_1" },
                    "turnItems": [
                        { "id": "ti_1", "threadId": "t_1", "projectId": "p_1" }
                    ]
                }
            });
            let mut encoded = apply_record_id_table(&raw);
            assert!(encoded.get("ids").and_then(Value::as_array).is_some());
            assert!(encoded["projection"]["thread"]["id"].is_number());
            assert!(encoded["projection"]["turnItems"][0]["threadId"].is_number());
            decode_with_id_table(&mut encoded, Some("projection"))?;
            assert_eq!(encoded["projection"]["thread"]["id"], "t_1");
            assert_eq!(encoded["projection"]["turnItems"][0]["projectId"], "p_1");
        }
        Ok(())
    }
}
