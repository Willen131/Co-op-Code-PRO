//! Outbound builders for Codex thread/turn RPCs and pre-registered pending turn correlation
//! Pending root turn is registered BEFORE `turn/start` is sent so early notifications correlate without race

use std::collections::HashMap;

use coop_primitives::{InteractionMode, RuntimeMode};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Runtime mode defaults matching `CodexAdapterV2.ts:797-845`.
#[derive(Debug, Clone, PartialEq)]
pub struct CodexRuntimeModeDefaults {
    pub approval_policy: Value,
    pub approvals_reviewer: &'static str,
    pub sandbox_policy: Value,
}

/// Maps Co-op `RuntimeMode` + `read_only` flag to Codex approval and sandbox policies.
pub fn codex_runtime_mode_defaults(
    runtime_mode: RuntimeMode,
    read_only: bool,
) -> CodexRuntimeModeDefaults {
    if read_only {
        return CodexRuntimeModeDefaults {
            approval_policy: Value::String(String::from("untrusted")),
            approvals_reviewer: "user",
            sandbox_policy: serde_json::json!({ "type": "readOnly" }),
        };
    }
    match runtime_mode {
        RuntimeMode::ApprovalRequired => CodexRuntimeModeDefaults {
            approval_policy: Value::String(String::from("untrusted")),
            approvals_reviewer: "user",
            sandbox_policy: serde_json::json!({ "type": "readOnly" }),
        },
        RuntimeMode::AutoAcceptEdits => CodexRuntimeModeDefaults {
            approval_policy: Value::String(String::from("on-request")),
            approvals_reviewer: "user",
            sandbox_policy: serde_json::json!({ "type": "workspaceWrite" }),
        },
        RuntimeMode::Auto => CodexRuntimeModeDefaults {
            approval_policy: Value::String(String::from("on-request")),
            approvals_reviewer: "auto_review",
            sandbox_policy: serde_json::json!({ "type": "workspaceWrite" }),
        },
        RuntimeMode::FullAccess => CodexRuntimeModeDefaults {
            approval_policy: serde_json::json!({
                "granular": {
                    "mcp_elicitations": true,
                    "request_permissions": false,
                    "rules": false,
                    "sandbox_approval": false,
                    "skill_approval": false,
                }
            }),
            approvals_reviewer: "user",
            sandbox_policy: serde_json::json!({ "type": "dangerFullAccess" }),
        },
    }
}

/// Non-generated `turn/start` extension field: `collaborationMode`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollaborationMode {
    pub mode: InteractionMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<CollaborationModeSettings>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollaborationModeSettings {
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
}

/// Non-generated `turn/start` extension field entry: `additionalContext[key]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdditionalContextEntry {
    pub kind: String,
    pub value: String,
}

impl AdditionalContextEntry {
    pub fn untrusted(value: impl Into<String>) -> Self {
        Self {
            kind: String::from("untrusted"),
            value: value.into(),
        }
    }
}

/// Non-generated `turn/start` extension field: `cyberAccessProgram`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CyberAccessProgram(pub Value);

/// Inputs for `thread/start`.
#[derive(Debug, Clone, Default)]
pub struct ThreadStartParamsInput {
    pub cwd: Option<String>,
    pub model: Option<String>,
    pub runtime_mode: RuntimeMode,
    pub interaction_mode: InteractionMode,
    pub read_only: bool,
    pub is_delegated_subagent: bool,
    pub approval_policy: Option<Value>,
    pub sandbox_policy: Option<Value>,
    pub mcp_servers: Option<Value>,
    pub extra: Map<String, Value>,
}

/// Inputs for `thread/resume`, supporting `mcp_servers` injection parity with `thread/start`.
#[derive(Debug, Clone, Default)]
pub struct ThreadResumeParamsInput {
    pub thread_id: String,
    pub cwd: Option<String>,
    pub model: Option<String>,
    pub approval_policy: Option<Value>,
    pub sandbox_policy: Option<Value>,
    pub mcp_servers: Option<Value>,
    pub extra: Map<String, Value>,
}

/// Builds Codex `mcp_servers` configuration entries for `coop-code` and optional `coop-code-direct`.
pub fn build_codex_mcp_server_config(
    endpoint: &str,
    bearer_token: Option<&str>,
    direct_only_tools: &[&str],
) -> Value {
    let mut base = Map::new();
    base.insert(String::from("url"), Value::String(endpoint.to_owned()));
    if let Some(token) = bearer_token.filter(|t| !t.trim().is_empty()) {
        base.insert(
            String::from("http_headers"),
            serde_json::json!({ "Authorization": format!("Bearer {token}") }),
        );
    }
    let mut servers = Map::new();
    if direct_only_tools.is_empty() {
        servers.insert(String::from("coop-code"), Value::Object(base));
    } else {
        let tools_json: Vec<Value> = direct_only_tools
            .iter()
            .map(|t| Value::String((*t).to_owned()))
            .collect();
        let mut primary = base.clone();
        primary.insert(
            String::from("disabled_tools"),
            Value::Array(tools_json.clone()),
        );
        servers.insert(String::from("coop-code"), Value::Object(primary));

        let mut direct = base;
        direct.insert(String::from("enabled_tools"), Value::Array(tools_json));
        direct.insert(
            String::from("omit_tools_from"),
            serde_json::json!(["code_mode", "deferred"]),
        );
        servers.insert(String::from("coop-code-direct"), Value::Object(direct));
    }
    Value::Object(servers)
}

/// Apply the same per-thread overrides to fresh and resumed Codex sessions.
pub fn apply_thread_config(obj: &mut Map<String, Value>, mcp_servers: Option<&Value>) {
    let mut config = match obj.remove("config") {
        Some(Value::Object(config)) => config,
        _ => Map::new(),
    };
    config.insert("tools.update_plan.enabled".into(), Value::Bool(true));
    // A per-thread override keeps older CLIs from failing on an unknown --enable flag.
    config.insert(
        "features.default_mode_request_user_input".into(),
        Value::Bool(true),
    );
    config.insert("mcp_optional_startup_grace_ms".into(), Value::from(10_000));
    config.insert(
        "features.concurrent_reasoning_summaries".into(),
        Value::Bool(true),
    );
    if let Some(servers) = mcp_servers {
        obj.insert("mcpServers".into(), servers.clone());
        inject_mcp_servers(&mut config, servers);
    }
    obj.insert("config".into(), Value::Object(config));
}

fn inject_mcp_servers(config: &mut Map<String, Value>, servers: &Value) {
    // Override individual servers so unrelated launch-time registrations survive.
    if let Some(map) = servers.as_object() {
        for (name, server) in map {
            config.insert(format!("mcp_servers.{name}"), server.clone());
        }
    }
}

/// Inputs for `turn/start`, including the 3 non-generated extension fields.
#[derive(Debug, Clone)]
pub struct TurnStartParamsInput {
    pub thread_id: String,
    pub input: Vec<Value>,
    pub cwd: Option<String>,
    pub model: Option<String>,
    pub summary: Option<String>,
    pub runtime_mode: RuntimeMode,
    pub interaction_mode: InteractionMode,
    pub read_only: bool,
    pub approval_policy: Option<Value>,
    pub sandbox_policy: Option<Value>,
    pub effort: Option<String>,
    pub service_tier: Option<String>,
    pub collaboration_mode: Option<CollaborationMode>,
    pub additional_context: Option<Map<String, Value>>,
    pub cyber_access_program: Option<CyberAccessProgram>,
}

/// Builds `thread/start` params with `threadSource: "subagent"` and read-only/plan overrides.
pub fn build_thread_start_params(input: &ThreadStartParamsInput) -> Value {
    let mut obj = Map::new();
    let defaults = codex_runtime_mode_defaults(input.runtime_mode, input.read_only);
    if let Some(cwd) = &input.cwd {
        obj.insert(String::from("cwd"), Value::String(cwd.clone()));
    }
    if let Some(model) = &input.model {
        obj.insert(String::from("model"), Value::String(model.clone()));
    }
    let approval = input
        .approval_policy
        .clone()
        .unwrap_or(defaults.approval_policy);
    obj.insert(String::from("approvalPolicy"), approval);
    let sandbox = if input.read_only || input.interaction_mode == InteractionMode::Plan {
        serde_json::json!({ "type": "readOnly" })
    } else {
        input
            .sandbox_policy
            .clone()
            .unwrap_or(defaults.sandbox_policy)
    };
    obj.insert(String::from("sandboxPolicy"), sandbox);
    if input.read_only || input.interaction_mode == InteractionMode::Plan {
        obj.insert(
            String::from("collaborationMode"),
            serde_json::json!({ "mode": "plan" }),
        );
    }
    if input.is_delegated_subagent {
        obj.insert(
            String::from("threadSource"),
            Value::String(String::from("subagent")),
        );
    }
    for (k, v) in &input.extra {
        obj.entry(k.clone()).or_insert_with(|| v.clone());
    }
    apply_thread_config(&mut obj, input.mcp_servers.as_ref());
    Value::Object(obj)
}

pub fn build_thread_resume_params(thread_id: &str, extra: &Map<String, Value>) -> Value {
    build_thread_resume_params_with_mcp(thread_id, None, extra)
}

/// Builds `thread/resume` params with optional `mcp_servers` injection (mirroring `thread/start`).
pub fn build_thread_resume_params_with_mcp(
    thread_id: &str,
    mcp_servers: Option<&Value>,
    extra: &Map<String, Value>,
) -> Value {
    let mut obj = extra.clone();
    obj.insert(String::from("threadId"), Value::String(thread_id.to_owned()));
    let servers = mcp_servers
        .or_else(|| extra.get("mcpServers"))
        .or_else(|| extra.get("mcp_servers"));
    apply_thread_config(&mut obj, servers);
    Value::Object(obj)
}

/// Builds `thread/resume` params from a typed `ThreadResumeParamsInput`.
pub fn build_thread_resume_params_from_input(input: &ThreadResumeParamsInput) -> Value {
    let mut obj = input.extra.clone();
    obj.insert(
        String::from("threadId"),
        Value::String(input.thread_id.clone()),
    );
    if let Some(cwd) = &input.cwd {
        obj.insert(String::from("cwd"), Value::String(cwd.clone()));
    }
    if let Some(model) = &input.model {
        obj.insert(String::from("model"), Value::String(model.clone()));
    }
    if let Some(approval) = &input.approval_policy {
        obj.insert(String::from("approvalPolicy"), approval.clone());
    }
    if let Some(sandbox) = &input.sandbox_policy {
        obj.insert(String::from("sandboxPolicy"), sandbox.clone());
    }
    apply_thread_config(&mut obj, input.mcp_servers.as_ref());
    Value::Object(obj)
}

pub fn build_thread_read_params(thread_id: &str, include_turns: bool) -> Value {
    serde_json::json!({
        "threadId": thread_id,
        "includeTurns": include_turns,
    })
}

pub fn build_thread_fork_params(
    thread_id: &str,
    last_turn_id: Option<&str>,
    extra: &Map<String, Value>,
) -> Value {
    let mut obj = extra.clone();
    obj.insert(String::from("threadId"), Value::String(thread_id.to_owned()));
    obj.insert(String::from("excludeTurns"), Value::Bool(true));
    if let Some(turn_id) = last_turn_id {
        obj.insert(String::from("lastTurnId"), Value::String(turn_id.to_owned()));
    }
    Value::Object(obj)
}

/// Builds `turn/start` params including `collaborationMode`, `additionalContext`, and `cyberAccessProgram`.
pub fn build_turn_start_params(input: &TurnStartParamsInput) -> Value {
    let mut obj = Map::new();
    let defaults = codex_runtime_mode_defaults(input.runtime_mode, input.read_only);
    obj.insert(
        String::from("threadId"),
        Value::String(input.thread_id.clone()),
    );
    obj.insert(String::from("input"), Value::Array(input.input.clone()));
    if let Some(cwd) = &input.cwd {
        obj.insert(String::from("cwd"), Value::String(cwd.clone()));
    }
    if let Some(model) = &input.model {
        obj.insert(String::from("model"), Value::String(model.clone()));
    }
    obj.insert(
        String::from("summary"),
        Value::String(input.summary.clone().unwrap_or_else(|| String::from("auto"))),
    );
    obj.insert(
        String::from("approvalsReviewer"),
        Value::String(defaults.approvals_reviewer.to_owned()),
    );
    let approval = input
        .approval_policy
        .clone()
        .unwrap_or(defaults.approval_policy);
    obj.insert(String::from("approvalPolicy"), approval);
    let sandbox = if input.read_only
        || input.interaction_mode == InteractionMode::Plan
        || input
            .collaboration_mode
            .as_ref()
            .is_some_and(|mode| mode.mode == InteractionMode::Plan)
    {
        serde_json::json!({ "type": "readOnly" })
    } else {
        input
            .sandbox_policy
            .clone()
            .unwrap_or(defaults.sandbox_policy)
    };
    obj.insert(String::from("sandboxPolicy"), sandbox);
    if let Some(effort) = &input.effort {
        obj.insert(String::from("effort"), Value::String(effort.clone()));
    }
    if let Some(tier) = &input.service_tier {
        obj.insert(String::from("serviceTier"), Value::String(tier.clone()));
    }
    if let Some(ctx) = &input.additional_context
        && !ctx.is_empty()
    {
        obj.insert(String::from("additionalContext"), Value::Object(ctx.clone()));
    }
    if let Some(cyber) = &input.cyber_access_program {
        obj.insert(String::from("cyberAccessProgram"), cyber.0.clone());
    }
    let mut collab_val = match &input.collaboration_mode {
        Some(cm) => serde_json::to_value(cm).unwrap_or_else(|_| {
            serde_json::json!({ "mode": input.interaction_mode.as_str() })
        }),
        None => {
            let mut settings = Map::new();
            if let Some(model) = &input.model {
                settings.insert(String::from("model"), Value::String(model.clone()));
            }
            if let Some(effort) = &input.effort {
                settings.insert(
                    String::from("reasoning_effort"),
                    Value::String(effort.clone()),
                );
            }
            serde_json::json!({
                "mode": input.interaction_mode.as_str(),
                "settings": Value::Object(settings),
            })
        }
    };
    if input.interaction_mode == InteractionMode::Plan {
        collab_val["mode"] = serde_json::json!("plan");
    }
    obj.insert(String::from("collaborationMode"), collab_val);
    Value::Object(obj)
}

/// Builds `turn/steer` params requiring `expectedTurnId` (`additionalContext` is excluded per wire spec).
pub fn build_turn_steer_params(
    thread_id: &str,
    expected_turn_id: &str,
    input: Vec<Value>,
) -> Value {
    serde_json::json!({
        "threadId": thread_id,
        "expectedTurnId": expected_turn_id,
        "input": input,
    })
}

/// Builds `turn/interrupt` params.
pub fn build_turn_interrupt_params(thread_id: &str, turn_id: &str) -> Value {
    serde_json::json!({
        "threadId": thread_id,
        "turnId": turn_id,
    })
}

/// Correlation record linking an app attempt/turn with its native Codex turn ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingTurnRecord {
    pub native_thread_id: String,
    pub app_turn_id: String,
    pub attempt_id: String,
    pub native_turn_id: Option<String>,
    pub completed: bool,
}

#[derive(Debug, Default)]
struct TrackerInner {
    pending_by_thread: HashMap<String, PendingTurnRecord>,
    active_by_native_turn: HashMap<String, PendingTurnRecord>,
    completed_by_native_turn: HashMap<String, PendingTurnRecord>,
}

/// Pre-registers pending root turns before `turn/start` is sent so early notifications correlate cleanly.
#[derive(Debug, Default)]
pub struct PendingTurnTracker {
    inner: Mutex<TrackerInner>,
}

impl PendingTurnTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_pending(
        &self,
        native_thread_id: impl Into<String>,
        app_turn_id: impl Into<String>,
        attempt_id: impl Into<String>,
    ) {
        let thread_id = native_thread_id.into();
        let record = PendingTurnRecord {
            native_thread_id: thread_id.clone(),
            app_turn_id: app_turn_id.into(),
            attempt_id: attempt_id.into(),
            native_turn_id: None,
            completed: false,
        };
        self.inner.lock().pending_by_thread.insert(thread_id, record);
    }

    pub fn on_turn_started(
        &self,
        native_thread_id: &str,
        native_turn_id: &str,
    ) -> Option<PendingTurnRecord> {
        let mut inner = self.inner.lock();
        if let Some(existing) = inner.active_by_native_turn.get(native_turn_id) {
            return Some(existing.clone());
        }
        if let Some(done) = inner.completed_by_native_turn.get(native_turn_id) {
            return Some(done.clone());
        }
        let mut record = inner.pending_by_thread.remove(native_thread_id)?;
        record.native_turn_id = Some(native_turn_id.to_owned());
        inner
            .active_by_native_turn
            .insert(native_turn_id.to_owned(), record.clone());
        Some(record)
    }

    pub fn on_turn_completed(
        &self,
        native_thread_id: &str,
        native_turn_id: &str,
    ) -> Option<PendingTurnRecord> {
        let mut inner = self.inner.lock();
        let mut record = if let Some(existing) = inner.active_by_native_turn.remove(native_turn_id) {
            existing
        } else {
            inner.pending_by_thread.remove(native_thread_id)?
        };
        record.native_turn_id = Some(native_turn_id.to_owned());
        record.completed = true;
        inner
            .completed_by_native_turn
            .insert(native_turn_id.to_owned(), record.clone());
        Some(record)
    }

    pub fn on_turn_start_reply(
        &self,
        native_thread_id: &str,
        native_turn_id: &str,
    ) -> Option<PendingTurnRecord> {
        let mut inner = self.inner.lock();
        if let Some(existing) = inner.active_by_native_turn.get(native_turn_id) {
            return Some(existing.clone());
        }
        if let Some(done) = inner.completed_by_native_turn.get(native_turn_id) {
            return Some(done.clone());
        }
        let mut record = inner.pending_by_thread.remove(native_thread_id)?;
        record.native_turn_id = Some(native_turn_id.to_owned());
        inner
            .active_by_native_turn
            .insert(native_turn_id.to_owned(), record.clone());
        Some(record)
    }

    pub fn active_turn(&self, native_turn_id: &str) -> Option<PendingTurnRecord> {
        self.inner
            .lock()
            .active_by_native_turn
            .get(native_turn_id)
            .cloned()
    }
}
