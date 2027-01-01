//! `ProviderDriver` implementation for `codex` with capability metadata and event normalization
//! Preserves unknown JSON fields via `extra` on every emitted event

use coop_primitives::{ProviderThreadId, ProviderTurnId, ThreadId, TurnItemId};
use coop_provider_core::{
    ApprovalCapabilities, CheckpointCapabilities, ContextCapabilities,
    DIAGNOSTIC_FRAME_DEFAULT_MAX_BYTES, DiagnosticLogLevel, IdentityCapabilities,
    NativeRefStrength, PlanningCapabilities, ProviderAdapterEvent, ProviderAvailabilitySnapshot,
    ProviderCapabilities, ProviderCoreError, ProviderDriver, ProviderDriverMetadata,
    ProviderFailure, ProviderFailureClass, RuntimePolicyCapabilities, RuntimePolicyEnforcement,
    SessionCapabilities, StreamingCapabilities, SubagentCapabilities, TerminalStatusQuality,
    ThreadCapabilities, ThreadDisposition, ToolCapabilities, TurnCapabilities,
    TurnTerminalSuccessStatus, summarize_diagnostic_frame,
};
use serde_json::{Map, Value};

pub const CODEX_DRIVER_KIND: &str = "codex";
pub const CODEX_DISPLAY_NAME: &str = "Codex";

/// Exact capability matrix matching `CodexProviderCapabilitiesV2` (`CodexAdapterV2.ts:292-387`).
pub fn codex_capabilities() -> ProviderCapabilities {
    ProviderCapabilities {
        sessions: SessionCapabilities {
            supports_multiple_provider_threads_per_session: true,
            supports_model_switch_in_session: true,
            supports_provider_switching_via_handoff: true,
            supports_runtime_mode_switch_in_session: true,
            pending_requests_survive_restart: false,
        },
        threads: ThreadCapabilities {
            can_create_empty_thread: true,
            can_read_thread_snapshot: true,
            can_rollback_thread: true,
            can_fork_thread: true,
            can_fork_from_turn: true,
            can_fork_while_source_running: Some(true),
            can_fork_from_subagent_thread: true,
            exposes_native_thread_id: true,
        },
        turns: TurnCapabilities {
            supports_native_goals: None,
            exposes_native_turn_id: true,
            emits_turn_started: true,
            emits_turn_completed: true,
            supports_interrupt: true,
            supports_native_resume: Some(true),
            supports_active_steering: true,
            active_steering_interrupts_tools: None,
            active_steering_accepts_attachments: None,
            active_steering_during_compaction: Some(true),
            supports_steering_by_interrupt_restart: true,
            supports_queued_messages: true,
            terminal_status_quality: TerminalStatusQuality::Strong,
        },
        streaming: StreamingCapabilities {
            streams_assistant_text: true,
            streams_reasoning: true,
            streams_tool_output: true,
            streams_plan_text: true,
            emits_message_completed: true,
        },
        tools: ToolCapabilities {
            exposes_tool_item_ids: true,
            emits_tool_started: true,
            emits_tool_completed: true,
            emits_tool_output: true,
            supports_mcp_tools: true,
            supports_dynamic_tool_callbacks: true,
        },
        approvals: ApprovalCapabilities {
            supports_command_approval: true,
            supports_file_read_approval: true,
            supports_file_change_approval: true,
            supports_apply_patch_approval: true,
            approvals_have_native_request_ids: true,
            approval_callbacks_are_live_only: true,
            approvals_can_originate_from_subagents: true,
        },
        planning: PlanningCapabilities {
            emits_plan_updated: true,
            emits_todo_list: true,
            emits_proposed_plan: true,
            supports_structured_questions: true,
            plan_deltas_have_item_ids: true,
        },
        subagents: SubagentCapabilities {
            supports_subagents: true,
            exposes_subagent_thread_ids: true,
            emits_subagent_lifecycle: true,
            can_wait_for_subagents: true,
            can_close_subagents: true,
            can_fork_subagent_thread: true,
        },
        context: ContextCapabilities {
            accepts_system_context: true,
            accepts_developer_context: true,
            accepts_synthetic_user_context: true,
            can_generate_summaries: true,
            can_consume_handoff_summaries: true,
            supports_delta_handoff: true,
            supports_full_thread_handoff: true,
            max_recommended_handoff_chars: None,
        },
        checkpointing: CheckpointCapabilities {
            app_can_checkpoint_filesystem: true,
            supports_nested_checkpoint_scopes: true,
            provider_can_rollback_conversation: true,
            provider_rollback_returns_snapshot: true,
            provider_can_read_conversation_snapshot: true,
        },
        identity: IdentityCapabilities {
            native_thread_ids: NativeRefStrength::Strong,
            native_turn_ids: NativeRefStrength::Strong,
            native_item_ids: NativeRefStrength::Strong,
            native_request_ids: NativeRefStrength::Strong,
        },
        runtime_policy: RuntimePolicyCapabilities {
            enforcement: RuntimePolicyEnforcement::Native,
        },
    }
}

/// Native Codex `app-server` driver implementing [`ProviderDriver`].
#[derive(Debug, Clone)]
pub struct CodexDriver {
    metadata: ProviderDriverMetadata,
    available: bool,
    reason: Option<String>,
    models: Vec<String>,
}

impl Default for CodexDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl CodexDriver {
    pub fn new() -> Self {
        Self {
            metadata: ProviderDriverMetadata {
                driver_kind: CODEX_DRIVER_KIND,
                display_name: CODEX_DISPLAY_NAME,
                supports_usage: true,
                capabilities: codex_capabilities(),
            },
            available: false,
            reason: Some(String::from("codex CLI availability has not been probed")),
            models: Vec::new(),
        }
    }

    pub fn with_availability(
        mut self,
        available: bool,
        reason: Option<String>,
        models: Vec<String>,
    ) -> Self {
        self.available = available;
        self.reason = reason;
        self.models = models;
        self
    }
}

impl ProviderDriver for CodexDriver {
    fn metadata(&self) -> &ProviderDriverMetadata {
        &self.metadata
    }

    fn probe_availability(&self) -> ProviderAvailabilitySnapshot {
        ProviderAvailabilitySnapshot {
            driver_kind: String::from(CODEX_DRIVER_KIND),
            available: self.available,
            reason: self.reason.clone(),
            models: self.models.clone(),
        }
    }

    fn normalize_raw_frame(
        &self,
        raw: &Value,
    ) -> Result<Vec<ProviderAdapterEvent>, ProviderCoreError> {
        let Some(obj) = raw.as_object() else {
            return Err(ProviderCoreError::MalformedFrame {
                driver: String::from(CODEX_DRIVER_KIND),
                reason: String::from("expected JSON object frame"),
            });
        };
        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            return Ok(vec![diagnostic_event("non-notification frame", raw, obj)]);
        };
        let params = obj.get("params").and_then(Value::as_object);
        let extra = collect_extra(obj, params);

        let event = match method {
            "item/started" | "item/completed" => normalize_item_lifecycle(method, params, extra),
            "item/agentMessage/delta" => normalize_agent_message_delta(params, extra),
            "item/reasoning/delta"
            | "item/reasoning/summaryTextDelta"
            | "item/reasoning/textDelta"
            | "item/reasoning/summaryPartAdded" => normalize_reasoning_delta(method, params, extra),
            "item/plan/delta" | "turn/plan/updated" => normalize_plan_delta(method, params, extra),
            "item/commandExecution/outputDelta" => normalize_command_output_delta(params, extra),
            "item/fileChange/outputDelta"
            | "item/mcpToolCall/progress"
            | "item/toolCall/outputDelta" => normalize_tool_delta(method, params, extra),
            "turn/started" => normalize_turn_started(params, extra),
            "turn/completed" => normalize_turn_completed(params, extra),
            other => diagnostic_event(other, raw, &extra),
        };
        Ok(vec![event])
    }
}

fn collect_extra(
    envelope: &Map<String, Value>,
    params: Option<&Map<String, Value>>,
) -> Map<String, Value> {
    let mut extra = Map::new();
    for (k, v) in envelope {
        if k != "method" && k != "params" {
            extra.insert(k.clone(), v.clone());
        }
    }
    if let Some(p) = params {
        for (k, v) in p {
            if !matches!(
                k.as_str(),
                "threadId" | "turnId" | "itemId" | "item" | "turn" | "delta"
            ) {
                extra.insert(k.clone(), v.clone());
            }
        }
    }
    extra
}

fn diagnostic_event(
    message: &str,
    raw: &Value,
    extra: &Map<String, Value>,
) -> ProviderAdapterEvent {
    ProviderAdapterEvent::DiagnosticLog {
        driver: String::from(CODEX_DRIVER_KIND),
        level: DiagnosticLogLevel::Debug,
        message: message.to_owned(),
        frame: Some(summarize_diagnostic_frame(
            raw,
            DIAGNOSTIC_FRAME_DEFAULT_MAX_BYTES,
        )),
        extra: extra.clone(),
    }
}

fn normalize_item_lifecycle(
    method: &str,
    params: Option<&Map<String, Value>>,
    mut extra: Map<String, Value>,
) -> ProviderAdapterEvent {
    let phase = if method == "item/started" {
        "started"
    } else {
        "completed"
    };
    extra.insert(String::from("method"), Value::String(method.to_owned()));
    extra.insert(String::from("phase"), Value::String(phase.to_owned()));
    let mut item_obj = params
        .and_then(|p| p.get("item"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Some(p) = params {
        if let Some(tid) = p.get("threadId") {
            item_obj
                .entry(String::from("threadId"))
                .or_insert_with(|| tid.clone());
        }
        if let Some(turn_id) = p.get("turnId") {
            item_obj
                .entry(String::from("turnId"))
                .or_insert_with(|| turn_id.clone());
        }
    }
    ProviderAdapterEvent::TurnItemUpdated {
        driver: String::from(CODEX_DRIVER_KIND),
        turn_item: Value::Object(item_obj),
        session_scoped: None,
        extra,
    }
}

fn normalize_agent_message_delta(
    params: Option<&Map<String, Value>>,
    mut extra: Map<String, Value>,
) -> ProviderAdapterEvent {
    extra.insert(
        String::from("method"),
        Value::String(String::from("item/agentMessage/delta")),
    );
    let mut message = Map::new();
    if let Some(p) = params {
        for key in ["threadId", "turnId", "itemId", "delta"] {
            if let Some(val) = p.get(key) {
                message.insert(key.to_owned(), val.clone());
            }
        }
    }
    ProviderAdapterEvent::MessageUpdated {
        driver: String::from(CODEX_DRIVER_KIND),
        message: Value::Object(message),
        extra,
    }
}

fn normalize_reasoning_delta(
    method: &str,
    params: Option<&Map<String, Value>>,
    mut extra: Map<String, Value>,
) -> ProviderAdapterEvent {
    extra.insert(String::from("method"), Value::String(method.to_owned()));
    let mut turn_item = Map::new();
    turn_item.insert(
        String::from("type"),
        Value::String(String::from("reasoning")),
    );
    let part = match method {
        "item/reasoning/summaryTextDelta" | "item/reasoning/summaryPartAdded" => "summary",
        _ => "content",
    };
    turn_item.insert(String::from("part"), Value::String(part.to_owned()));
    if let Some(p) = params {
        for key in [
            "threadId",
            "turnId",
            "itemId",
            "delta",
            "summaryIndex",
            "contentIndex",
        ] {
            if let Some(val) = p.get(key) {
                turn_item.insert(key.to_owned(), val.clone());
            }
        }
    }
    ProviderAdapterEvent::TurnItemUpdated {
        driver: String::from(CODEX_DRIVER_KIND),
        turn_item: Value::Object(turn_item),
        session_scoped: None,
        extra,
    }
}

fn normalize_tool_delta(
    method: &str,
    params: Option<&Map<String, Value>>,
    mut extra: Map<String, Value>,
) -> ProviderAdapterEvent {
    extra.insert(String::from("method"), Value::String(method.to_owned()));
    let tool_type = match method {
        "item/fileChange/outputDelta" => "fileChange",
        "item/mcpToolCall/progress" => "mcpToolCall",
        _ => "toolCall",
    };
    let mut turn_item = Map::new();
    turn_item.insert(String::from("type"), Value::String(tool_type.to_owned()));
    if let Some(p) = params {
        for key in [
            "threadId", "turnId", "itemId", "delta", "message", "progress",
        ] {
            if let Some(val) = p.get(key) {
                turn_item.insert(key.to_owned(), val.clone());
            }
        }
    }
    ProviderAdapterEvent::TurnItemUpdated {
        driver: String::from(CODEX_DRIVER_KIND),
        turn_item: Value::Object(turn_item),
        session_scoped: None,
        extra,
    }
}

fn normalize_plan_delta(
    method: &str,
    params: Option<&Map<String, Value>>,
    mut extra: Map<String, Value>,
) -> ProviderAdapterEvent {
    extra.insert(String::from("method"), Value::String(method.to_owned()));
    let mut plan = Map::new();
    if let Some(p) = params {
        for key in [
            "threadId",
            "turnId",
            "itemId",
            "delta",
            "plan",
            "explanation",
        ] {
            if let Some(val) = p.get(key) {
                plan.insert(key.to_owned(), val.clone());
            }
        }
    }
    ProviderAdapterEvent::PlanUpdated {
        driver: String::from(CODEX_DRIVER_KIND),
        observed_at: None,
        plan: Value::Object(plan),
        extra,
    }
}

fn normalize_command_output_delta(
    params: Option<&Map<String, Value>>,
    mut extra: Map<String, Value>,
) -> ProviderAdapterEvent {
    extra.insert(
        String::from("method"),
        Value::String(String::from("item/commandExecution/outputDelta")),
    );
    let thread_str = params
        .and_then(|p| p.get("threadId"))
        .and_then(Value::as_str)
        .unwrap_or("unknown-thread");
    let item_str = params
        .and_then(|p| p.get("itemId"))
        .and_then(Value::as_str)
        .unwrap_or("unknown-item");
    let chunk = params
        .and_then(|p| p.get("delta"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let (Ok(thread_id), Ok(item_id)) = (ThreadId::new(thread_str), TurnItemId::new(item_str))
    else {
        return ProviderAdapterEvent::DiagnosticLog {
            driver: String::from(CODEX_DRIVER_KIND),
            level: DiagnosticLogLevel::Warn,
            message: String::from("item/commandExecution/outputDelta missing valid IDs"),
            frame: None,
            extra,
        };
    };
    if let Some(turn_id) = params.and_then(|p| p.get("turnId")) {
        extra.insert(String::from("turnId"), turn_id.clone());
    }
    ProviderAdapterEvent::CommandOutputDelta {
        driver: String::from(CODEX_DRIVER_KIND),
        thread_id,
        item_id,
        chunk,
        extra,
    }
}

fn normalize_turn_started(
    params: Option<&Map<String, Value>>,
    mut extra: Map<String, Value>,
) -> ProviderAdapterEvent {
    extra.insert(
        String::from("method"),
        Value::String(String::from("turn/started")),
    );
    let thread_id = params
        .and_then(|p| p.get("threadId"))
        .and_then(Value::as_str)
        .and_then(|s| ThreadId::new(s).ok());
    let mut provider_turn = params
        .and_then(|p| p.get("turn"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Some(tid) = params.and_then(|p| p.get("threadId")) {
        provider_turn
            .entry(String::from("threadId"))
            .or_insert_with(|| tid.clone());
    }
    ProviderAdapterEvent::ProviderTurnUpdated {
        driver: String::from(CODEX_DRIVER_KIND),
        thread_id,
        provider_turn: Value::Object(provider_turn),
        retained_runtime_request_ids: None,
        extra,
    }
}

fn normalize_turn_completed(
    params: Option<&Map<String, Value>>,
    mut extra: Map<String, Value>,
) -> ProviderAdapterEvent {
    extra.insert(
        String::from("method"),
        Value::String(String::from("turn/completed")),
    );
    let turn_obj = params
        .and_then(|p| p.get("turn"))
        .and_then(Value::as_object);
    let thread_str = params
        .and_then(|p| p.get("threadId"))
        .and_then(Value::as_str)
        .unwrap_or("unknown-thread");
    let turn_str = turn_obj
        .and_then(|t| t.get("id"))
        .and_then(Value::as_str)
        .or_else(|| params.and_then(|p| p.get("turnId")).and_then(Value::as_str))
        .unwrap_or("unknown-turn");
    let (Ok(provider_thread_id), Ok(provider_turn_id)) = (
        ProviderThreadId::new(thread_str),
        ProviderTurnId::new(turn_str),
    ) else {
        return ProviderAdapterEvent::DiagnosticLog {
            driver: String::from(CODEX_DRIVER_KIND),
            level: DiagnosticLogLevel::Warn,
            message: String::from("turn/completed missing valid IDs"),
            frame: None,
            extra,
        };
    };
    let status = turn_obj
        .and_then(|t| t.get("status"))
        .and_then(Value::as_str)
        .unwrap_or("completed");
    let error_obj = turn_obj.and_then(|t| t.get("error"));
    if status == "failed" || status == "error" || error_obj.is_some_and(|v| !v.is_null()) {
        let message = error_obj
            .and_then(|e| {
                e.as_str()
                    .or_else(|| e.get("message").and_then(Value::as_str))
            })
            .unwrap_or("codex turn failed")
            .to_owned();
        let code = error_obj
            .and_then(|e| {
                e.get("code")
                    .and_then(Value::as_str)
                    .or_else(|| e.get("codexErrorInfo").and_then(Value::as_str))
            })
            .map(str::to_owned);
        return ProviderAdapterEvent::TurnTerminalFailed {
            driver: String::from(CODEX_DRIVER_KIND),
            provider_thread_id,
            provider_turn_id,
            run_ordinal: 0,
            failure_item_ordinal: 0,
            failure: ProviderFailure {
                class: ProviderFailureClass::ProviderError,
                message,
                code,
                retryable: None,
                reset_at: None,
            }
            .classify(error_obj.unwrap_or(&Value::Null)),
            retry: None,
            retry_started_at: None,
            thread_disposition: ThreadDisposition::Reusable,
            child_turns_continue: None,
            retained_runtime_request_ids: None,
            extra,
        };
    }
    let terminal_status = match status {
        "interrupted" => TurnTerminalSuccessStatus::Interrupted,
        "cancelled" | "canceled" => TurnTerminalSuccessStatus::Cancelled,
        _ => TurnTerminalSuccessStatus::Completed,
    };
    let reason = turn_obj
        .and_then(|t| t.get("reason"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    if let Some(turn_val) = params.and_then(|p| p.get("turn")) {
        extra.insert(String::from("turn"), turn_val.clone());
    }
    ProviderAdapterEvent::TurnTerminalCompleted {
        driver: String::from(CODEX_DRIVER_KIND),
        provider_thread_id,
        provider_turn_id,
        run_ordinal: 0,
        status: terminal_status,
        reason,
        thread_disposition: ThreadDisposition::Reusable,
        retained_runtime_request_ids: None,
        extra,
    }
}
