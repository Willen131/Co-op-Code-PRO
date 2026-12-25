//! @layer L2
//! @purpose Normalized 17-variant provider adapter event stream and bounded diagnostic summarizer
//! @invariants Unknown fields pass through via `extra`; `summarize_diagnostic_frame` stays within budget
//! @public-surface ProviderCapabilities, ProviderAdapterEvent, ProviderFailure, ProviderFailureClass, summarize_diagnostic_frame

use coop_primitives::{
    MessageId, ProviderThreadId, ProviderTurnId, RunId, RuntimeRequestId, ThreadId, TurnItemId,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub use crate::capabilities::{
    ApprovalCapabilities, CheckpointCapabilities, ContextCapabilities, IdentityCapabilities,
    NativeRefStrength, PlanningCapabilities, ProviderCapabilities, RuntimePolicyCapabilities,
    RuntimePolicyEnforcement, SessionCapabilities, StreamingCapabilities, SubagentCapabilities,
    TerminalStatusQuality, ThreadCapabilities, ToolCapabilities, TurnCapabilities,
};

/// Default byte budget (`64 KiB`) for diagnostic raw-frame logging.
pub const DIAGNOSTIC_FRAME_DEFAULT_MAX_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderFailureClass {
    UsageLimit,
    ProviderError,
    TransportError,
    PermissionError,
    ValidationError,
    Unknown,
}

impl ProviderFailureClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UsageLimit => "usage_limit",
            Self::ProviderError => "provider_error",
            Self::TransportError => "transport_error",
            Self::PermissionError => "permission_error",
            Self::ValidationError => "validation_error",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderFailure {
    pub class: ProviderFailureClass,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retryable: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_at: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SteerStatus {
    Pending,
    Completed,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TurnTerminalSuccessStatus {
    Completed,
    Interrupted,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThreadDisposition {
    Reusable,
    Broken,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiagnosticLogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

/// All 17 normalized provider adapter events matching `ProviderAdapter.ts:83-208` plus `DiagnosticLog`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ProviderAdapterEvent {
    #[serde(rename = "app_thread.created", rename_all = "camelCase")]
    AppThreadCreated {
        driver: String,
        app_thread: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        create_only: Option<bool>,
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
    #[serde(rename = "provider_session.updated", rename_all = "camelCase")]
    ProviderSessionUpdated {
        driver: String,
        provider_session: Value,
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
    #[serde(rename = "provider_thread.updated", rename_all = "camelCase")]
    ProviderThreadUpdated {
        driver: String,
        provider_thread: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pending_background_work: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_scoped: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retained_native_turn_ids: Option<Vec<String>>,
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
    #[serde(rename = "provider_turn.updated", rename_all = "camelCase")]
    ProviderTurnUpdated {
        driver: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread_id: Option<ThreadId>,
        provider_turn: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retained_runtime_request_ids: Option<Vec<RuntimeRequestId>>,
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
    #[serde(rename = "node.updated", rename_all = "camelCase")]
    NodeUpdated {
        driver: String,
        node: Value,
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
    #[serde(rename = "subagent.updated", rename_all = "camelCase")]
    SubagentUpdated {
        driver: String,
        subagent: Value,
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
    #[serde(rename = "message.updated", rename_all = "camelCase")]
    MessageUpdated {
        driver: String,
        message: Value,
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
    #[serde(rename = "turn_item.updated", rename_all = "camelCase")]
    TurnItemUpdated {
        driver: String,
        turn_item: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_scoped: Option<bool>,
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
    #[serde(rename = "steer.updated", rename_all = "camelCase")]
    SteerUpdated {
        driver: String,
        thread_id: ThreadId,
        run_id: RunId,
        message_id: MessageId,
        status: SteerStatus,
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
    #[serde(rename = "background_work.updated", rename_all = "camelCase")]
    BackgroundWorkUpdated {
        driver: String,
        provider_turn_id: ProviderTurnId,
        pending: bool,
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
    #[serde(rename = "command_output.delta", rename_all = "camelCase")]
    CommandOutputDelta {
        driver: String,
        thread_id: ThreadId,
        item_id: TurnItemId,
        chunk: String,
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
    #[serde(rename = "prompt_suggestion.updated", rename_all = "camelCase")]
    PromptSuggestionUpdated {
        driver: String,
        thread_id: ThreadId,
        run_id: RunId,
        text: String,
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
    #[serde(rename = "runtime_request.updated", rename_all = "camelCase")]
    RuntimeRequestUpdated {
        driver: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread_id: Option<ThreadId>,
        runtime_request: Value,
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
    #[serde(rename = "plan.updated", rename_all = "camelCase")]
    PlanUpdated {
        driver: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        observed_at: Option<String>,
        plan: Value,
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
    #[serde(rename = "turn.terminal.completed", rename_all = "camelCase")]
    TurnTerminalCompleted {
        driver: String,
        provider_thread_id: ProviderThreadId,
        provider_turn_id: ProviderTurnId,
        run_ordinal: u64,
        status: TurnTerminalSuccessStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        thread_disposition: ThreadDisposition,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retained_runtime_request_ids: Option<Vec<RuntimeRequestId>>,
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
    #[serde(rename = "turn.terminal.failed", rename_all = "camelCase")]
    TurnTerminalFailed {
        driver: String,
        provider_thread_id: ProviderThreadId,
        provider_turn_id: ProviderTurnId,
        run_ordinal: u64,
        failure_item_ordinal: u64,
        failure: ProviderFailure,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_started_at: Option<String>,
        thread_disposition: ThreadDisposition,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        child_turns_continue: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retained_runtime_request_ids: Option<Vec<RuntimeRequestId>>,
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
    #[serde(rename = "diagnostic.log", rename_all = "camelCase")]
    DiagnosticLog {
        driver: String,
        level: DiagnosticLogLevel,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frame: Option<Value>,
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
}

impl ProviderAdapterEvent {
    pub fn driver(&self) -> &str {
        match self {
            Self::AppThreadCreated { driver, .. }
            | Self::ProviderSessionUpdated { driver, .. }
            | Self::ProviderThreadUpdated { driver, .. }
            | Self::ProviderTurnUpdated { driver, .. }
            | Self::NodeUpdated { driver, .. }
            | Self::SubagentUpdated { driver, .. }
            | Self::MessageUpdated { driver, .. }
            | Self::TurnItemUpdated { driver, .. }
            | Self::SteerUpdated { driver, .. }
            | Self::BackgroundWorkUpdated { driver, .. }
            | Self::CommandOutputDelta { driver, .. }
            | Self::PromptSuggestionUpdated { driver, .. }
            | Self::RuntimeRequestUpdated { driver, .. }
            | Self::PlanUpdated { driver, .. }
            | Self::TurnTerminalCompleted { driver, .. }
            | Self::TurnTerminalFailed { driver, .. }
            | Self::DiagnosticLog { driver, .. } => driver,
        }
    }

    pub const fn event_type(&self) -> &'static str {
        match self {
            Self::AppThreadCreated { .. } => "app_thread.created",
            Self::ProviderSessionUpdated { .. } => "provider_session.updated",
            Self::ProviderThreadUpdated { .. } => "provider_thread.updated",
            Self::ProviderTurnUpdated { .. } => "provider_turn.updated",
            Self::NodeUpdated { .. } => "node.updated",
            Self::SubagentUpdated { .. } => "subagent.updated",
            Self::MessageUpdated { .. } => "message.updated",
            Self::TurnItemUpdated { .. } => "turn_item.updated",
            Self::SteerUpdated { .. } => "steer.updated",
            Self::BackgroundWorkUpdated { .. } => "background_work.updated",
            Self::CommandOutputDelta { .. } => "command_output.delta",
            Self::PromptSuggestionUpdated { .. } => "prompt_suggestion.updated",
            Self::RuntimeRequestUpdated { .. } => "runtime_request.updated",
            Self::PlanUpdated { .. } => "plan.updated",
            Self::TurnTerminalCompleted { .. } => "turn.terminal.completed",
            Self::TurnTerminalFailed { .. } => "turn.terminal.failed",
            Self::DiagnosticLog { .. } => "diagnostic.log",
        }
    }

    pub fn extra(&self) -> &Map<String, Value> {
        match self {
            Self::AppThreadCreated { extra, .. }
            | Self::ProviderSessionUpdated { extra, .. }
            | Self::ProviderThreadUpdated { extra, .. }
            | Self::ProviderTurnUpdated { extra, .. }
            | Self::NodeUpdated { extra, .. }
            | Self::SubagentUpdated { extra, .. }
            | Self::MessageUpdated { extra, .. }
            | Self::TurnItemUpdated { extra, .. }
            | Self::SteerUpdated { extra, .. }
            | Self::BackgroundWorkUpdated { extra, .. }
            | Self::CommandOutputDelta { extra, .. }
            | Self::PromptSuggestionUpdated { extra, .. }
            | Self::RuntimeRequestUpdated { extra, .. }
            | Self::PlanUpdated { extra, .. }
            | Self::TurnTerminalCompleted { extra, .. }
            | Self::TurnTerminalFailed { extra, .. }
            | Self::DiagnosticLog { extra, .. } => extra,
        }
    }
}

const SUMMARY_PRIORITY_FIELDS: &[&str] = &[
    "provider",
    "protocol",
    "kind",
    "providerSessionId",
    "direction",
    "stage",
    "type",
    "subtype",
    "method",
    "id",
    "threadId",
    "turnId",
    "runId",
    "nodeId",
    "requestId",
    "session_id",
    "status",
    "is_error",
    "api_error_status",
    "terminal_reason",
    "stop_reason",
    "operation",
    "code",
    "willRetry",
    "message",
    "error",
    "event",
    "payload",
    "params",
    "result",
    "thread",
    "turn",
    "turns",
    "items",
    "content",
];
const MAX_SUMMARY_DEPTH: usize = 6;
const MAX_SUMMARY_FIELDS: usize = 128;
const MAX_SUMMARY_STRING_BYTES: usize = 1_024;
const MAX_PASSTHROUGH_DEPTH: usize = 16;
const MAX_PASSTHROUGH_FIELDS: usize = 1_024;

fn fits_passthrough(value: &Value, depth: usize, remaining_fields: &mut usize) -> bool {
    if depth > MAX_PASSTHROUGH_DEPTH {
        return false;
    }
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => true,
        Value::Array(items) => {
            if items.len() > *remaining_fields {
                return false;
            }
            *remaining_fields -= items.len();
            items
                .iter()
                .all(|item| fits_passthrough(item, depth + 1, remaining_fields))
        }
        Value::Object(map) => {
            if map.len() > *remaining_fields {
                return false;
            }
            *remaining_fields -= map.len();
            map.values()
                .all(|val| fits_passthrough(val, depth + 1, remaining_fields))
        }
    }
}

fn summarize_value(
    value: &Value,
    depth: usize,
    remaining_fields: &mut usize,
    remaining_bytes: &mut usize,
) -> Value {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
        Value::String(s) => {
            let limit = MAX_SUMMARY_STRING_BYTES.min(*remaining_bytes);
            if s.len() > limit {
                let mut marker = Map::new();
                marker.insert(
                    String::from("omittedCharacters"),
                    Value::from(s.chars().count()),
                );
                Value::Object(marker)
            } else {
                *remaining_bytes = remaining_bytes.saturating_sub(s.len());
                Value::String(s.clone())
            }
        }
        Value::Array(items) => {
            let mut marker = Map::new();
            marker.insert(String::from("itemCount"), Value::from(items.len()));
            Value::Object(marker)
        }
        Value::Object(map) => {
            let mut summary = Map::new();
            summary.insert(String::from("truncated"), Value::Bool(true));
            if depth >= MAX_SUMMARY_DEPTH {
                return Value::Object(summary);
            }
            for &key in SUMMARY_PRIORITY_FIELDS {
                if *remaining_fields == 0 {
                    break;
                }
                if let Some(nested) = map.get(key) {
                    *remaining_fields -= 1;
                    let summarized =
                        summarize_value(nested, depth + 1, remaining_fields, remaining_bytes);
                    summary.insert(key.to_owned(), summarized);
                }
            }
            Value::Object(summary)
        }
    }
}

/// Bounds a raw diagnostic frame to `max_bytes` (typically `64 KiB`), preserving route IDs,
/// `method`, `status`, and `error` fields when truncation is required.
pub fn summarize_diagnostic_frame(frame: &Value, max_bytes: usize) -> Value {
    let mut passthrough_fields = MAX_PASSTHROUGH_FIELDS;
    if fits_passthrough(frame, 0, &mut passthrough_fields)
        && let Ok(encoded) = serde_json::to_string(frame)
        && encoded.len() <= max_bytes
    {
        return frame.clone();
    }

    let mut remaining_fields = MAX_SUMMARY_FIELDS;
    let mut remaining_bytes = (max_bytes / 2).min(8 * 1024);
    let summary = summarize_value(frame, 0, &mut remaining_fields, &mut remaining_bytes);
    if let Ok(encoded) = serde_json::to_string(&summary)
        && encoded.len() <= max_bytes
    {
        return summary;
    }

    let mut minimal = Map::new();
    minimal.insert(String::from("truncated"), Value::Bool(true));
    if let Value::Object(map) = frame {
        for key in [
            "provider",
            "type",
            "method",
            "id",
            "threadId",
            "turnId",
            "runId",
            "status",
            "code",
            "error",
        ] {
            let Some(val) = map.get(key) else {
                continue;
            };
            let compact = match val {
                Value::String(s) if s.len() <= 128 => Value::String(s.clone()),
                Value::Bool(_) | Value::Number(_) | Value::Null => val.clone(),
                Value::Object(err_map) if key == "error" => {
                    let mut err_obj = Map::new();
                    for ek in ["code", "status", "message", "type"] {
                        if let Some(Value::String(es)) = err_map.get(ek)
                            && es.len() <= 128
                        {
                            err_obj.insert(ek.to_owned(), Value::String(es.clone()));
                        } else if let Some(Value::Number(en)) = err_map.get(ek) {
                            err_obj.insert(ek.to_owned(), Value::Number(en.clone()));
                        }
                    }
                    Value::Object(err_obj)
                }
                _ => continue,
            };
            minimal.insert(key.to_owned(), compact);
            if serde_json::to_string(&minimal).map_or(true, |s| s.len() > max_bytes) {
                minimal.remove(key);
            }
        }
    }
    Value::Object(minimal)
}
