use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const SOCKET_HEARTBEAT_FRAME: &str = r#"{"_tag":"Pong"}"#;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "_tag")]
pub enum RpcClientFrame {
    Request {
        id: String,
        tag: String,
        payload: Value,
        #[serde(default)]
        headers: Vec<(String, String)>,
    },
    Ack {
        #[serde(rename = "requestId")]
        request_id: String,
    },
    Interrupt {
        #[serde(rename = "requestId")]
        request_id: String,
    },
    Ping,
    Eof,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "_tag")]
pub enum RpcServerFrame<T = Value, E = Value> {
    Chunk {
        #[serde(rename = "requestId")]
        request_id: String,
        values: Vec<Value>,
    },
    Exit {
        #[serde(rename = "requestId")]
        request_id: String,
        exit: EffectExit<T, E>,
    },
    Pong,
    Defect {
        defect: Value,
    },
}

fn none<T>() -> Option<T> {
    None
}

/// Effect v4 `ExitEncoded`: `Failure.cause` uses a flat `reasons` array rather than v3 trees.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "_tag")]
pub enum EffectExit<T = Value, E = Value> {
    Success {
        #[serde(default = "none", skip_serializing_if = "Option::is_none")]
        value: Option<T>,
    },
    Failure {
        cause: EffectCause<E>,
    },
}

impl<T, E> EffectExit<T, E> {
    pub fn success(value: T) -> Self {
        Self::Success { value: Some(value) }
    }

    pub fn success_void() -> Self {
        Self::Success { value: None }
    }

    pub fn is_success(&self) -> bool {
        matches!(self, Self::Success { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EffectCause<E = Value> {
    pub reasons: Vec<EffectFailureReason<E>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "_tag")]
pub enum EffectFailureReason<E = Value> {
    Fail {
        error: E,
    },
    Die {
        defect: Value,
    },
    Interrupt {
        #[serde(rename = "fiberId", default, skip_serializing_if = "Option::is_none")]
        fiber_id: Option<i64>,
    },
}
