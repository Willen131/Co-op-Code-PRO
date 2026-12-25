//! @layer L2
//! @purpose MSP v1 JSONL framing and RPC request policy.
//! @invariants Retry limits and deadlines stay off the wire.
//! @public-surface Inbound, Outbound, initialize, decode_line, encode_line, parse_frame

use crate::{MuseProviderError, launch::STARTUP_TIMEOUT, malformed};
use serde_json::{Value, json};
use std::time::Duration;

pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq)]
pub struct Outbound {
    pub frame: Value,
    pub max_attempts: u8,
    pub timeout: Duration,
}

impl Outbound {
    pub fn request(id: u64, method: &str, params: Value) -> Self {
        Self {
            frame: json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}),
            max_attempts: 1,
            timeout: REQUEST_TIMEOUT,
        }
    }

    pub fn command(
        id: u64,
        method: &str,
        command_id: &str,
        mut params: Value,
    ) -> Result<Self, MuseProviderError> {
        if !params.is_object() || command_id.trim().is_empty() {
            return Err(malformed("command requires object params and a commandId"));
        }
        params["commandId"] = json!(command_id);
        let mut call = Self::request(id, method, params);
        if method == "turn/start" {
            call.max_attempts = 3;
        }
        Ok(call)
    }
}

pub fn initialize(id: u64, read_only: bool) -> Outbound {
    let requested = if read_only {
        vec![]
    } else {
        vec!["sessionMcp"]
    };
    let mut call = Outbound::request(
        id,
        "initialize",
        json!({
            "clientInfo":{"name":"coop_code","title":"Co-op Code","version":"1"},
            "capabilities":{"requestedCapabilities":requested}
        }),
    );
    call.timeout = STARTUP_TIMEOUT;
    call
}

pub fn validate_initialize_result(result: &Value) -> Result<(), MuseProviderError> {
    if result.pointer("/schema/version").and_then(Value::as_u64) != Some(1) {
        return Err(malformed("initializeResult.schema.version must be 1"));
    }
    Ok(())
}

pub fn encode_line(frame: &Value) -> Result<String, MuseProviderError> {
    if !frame.is_object() {
        return Err(malformed("expected an MSP object"));
    }
    let mut line = serde_json::to_string(frame)?;
    line.push('\n');
    Ok(line)
}

pub fn decode_line(line: &str) -> Result<Value, MuseProviderError> {
    let body = line.strip_suffix('\n').unwrap_or(line);
    if body.contains('\n') {
        return Err(malformed("expected a single JSON line"));
    }
    let frame = serde_json::from_str(body)?;
    parse_frame(&frame)?;
    Ok(frame)
}

#[derive(Debug, PartialEq)]
pub enum Inbound<'a> {
    Notification { method: &'a str, params: &'a Value },
    ReverseRequest { id: &'a Value, method: &'a str },
    Result { id: &'a Value, result: &'a Value },
    Error { id: &'a Value, error: &'a Value },
}

pub fn parse_frame(frame: &Value) -> Result<Inbound<'_>, MuseProviderError> {
    if frame.get("jsonrpc").is_some_and(|v| v != "2.0") {
        return Err(malformed("invalid JSON-RPC version"));
    }
    let id = frame.get("id");
    if id.is_some_and(|v| !(v.is_string() || v.is_i64() || v.is_u64())) {
        return Err(malformed("invalid RPC id"));
    }
    match (
        frame.get("method"),
        id,
        frame.get("result"),
        frame.get("error"),
    ) {
        (Some(Value::String(method)), id, None, None) if !method.is_empty() => {
            if let Some(id) = id {
                Ok(Inbound::ReverseRequest { id, method })
            } else {
                Ok(Inbound::Notification {
                    method,
                    params: &frame["params"],
                })
            }
        }
        (None, Some(id), Some(result), None) => Ok(Inbound::Result { id, result }),
        (None, Some(id), None, Some(error)) if error.is_object() => {
            Ok(Inbound::Error { id, error })
        }
        _ => Err(malformed("invalid MSP RPC envelope")),
    }
}

pub fn reverse_response(id: &Value, method: &str) -> Value {
    match method {
        "approval/request" | "userInput/request" => json!({"jsonrpc":"2.0","id":id,"result":{}}),
        _ => json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not found"}}),
    }
}
