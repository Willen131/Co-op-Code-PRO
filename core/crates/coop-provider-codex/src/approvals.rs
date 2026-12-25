//! @layer L2
//! @purpose Handlers for all 7 reverse Codex server-request approval and user-input methods
//! @invariants Hard-denies auto-approval whenever `read_only` or `interaction_mode == Plan` or sandbox is `readOnly`
//! @public-surface ApprovalRequestMethod, ApprovalDecision, ApprovalPolicyContext, ReverseApprovalOutcome, permits_auto_approval, approval_decision_to_legacy_review, permissions_response_from_decision, to_mcp_elicitation_response, to_user_input_response, handle_reverse_request

use coop_primitives::{InteractionMode, RuntimeMode};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::CodexProviderError;

/// All 7 reverse server-request methods handled per `CodexAdapterV2.ts:6341-6523`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ApprovalRequestMethod {
    CommandExecutionRequestApproval,
    FileChangeRequestApproval,
    PermissionsRequestApproval,
    McpServerElicitationRequest,
    ExecCommandApproval,
    ApplyPatchApproval,
    ToolRequestUserInput,
}

impl ApprovalRequestMethod {
    pub fn from_wire(method: &str) -> Option<Self> {
        match method {
            "item/commandExecution/requestApproval" => Some(Self::CommandExecutionRequestApproval),
            "item/fileChange/requestApproval" => Some(Self::FileChangeRequestApproval),
            "item/permissions/requestApproval" => Some(Self::PermissionsRequestApproval),
            "mcpServer/elicitation/request" => Some(Self::McpServerElicitationRequest),
            "execCommandApproval" => Some(Self::ExecCommandApproval),
            "applyPatchApproval" => Some(Self::ApplyPatchApproval),
            "item/tool/requestUserInput" => Some(Self::ToolRequestUserInput),
            _ => None,
        }
    }

    pub const fn as_wire(self) -> &'static str {
        match self {
            Self::CommandExecutionRequestApproval => "item/commandExecution/requestApproval",
            Self::FileChangeRequestApproval => "item/fileChange/requestApproval",
            Self::PermissionsRequestApproval => "item/permissions/requestApproval",
            Self::McpServerElicitationRequest => "mcpServer/elicitation/request",
            Self::ExecCommandApproval => "execCommandApproval",
            Self::ApplyPatchApproval => "applyPatchApproval",
            Self::ToolRequestUserInput => "item/tool/requestUserInput",
        }
    }
}

/// Canonical approval decision matching Co-op Code `ProviderApprovalDecision`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ApprovalDecision {
    Accept,
    AcceptForSession,
    AcceptAlways,
    Decline,
    Cancel,
}

impl ApprovalDecision {
    pub const fn as_wire(self) -> &'static str {
        match self {
            Self::Accept => "accept",
            Self::AcceptForSession => "acceptForSession",
            Self::AcceptAlways => "acceptAlways",
            Self::Decline => "decline",
            Self::Cancel => "cancel",
        }
    }
}

/// Policy context evaluated before any approval decision is synthesized.
#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalPolicyContext {
    pub runtime_mode: RuntimeMode,
    pub interaction_mode: InteractionMode,
    pub read_only: bool,
    pub approval_policy: Option<String>,
    pub sandbox_type: Option<String>,
}

/// Hard-denies auto-approval whenever `read_only`, `Plan` mode, or `readOnly` sandbox applies.
pub fn permits_auto_approval(ctx: &ApprovalPolicyContext) -> bool {
    if ctx.read_only || ctx.interaction_mode == InteractionMode::Plan {
        return false;
    }
    if ctx.sandbox_type.as_deref() == Some("readOnly") {
        return false;
    }
    matches!(ctx.approval_policy.as_deref(), None | Some("never"))
        && ctx.runtime_mode == RuntimeMode::FullAccess
}

/// Maps `ApprovalDecision` to legacy `ExecCommandApprovalResponse` / `ApplyPatchApprovalResponse` review decision.
pub fn approval_decision_to_legacy_review(decision: ApprovalDecision) -> Value {
    match decision {
        ApprovalDecision::Accept => Value::String(String::from("approved")),
        ApprovalDecision::AcceptForSession | ApprovalDecision::AcceptAlways => {
            Value::String(String::from("approved_for_session"))
        }
        ApprovalDecision::Decline => serde_json::json!({
            "denied": { "rejection": "User declined the request." }
        }),
        ApprovalDecision::Cancel => Value::String(String::from("abort")),
    }
}

/// Maps `ApprovalDecision` + requested permissions to `item/permissions/requestApproval` wire shape.
pub fn permissions_response_from_decision(decision: ApprovalDecision, permissions: &Value) -> Value {
    match decision {
        ApprovalDecision::Accept => serde_json::json!({
            "permissions": permissions,
            "scope": "turn",
        }),
        ApprovalDecision::AcceptForSession => serde_json::json!({
            "permissions": permissions,
            "scope": "session",
        }),
        ApprovalDecision::AcceptAlways | ApprovalDecision::Decline | ApprovalDecision::Cancel => {
            serde_json::json!({
                "permissions": {},
                "scope": "turn",
            })
        }
    }
}

/// Maps `ApprovalDecision` to `mcpServer/elicitation/request` wire shape (`CodexMcpElicitation.ts:180-230`).
pub fn to_mcp_elicitation_response(params: &Value, decision: ApprovalDecision) -> Value {
    match decision {
        ApprovalDecision::Decline => return serde_json::json!({ "action": "decline" }),
        ApprovalDecision::Cancel => return serde_json::json!({ "action": "cancel" }),
        ApprovalDecision::Accept
        | ApprovalDecision::AcceptForSession
        | ApprovalDecision::AcceptAlways => {}
    }
    if params.get("mode").and_then(Value::as_str) == Some("url") {
        // `cancel` leaves no saved thread-wide site denial in Codex's browser plugin.
        return serde_json::json!({ "action": "cancel" });
    }
    let persist = match decision {
        ApprovalDecision::AcceptForSession => Some("session"),
        ApprovalDecision::AcceptAlways => Some("always"),
        _ => None,
    };
    let form = params.get("requestedSchema").and_then(Value::as_object);
    let mut content = Map::new();
    if let Some(form_obj) = form {
        if let Some(props) = form_obj.get("properties").and_then(Value::as_object) {
            for (key, field) in props {
                if let Some(chosen) = pick_elicitation_field_value(key, field, decision, persist) {
                    content.insert(key.clone(), chosen);
                }
            }
        }
        if let Some(required) = form_obj.get("required").and_then(Value::as_array)
            && required
                .iter()
                .filter_map(Value::as_str)
                .any(|req| !content.contains_key(req))
        {
            return serde_json::json!({ "action": "cancel" });
        }
    }
    let mut resp = Map::new();
    resp.insert(String::from("action"), Value::String(String::from("accept")));
    if let Some(p) = persist {
        resp.insert(String::from("_meta"), serde_json::json!({ "persist": p }));
    }
    if form.is_some() {
        resp.insert(String::from("content"), Value::Object(content));
    }
    Value::Object(resp)
}

fn pick_elicitation_field_value(
    key: &str,
    field: &Value,
    decision: ApprovalDecision,
    persist: Option<&str>,
) -> Option<Value> {
    let options: Vec<String> = if let Some(one_of) = field.get("oneOf").and_then(Value::as_array) {
        one_of
            .iter()
            .filter_map(|o| o.get("const").and_then(Value::as_str).map(str::to_owned))
            .collect()
    } else {
        field
            .get("enum")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    for opt in options {
        let lower = opt.to_ascii_lowercase();
        let is_session = lower.contains("session");
        let is_always = lower.contains("always")
            || lower.contains("permanent")
            || lower.contains("forever")
            || lower.contains("persistent");
        let matched = match persist {
            Some("session") => is_session,
            Some("always") => is_always,
            _ => !is_session && !is_always && is_once_token(&lower),
        };
        if matched {
            return Some(Value::String(opt));
        }
    }
    if field.get("type").and_then(Value::as_str) == Some("boolean")
        && is_persistence_key(key, field)
    {
        return Some(Value::Bool(decision == ApprovalDecision::AcceptAlways));
    }
    field.get("default").filter(|v| !v.is_null()).cloned()
}

fn is_once_token(lower: &str) -> bool {
    matches!(
        lower.trim(),
        "once" | "accept" | "approve" | "allow" | "allow_once" | "approve_once" | "accept_once"
    )
}

fn is_persistence_key(key: &str, field: &Value) -> bool {
    let lower_key = key.to_ascii_lowercase();
    let title = field
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    lower_key == "persist"
        || lower_key.contains("session")
        || lower_key.contains("always")
        || lower_key.contains("persistent")
        || title.contains("session")
        || title.contains("always")
        || title.contains("persistent")
}

/// Maps question ID -> answer strings to `item/tool/requestUserInput` wire shape.
pub fn to_user_input_response(answers: &Map<String, Value>) -> Value {
    let mut mapped = Map::new();
    for (question_id, value) in answers {
        let list: Vec<Value> = match value {
            Value::Array(items) => items
                .iter()
                .map(|v| match v {
                    Value::String(s) => Value::String(s.clone()),
                    other => Value::String(other.to_string()),
                })
                .collect(),
            Value::String(s) => vec![Value::String(s.clone())],
            Value::Null => Vec::new(),
            other => vec![Value::String(other.to_string())],
        };
        mapped.insert(question_id.clone(), serde_json::json!({ "answers": list }));
    }
    serde_json::json!({ "answers": mapped })
}

/// Outcome of handling a reverse Codex server request.
#[derive(Debug, Clone, PartialEq)]
pub enum ReverseApprovalOutcome {
    Responded {
        method: ApprovalRequestMethod,
        response: Value,
        auto_approved: bool,
        hard_denied: bool,
    },
    NeedsUserInput {
        method: ApprovalRequestMethod,
        native_request_id: String,
    },
}

/// Dispatches all 7 reverse Codex server requests using exact per-method response schemas.
///
/// When `decision_override` is `None`, auto-approval is only allowed if [`permits_auto_approval`]
/// returns `true`. If `read_only` or `interaction_mode == Plan`, any automatic approval attempt
/// is hard-denied (`decline` / `denied` / empty permissions / `cancel`).
pub fn handle_reverse_request(
    method_wire: &str,
    params: &Value,
    ctx: &ApprovalPolicyContext,
    decision_override: Option<ApprovalDecision>,
    user_input_answers: Option<&Map<String, Value>>,
) -> Result<ReverseApprovalOutcome, CodexProviderError> {
    let method = ApprovalRequestMethod::from_wire(method_wire).ok_or_else(|| {
        CodexProviderError::UnknownMethod {
            method: method_wire.to_owned(),
        }
    })?;
    let hard_denied = ctx.read_only
        || ctx.interaction_mode == InteractionMode::Plan
        || ctx.sandbox_type.as_deref() == Some("readOnly");

    if method == ApprovalRequestMethod::ToolRequestUserInput {
        if let Some(answers) = user_input_answers {
            return Ok(ReverseApprovalOutcome::Responded {
                method,
                response: to_user_input_response(answers),
                auto_approved: false,
                hard_denied: false,
            });
        }
        let native_id = params
            .get("itemId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        return Ok(ReverseApprovalOutcome::NeedsUserInput {
            method,
            native_request_id: native_id,
        });
    }

    let (decision, auto_approved) = match decision_override {
        Some(d) => (d, false),
        None if hard_denied => (ApprovalDecision::Decline, false),
        None if method == ApprovalRequestMethod::McpServerElicitationRequest => {
            return Ok(ReverseApprovalOutcome::NeedsUserInput {
                method,
                native_request_id: extract_request_id(method, params),
            });
        }
        None if permits_auto_approval(ctx) => (ApprovalDecision::Accept, true),
        None => {
            return Ok(ReverseApprovalOutcome::NeedsUserInput {
                method,
                native_request_id: extract_request_id(method, params),
            });
        }
    };

    let effective = if hard_denied && matches!(
        decision,
        ApprovalDecision::Accept
            | ApprovalDecision::AcceptForSession
            | ApprovalDecision::AcceptAlways
    ) {
        ApprovalDecision::Decline
    } else {
        decision
    };
    let was_hard_denied = hard_denied && effective != decision
        || (hard_denied && decision_override.is_none());

    let response = match method {
        ApprovalRequestMethod::CommandExecutionRequestApproval
        | ApprovalRequestMethod::FileChangeRequestApproval => {
            let wire_decision = if effective == ApprovalDecision::AcceptAlways {
                "acceptForSession"
            } else {
                effective.as_wire()
            };
            serde_json::json!({ "decision": wire_decision })
        }
        ApprovalRequestMethod::PermissionsRequestApproval => {
            let permissions = params.get("permissions").unwrap_or(&Value::Null);
            permissions_response_from_decision(effective, permissions)
        }
        ApprovalRequestMethod::McpServerElicitationRequest => {
            to_mcp_elicitation_response(params, effective)
        }
        ApprovalRequestMethod::ExecCommandApproval | ApprovalRequestMethod::ApplyPatchApproval => {
            serde_json::json!({ "decision": approval_decision_to_legacy_review(effective) })
        }
        ApprovalRequestMethod::ToolRequestUserInput => unreachable_fallback(),
    };

    Ok(ReverseApprovalOutcome::Responded {
        method,
        response,
        auto_approved: auto_approved && !was_hard_denied,
        hard_denied: was_hard_denied,
    })
}

fn extract_request_id(method: ApprovalRequestMethod, params: &Value) -> String {
    match method {
        ApprovalRequestMethod::CommandExecutionRequestApproval => params
            .get("approvalId")
            .or_else(|| params.get("itemId"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        ApprovalRequestMethod::ExecCommandApproval => params
            .get("approvalId")
            .or_else(|| params.get("callId"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        ApprovalRequestMethod::ApplyPatchApproval => params
            .get("callId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        ApprovalRequestMethod::McpServerElicitationRequest => params
            .get("elicitationId")
            .or_else(|| params.get("serverName"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        _ => params
            .get("itemId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
    }
}

fn unreachable_fallback() -> Value {
    serde_json::json!({ "answers": {} })
}
