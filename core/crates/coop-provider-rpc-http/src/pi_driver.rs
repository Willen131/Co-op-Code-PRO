//! `PiProviderDriver` and stateful `contentIndex` streaming event normalizer for Pi RPC
//! `text_start`/`thinking_start` reset incomplete prior buffers on reconnect

use std::collections::HashMap;

use coop_primitives::{ProviderThreadId, ProviderTurnId, ThreadId};
use coop_provider_core::{
    ApprovalCapabilities, CheckpointCapabilities, ContextCapabilities,
    DIAGNOSTIC_FRAME_DEFAULT_MAX_BYTES, DiagnosticLogLevel, IdentityCapabilities,
    NativeRefStrength, PlanningCapabilities, ProviderAdapterEvent, ProviderAvailabilitySnapshot,
    ProviderCapabilities, ProviderCoreError, ProviderDriver, ProviderDriverMetadata,
    RuntimePolicyCapabilities, RuntimePolicyEnforcement, SessionCapabilities,
    StreamingCapabilities, SubagentCapabilities, TerminalStatusQuality, ThreadCapabilities,
    ThreadDisposition, ToolCapabilities, TurnCapabilities, TurnTerminalSuccessStatus,
    summarize_diagnostic_frame,
};
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::pi_rpc::PI_DRIVER_KIND;
use crate::sse::{json_non_empty_str, json_str, make_diagnostic, make_extra_with_event};

#[derive(Debug, Clone)]
struct PiStreamItem {
    kind: &'static str,
    text: String,
    completed: bool,
}

/// Tracks active `contentIndex` buffers across Pi `message_update` streaming deltas.
#[derive(Debug, Default)]
pub struct PiStreamState {
    items: HashMap<u64, PiStreamItem>,
}

impl PiStreamState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }

    fn apply_assistant_delta(&mut self, delta: &Value) -> Option<Value> {
        let delta_type = json_str(delta, "type")?;
        let content_index = delta
            .get("contentIndex")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let delta_text = json_str(delta, "delta").unwrap_or("");

        match delta_type {
            "text_start" | "thinking_start" => {
                let kind = if delta_type == "text_start" {
                    "assistant_message"
                } else {
                    "reasoning"
                };
                // Reconnects re-emit *_start for the same contentIndex; abandon incomplete text.
                self.items.insert(
                    content_index,
                    PiStreamItem {
                        kind,
                        text: String::new(),
                        completed: false,
                    },
                );
                Some(json!({
                    "contentIndex": content_index,
                    "phase": "start",
                    "kind": kind,
                    "text": "",
                    "completed": false,
                }))
            }
            "text_delta" | "thinking_delta" => {
                let kind = if delta_type == "text_delta" {
                    "assistant_message"
                } else {
                    "reasoning"
                };
                let item = self.items.entry(content_index).or_insert(PiStreamItem {
                    kind,
                    text: String::new(),
                    completed: false,
                });
                item.kind = kind;
                item.text.push_str(delta_text);
                Some(json!({
                    "contentIndex": content_index,
                    "phase": "delta",
                    "kind": item.kind,
                    "delta": delta_text,
                    "text": item.text,
                    "completed": false,
                }))
            }
            "text_end" | "thinking_end" => {
                let kind = if delta_type == "text_end" {
                    "assistant_message"
                } else {
                    "reasoning"
                };
                let final_override =
                    json_str(delta, "content").or_else(|| json_str(delta, "thinking"));
                let item = self.items.entry(content_index).or_insert(PiStreamItem {
                    kind,
                    text: String::new(),
                    completed: false,
                });
                item.kind = kind;
                if let Some(full) = final_override {
                    item.text = full.to_owned();
                }
                item.completed = true;
                Some(json!({
                    "contentIndex": content_index,
                    "phase": "end",
                    "kind": item.kind,
                    "text": item.text,
                    "completed": true,
                }))
            }
            _ => None,
        }
    }
}

/// Builds the canonical 12-group capability declaration for Pi RPC.
pub fn pi_capabilities() -> ProviderCapabilities {
    ProviderCapabilities {
        sessions: SessionCapabilities {
            supports_multiple_provider_threads_per_session: false,
            supports_model_switch_in_session: true,
            supports_provider_switching_via_handoff: true,
            supports_runtime_mode_switch_in_session: false,
            pending_requests_survive_restart: false,
        },
        threads: ThreadCapabilities {
            can_create_empty_thread: true,
            can_read_thread_snapshot: true,
            can_rollback_thread: true,
            can_fork_thread: true,
            can_fork_from_turn: true,
            can_fork_while_source_running: Some(false),
            can_fork_from_subagent_thread: false,
            exposes_native_thread_id: true,
        },
        turns: TurnCapabilities {
            supports_native_goals: Some(false),
            exposes_native_turn_id: false,
            emits_turn_started: true,
            emits_turn_completed: true,
            supports_interrupt: true,
            supports_native_resume: Some(true),
            supports_active_steering: true,
            active_steering_interrupts_tools: Some(false),
            active_steering_accepts_attachments: Some(false),
            active_steering_during_compaction: Some(false),
            supports_steering_by_interrupt_restart: false,
            supports_queued_messages: true,
            terminal_status_quality: TerminalStatusQuality::Weak,
        },
        streaming: StreamingCapabilities {
            streams_assistant_text: true,
            streams_reasoning: true,
            streams_tool_output: true,
            streams_plan_text: false,
            emits_message_completed: true,
        },
        tools: ToolCapabilities {
            exposes_tool_item_ids: true,
            emits_tool_started: true,
            emits_tool_completed: true,
            emits_tool_output: true,
            supports_mcp_tools: true,
            supports_dynamic_tool_callbacks: false,
        },
        approvals: ApprovalCapabilities {
            supports_command_approval: true,
            supports_file_read_approval: false,
            supports_file_change_approval: true,
            supports_apply_patch_approval: false,
            approvals_have_native_request_ids: true,
            approval_callbacks_are_live_only: true,
            approvals_can_originate_from_subagents: false,
        },
        planning: PlanningCapabilities {
            emits_plan_updated: false,
            emits_todo_list: false,
            emits_proposed_plan: false,
            supports_structured_questions: true,
            plan_deltas_have_item_ids: false,
        },
        subagents: SubagentCapabilities {
            supports_subagents: false,
            exposes_subagent_thread_ids: false,
            emits_subagent_lifecycle: false,
            can_wait_for_subagents: false,
            can_close_subagents: false,
            can_fork_subagent_thread: false,
        },
        context: ContextCapabilities {
            accepts_system_context: false,
            accepts_developer_context: false,
            accepts_synthetic_user_context: false,
            can_generate_summaries: true,
            can_consume_handoff_summaries: true,
            supports_delta_handoff: false,
            supports_full_thread_handoff: true,
            max_recommended_handoff_chars: None,
        },
        checkpointing: CheckpointCapabilities {
            app_can_checkpoint_filesystem: true,
            supports_nested_checkpoint_scopes: false,
            provider_can_rollback_conversation: true,
            provider_rollback_returns_snapshot: true,
            provider_can_read_conversation_snapshot: true,
        },
        identity: IdentityCapabilities {
            native_thread_ids: NativeRefStrength::Weak,
            native_turn_ids: NativeRefStrength::None,
            native_item_ids: NativeRefStrength::Weak,
            native_request_ids: NativeRefStrength::Strong,
        },
        runtime_policy: RuntimePolicyCapabilities {
            enforcement: RuntimePolicyEnforcement::ClientBoundary,
        },
    }
}

fn parse_provider_thread(driver: &str, raw: &Value) -> Result<ProviderThreadId, ProviderCoreError> {
    let candidate = json_non_empty_str(raw, "sessionId")
        .or_else(|| json_non_empty_str(raw, "sessionID"))
        .unwrap_or("pi-session");
    ProviderThreadId::new(candidate).map_err(|err| ProviderCoreError::MalformedFrame {
        driver: driver.to_owned(),
        reason: err.to_string(),
    })
}

fn parse_provider_turn(
    driver: &str,
    raw: &Value,
    fallback: &str,
) -> Result<ProviderTurnId, ProviderCoreError> {
    let candidate = json_non_empty_str(raw, "turnId")
        .or_else(|| json_non_empty_str(raw, "id"))
        .unwrap_or(fallback);
    ProviderTurnId::new(candidate).map_err(|err| ProviderCoreError::MalformedFrame {
        driver: driver.to_owned(),
        reason: err.to_string(),
    })
}

/// Normalizes a decoded Pi RPC JSON event frame into `ProviderAdapterEvent`s.
pub fn normalize_pi_event(
    driver: &str,
    raw: &Value,
    stream_state: &mut PiStreamState,
) -> Result<Vec<ProviderAdapterEvent>, ProviderCoreError> {
    let event_type =
        json_non_empty_str(raw, "type").ok_or_else(|| ProviderCoreError::MalformedFrame {
            driver: driver.to_owned(),
            reason: "Pi RPC frame missing non-empty `type`".to_owned(),
        })?;
    let extra = make_extra_with_event(event_type, raw);
    let event = match event_type {
        "agent_start" => ProviderAdapterEvent::ProviderTurnUpdated {
            driver: driver.to_owned(),
            thread_id: json_non_empty_str(raw, "sessionId").and_then(|s| ThreadId::new(s).ok()),
            provider_turn: json!({ "eventType": "agent_start", "payload": raw }),
            retained_runtime_request_ids: None,
            extra,
        },
        "agent_settled" if raw["aborted"] != true && !raw["error"].is_null() => {
            let message = raw["error"]["message"]
                .as_str()
                .or_else(|| raw["error"].as_str())
                .unwrap_or("Pi turn failed");
            ProviderAdapterEvent::TurnTerminalFailed {
                driver: driver.to_owned(),
                provider_thread_id: parse_provider_thread(driver, raw)?,
                provider_turn_id: parse_provider_turn(driver, raw, "settled")?,
                run_ordinal: 0,
                failure_item_ordinal: 0,
                failure: coop_provider_core::ProviderFailure::from_error(raw, message),
                retry: None,
                retry_started_at: None,
                thread_disposition: ThreadDisposition::Reusable,
                child_turns_continue: None,
                retained_runtime_request_ids: None,
                extra,
            }
        }
        "agent_settled" => {
            let aborted = raw.get("aborted").and_then(Value::as_bool) == Some(true);
            ProviderAdapterEvent::TurnTerminalCompleted {
                driver: driver.to_owned(),
                provider_thread_id: parse_provider_thread(driver, raw)?,
                provider_turn_id: parse_provider_turn(driver, raw, "settled")?,
                run_ordinal: 0,
                status: if aborted {
                    TurnTerminalSuccessStatus::Interrupted
                } else {
                    TurnTerminalSuccessStatus::Completed
                },
                reason: Some(if aborted { "aborted" } else { "agent_settled" }.to_owned()),
                thread_disposition: ThreadDisposition::Reusable,
                retained_runtime_request_ids: None,
                extra,
            }
        }
        "message_start" | "message_end" => ProviderAdapterEvent::MessageUpdated {
            driver: driver.to_owned(),
            message: raw.clone(),
            extra,
        },
        "message_update" => {
            let assistant_event = raw.get("assistantMessageEvent").unwrap_or(&Value::Null);
            let projected = stream_state
                .apply_assistant_delta(assistant_event)
                .unwrap_or_else(|| json!({ "assistantMessageEvent": assistant_event }));
            ProviderAdapterEvent::TurnItemUpdated {
                driver: driver.to_owned(),
                turn_item: projected,
                session_scoped: Some(false),
                extra,
            }
        }
        "tool_execution_start"
        | "tool_execution_update"
        | "tool_execution_end"
        | "compaction_start"
        | "compaction_end"
        | "auto_retry_start"
        | "auto_retry_end" => ProviderAdapterEvent::TurnItemUpdated {
            driver: driver.to_owned(),
            turn_item: raw.clone(),
            session_scoped: Some(false),
            extra,
        },
        "extension_ui_request" => {
            let method = json_str(raw, "method").unwrap_or("unknown");
            let kind = if method == "confirm" {
                "command"
            } else {
                "user_input"
            };
            ProviderAdapterEvent::RuntimeRequestUpdated {
                driver: driver.to_owned(),
                thread_id: json_non_empty_str(raw, "sessionId").and_then(|s| ThreadId::new(s).ok()),
                runtime_request: json!({
                    "kind": kind,
                    "method": method,
                    "id": raw.get("id"),
                    "title": raw.get("title"),
                    "message": raw.get("message"),
                    "options": raw.get("options"),
                    "timeout": raw.get("timeout"),
                }),
                extra,
            }
        }
        "extension_error" => make_diagnostic(
            driver,
            DiagnosticLogLevel::Error,
            json_str(raw, "error").unwrap_or("Pi extension error"),
            Some(summarize_diagnostic_frame(
                raw,
                DIAGNOSTIC_FRAME_DEFAULT_MAX_BYTES,
            )),
        ),
        other => make_diagnostic(
            driver,
            DiagnosticLogLevel::Debug,
            format!("Unmapped Pi RPC record `{other}`"),
            Some(summarize_diagnostic_frame(
                raw,
                DIAGNOSTIC_FRAME_DEFAULT_MAX_BYTES,
            )),
        ),
    };
    Ok(vec![event])
}

/// `ProviderDriver` implementation for Pi `--mode rpc` JSONL sessions.
pub struct PiProviderDriver {
    metadata: ProviderDriverMetadata,
    stream_state: Mutex<PiStreamState>,
    available: bool,
    reason: Option<String>,
    models: Vec<String>,
}

impl PiProviderDriver {
    pub fn new() -> Self {
        Self {
            metadata: ProviderDriverMetadata {
                driver_kind: PI_DRIVER_KIND,
                display_name: "Pi",
                supports_usage: true,
                capabilities: pi_capabilities(),
            },
            stream_state: Mutex::new(PiStreamState::new()),
            available: false,
            reason: None,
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

    pub fn reset_stream_state(&self) {
        self.stream_state.lock().clear();
    }
}

impl Default for PiProviderDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl ProviderDriver for PiProviderDriver {
    fn metadata(&self) -> &ProviderDriverMetadata {
        &self.metadata
    }

    fn probe_availability(&self) -> ProviderAvailabilitySnapshot {
        ProviderAvailabilitySnapshot {
            driver_kind: PI_DRIVER_KIND.to_owned(),
            available: self.available,
            reason: self.reason.clone(),
            models: self.models.clone(),
        }
    }

    fn normalize_raw_frame(
        &self,
        raw: &Value,
    ) -> Result<Vec<ProviderAdapterEvent>, ProviderCoreError> {
        let mut state = self.stream_state.lock();
        normalize_pi_event(PI_DRIVER_KIND, raw, &mut state)
    }
}
