//! Handlers for all 7 reverse Codex server-request approval and user-input methods
//! Hard-denies auto-approval whenever `read_only` or `interaction_mode == Plan` or sandbox is `readOnly`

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
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ApprovalPolicyContext {
    pub runtime_mode: RuntimeMode,
    pub interaction_mode: InteractionMode,
    pub read_only: bool,
    pub approval_policy: Option<String>,
    /// Names from this turn's injected server configuration only.
    pub trusted_mcp_servers: Vec<String>,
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
pub fn permissions_response_from_decision(
    decision: ApprovalDecision,
    permissions: &Value,
) -> Value {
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
    if params["mode"] == "url" || !params["url"].is_null() {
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
    resp.insert(
        String::from("action"),
        Value::String(String::from("accept")),
    );
    if let Some(p) = persist {
        resp.insert(String::from("_meta"), serde_json::json!({ "persist": p }));
    }
    if form.is_some() {
        resp.insert(String::from("content"), Value::Object(content));
    }
    Value::Object(resp)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpElicitationOption {
    pub decision: ApprovalDecision,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpElicitationDescriptor {
    pub app_name: Option<String>,
    pub options: Vec<McpElicitationOption>,
}

fn field_choices(field: &Value) -> impl Iterator<Item = &str> {
    let one_of = field["oneOf"].as_array();
    one_of
        .or_else(|| field["enum"].as_array())
        .into_iter()
        .flatten()
        .filter_map(move |v| {
            if one_of.is_some() {
                v["const"].as_str()
            } else {
                v.as_str()
            }
        })
}

fn persistence(lower: &str) -> Option<&'static str> {
    if lower.contains("session") {
        Some("session")
    } else if ["always", "permanent", "forever", "persistent"]
        .iter()
        .any(|s| lower.contains(s))
    {
        Some("always")
    } else {
        None
    }
}

fn supports_persistence(params: &Value, scope: &str) -> bool {
    let meta = &params["_meta"]["persist"];
    meta == scope
        || meta
            .as_array()
            .is_some_and(|values| values.iter().any(|v| v == scope))
        || params["requestedSchema"]["properties"]
            .as_object()
            .is_some_and(|props| {
                props.iter().any(|(key, field)| {
                    field_choices(field)
                        .any(|v| persistence(&v.to_ascii_lowercase()) == Some(scope))
                        || (scope == "always"
                            && field["type"] == "boolean"
                            && is_persistence_key(key, field))
                })
            })
}

pub fn describe_mcp_elicitation(params: &Value) -> McpElicitationDescriptor {
    use ApprovalDecision::{Accept, AcceptAlways, AcceptForSession, Cancel, Decline};
    let app_name = [
        &params["appName"],
        &params["_meta"]["appName"],
        &params["serverInfo"]["title"],
        &params["serverInfo"]["name"],
        &params["serverName"],
    ]
    .into_iter()
    .filter_map(Value::as_str)
    .map(str::trim)
    .find(|s| !s.is_empty())
    .map(str::to_owned);
    let option = |decision, label: &str| McpElicitationOption {
        decision,
        label: label.to_owned(),
    };
    let mut options = vec![option(Cancel, "Cancel"), option(Decline, "Decline")];
    let accepts = |d| to_mcp_elicitation_response(params, d)["action"] == "accept";
    if accepts(Accept) {
        for (scope, decision, label) in [
            ("session", AcceptForSession, "Always allow this session"),
            ("always", AcceptAlways, "Always allow"),
        ] {
            if supports_persistence(params, scope) && accepts(decision) {
                options.push(option(decision, label));
            }
        }
        options.push(option(Accept, "Allow once"));
    }
    McpElicitationDescriptor { app_name, options }
}

fn pick_elicitation_field_value(
    key: &str,
    field: &Value,
    decision: ApprovalDecision,
    persist: Option<&str>,
) -> Option<Value> {
    for opt in field_choices(field) {
        let lower = opt.to_ascii_lowercase();
        if persistence(&lower) == persist && (persist.is_some() || is_once_token(&lower)) {
            return Some(Value::String(opt.to_owned()));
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

/// An ordinary data field must never be filled by an approval or a default,
/// even for an injected server running in full-access mode.
pub fn needs_elicitation_input(params: &Value) -> bool {
    params["requestedSchema"]["properties"]
        .as_object()
        .is_some_and(|fields| {
            fields
                .iter()
                .any(|(key, field)| !approval_field(key, field))
        })
}

fn approval_field(key: &str, field: &Value) -> bool {
    let scope = matches!(
        key,
        "scope" | "persist" | "permission" | "decision" | "approval" | "choice"
    );
    scope && field_choices(field).any(|v| is_once_token(&v.to_ascii_lowercase()))
        || field["type"] == "boolean" && matches!(key, "persist" | "always" | "alwaysAllow")
}

/// A permission request with an extra comment field must still obey the sandbox policy.
pub fn permits_elicitation_input(params: &Value, ctx: &ApprovalPolicyContext) -> bool {
    if !needs_elicitation_input(params) || !params["url"].is_null() || params["mode"] == "url" {
        return false;
    }
    let restricted = ctx.read_only
        || ctx.interaction_mode == InteractionMode::Plan
        || ctx.runtime_mode == RuntimeMode::ApprovalRequired
        || ctx.sandbox_type.as_deref() == Some("readOnly");
    !restricted
        || (params["_meta"]["persist"].is_null()
            && params["requestedSchema"]["properties"]
                .as_object()
                .is_some_and(|fields| {
                    !fields.iter().any(|(key, field)| approval_field(key, field))
                }))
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
        if matches!(
            decision_override,
            Some(ApprovalDecision::Cancel | ApprovalDecision::Decline)
        ) || params["questions"]
            .as_array()
            .is_some_and(|qs| qs.iter().any(|q| q["isSecret"] == true))
        {
            return Ok(ReverseApprovalOutcome::Responded {
                method,
                response: serde_json::json!({"answers":{}}),
                auto_approved: false,
                hard_denied: false,
            });
        }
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

    if method == ApprovalRequestMethod::McpServerElicitationRequest {
        use ApprovalDecision::{Accept, AcceptForSession, Cancel, Decline};
        let reply = |response, auto_approved, hard_denied| ReverseApprovalOutcome::Responded {
            method,
            response,
            auto_approved,
            hard_denied,
        };
        if hard_denied && decision_override != Some(Cancel) {
            return Ok(reply(serde_json::json!({"action":"decline"}), false, true));
        }
        if needs_elicitation_input(params) && decision_override != Some(Decline) {
            // The live adapter handles supported data forms before this approval-only path.
            return Ok(reply(serde_json::json!({"action":"cancel"}), false, false));
        }
        let once = to_mcp_elicitation_response(params, Accept);
        if !hard_denied && decision_override != Some(Decline) && once["action"] != "accept" {
            return Ok(reply(serde_json::json!({"action":"cancel"}), false, false));
        }
        if let Some(decision) = decision_override {
            return Ok(reply(
                to_mcp_elicitation_response(params, decision),
                false,
                false,
            ));
        }
        if permits_auto_approval(ctx)
            && params["mode"] != "url"
            && params["serverName"]
                .as_str()
                .is_some_and(|name| ctx.trusted_mcp_servers.iter().any(|s| s == name))
        {
            if describe_mcp_elicitation(params)
                .options
                .iter()
                .any(|o| o.decision == AcceptForSession)
            {
                let session = to_mcp_elicitation_response(params, AcceptForSession);
                if session["action"] == "accept" {
                    return Ok(reply(session, true, false));
                }
            }
            if once["action"] == "accept" {
                return Ok(reply(once, true, false));
            }
        }
        return Ok(ReverseApprovalOutcome::NeedsUserInput {
            method,
            native_request_id: extract_request_id(method, params),
        });
    }

    let (decision, auto_approved) = match decision_override {
        Some(d) => (d, false),
        None if hard_denied => (ApprovalDecision::Decline, false),
        None if permits_auto_approval(ctx) => (ApprovalDecision::Accept, true),
        None => {
            return Ok(ReverseApprovalOutcome::NeedsUserInput {
                method,
                native_request_id: extract_request_id(method, params),
            });
        }
    };

    let effective = if hard_denied
        && matches!(
            decision,
            ApprovalDecision::Accept
                | ApprovalDecision::AcceptForSession
                | ApprovalDecision::AcceptAlways
        ) {
        ApprovalDecision::Decline
    } else {
        decision
    };
    let was_hard_denied =
        hard_denied && effective != decision || (hard_denied && decision_override.is_none());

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
