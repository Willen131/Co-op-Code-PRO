//! NDJSON frames at the cursor-agent-sdk.local boundary. One driver per agent session.

use coop_provider_core::{
    NativeRefStrength, ProviderAdapterEvent as Event, ProviderAvailabilitySnapshot,
    ProviderCapabilities, ProviderCoreError as Error, ProviderDriver, ProviderDriverMetadata,
    ProviderFailure, ProviderFailureClass, SteerStatus, TerminalStatusQuality, ThreadDisposition,
    TurnTerminalSuccessStatus as Success,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::credentials::{CursorCredentials, resolve_api_key};

mod interaction;
use interaction::Interaction;

const DRIVER: &str = "cursor";

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
pub enum CursorCommand {
    #[serde(rename = "agent.open")]
    Open {
        operation: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        agent_id: Option<String>,
        options: Value,
    },
    #[serde(rename = "run.start")]
    Start { message: Value, options: Value },
    #[serde(rename = "run.resume")]
    Resume { options: Value },
    #[serde(rename = "run.steer")]
    Steer { run_id: String, text: String },
    #[serde(rename = "run.cancel")]
    Cancel { run_id: String },
    #[serde(rename = "agent.rewind")]
    Rewind {
        agent_id: String,
        after_run_id: String,
    },
    #[serde(rename = "agent.messages.list")]
    Messages { agent_id: String },
    #[serde(rename = "agent.close")]
    Close { agent_id: String },
}

impl CursorCommand {
    pub fn encode_ndjson(&self) -> Result<String, Error> {
        let mut line = serde_json::to_string(self)?;
        line.push('\n');
        Ok(line)
    }
}

fn malformed(reason: &str) -> Error {
    Error::MalformedFrame {
        driver: DRIVER.into(),
        reason: reason.into(),
    }
}

fn field<'a>(object: &'a Value, key: &str) -> Option<&'a str> {
    object.get(key)?.as_str().filter(|v| !v.trim().is_empty())
}

fn required<'a>(object: &'a Value, key: &str) -> Result<&'a str, Error> {
    field(object, key).ok_or_else(|| malformed(&format!("missing {key}")))
}

pub struct CursorDriver {
    metadata: ProviderDriverMetadata,
    session: Mutex<Session>,
    stored: Option<CursorCredentials>,
}

impl Default for CursorDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl CursorDriver {
    pub fn new() -> Self {
        let mut caps = ProviderCapabilities::default();
        caps.sessions.supports_model_switch_in_session = true;
        caps.sessions.supports_provider_switching_via_handoff = true;
        caps.threads.can_create_empty_thread = true;
        caps.threads.can_read_thread_snapshot = true;
        caps.threads.can_rollback_thread = true;
        caps.threads.exposes_native_thread_id = true;
        caps.turns.exposes_native_turn_id = true;
        caps.turns.emits_turn_started = true;
        caps.turns.emits_turn_completed = true;
        caps.turns.supports_interrupt = true;
        caps.turns.supports_native_resume = Some(true);
        caps.turns.supports_active_steering = true;
        caps.turns.active_steering_interrupts_tools = Some(true);
        caps.turns.active_steering_accepts_attachments = Some(false);
        caps.turns.supports_steering_by_interrupt_restart = true;
        caps.turns.supports_queued_messages = true;
        caps.turns.terminal_status_quality = TerminalStatusQuality::Strong;
        caps.streaming.streams_assistant_text = true;
        caps.streaming.streams_reasoning = true;
        caps.streaming.streams_tool_output = true;
        caps.streaming.streams_plan_text = true;
        caps.streaming.emits_message_completed = true;
        caps.tools.exposes_tool_item_ids = true;
        caps.tools.emits_tool_started = true;
        caps.tools.emits_tool_completed = true;
        caps.tools.emits_tool_output = true;
        caps.tools.supports_mcp_tools = true;
        caps.planning.emits_plan_updated = true;
        caps.planning.emits_todo_list = true;
        caps.planning.emits_proposed_plan = true;
        caps.planning.supports_structured_questions = true;
        caps.planning.plan_deltas_have_item_ids = true;
        caps.subagents.supports_subagents = true;
        caps.subagents.emits_subagent_lifecycle = true;
        caps.subagents.can_wait_for_subagents = true;
        caps.context.accepts_synthetic_user_context = true;
        caps.context.can_generate_summaries = true;
        caps.context.can_consume_handoff_summaries = true;
        caps.context.supports_delta_handoff = true;
        caps.context.supports_full_thread_handoff = true;
        caps.checkpointing.app_can_checkpoint_filesystem = true;
        caps.checkpointing.supports_nested_checkpoint_scopes = true;
        caps.checkpointing.provider_can_rollback_conversation = true;
        caps.checkpointing.provider_can_read_conversation_snapshot = true;
        caps.identity.native_thread_ids = NativeRefStrength::Strong;
        caps.identity.native_turn_ids = NativeRefStrength::Strong;
        caps.identity.native_item_ids = NativeRefStrength::Weak;
        Self {
            metadata: ProviderDriverMetadata {
                driver_kind: DRIVER,
                display_name: "Cursor",
                supports_usage: false,
                capabilities: caps,
            },
            session: Mutex::default(),
            stored: None,
        }
    }

    pub fn with_credentials(mut self, stored: CursorCredentials) -> Self {
        self.stored = Some(stored);
        self
    }

    pub fn decode_line(&self, line: &str) -> Result<Vec<Event>, Error> {
        if line.trim().is_empty() {
            return Ok(Vec::new());
        }
        self.normalize_raw_frame(&serde_json::from_str(line)?)
    }
}

impl ProviderDriver for CursorDriver {
    fn metadata(&self) -> &ProviderDriverMetadata {
        &self.metadata
    }

    fn probe_availability(&self) -> ProviderAvailabilitySnapshot {
        let available = resolve_api_key(self.stored.as_ref()).is_some()
            || crate::resolve_state_vscdb_path(None).is_ok_and(|path| path.is_file());
        ProviderAvailabilitySnapshot {
            driver_kind: DRIVER.to_owned(),
            available,
            reason: (!available)
                .then(|| "No Cursor credentials or desktop installation found".into()),
            models: Vec::new(),
        }
    }

    fn normalize_raw_frame(&self, raw: &Value) -> Result<Vec<Event>, Error> {
        let envelope = if raw["type"] == "protocolLog" {
            &raw["event"]
        } else {
            raw
        };
        let frame = envelope.get("payload").unwrap_or(envelope);
        self.session.lock().normalize(frame)
    }
}

#[derive(Default)]
struct Session {
    agent: String,
    thread: String,
    run: String,
    ordinal: u64,
    interaction: Interaction,
    steer_count: u64,
}

impl Session {
    fn normalize(&mut self, frame: &Value) -> Result<Vec<Event>, Error> {
        let kind = required(frame, "type")?;
        let mut events = Vec::new();
        match kind {
            "agent.opened" | "agent.resumed" => {
                let agent = required(frame, "agentId")?;
                *self = Self {
                    agent: agent.into(),
                    thread: field(frame, "threadId").unwrap_or(agent).into(),
                    ..Self::default()
                };
                events.push(self.thread_update(frame));
            }
            "agent.messages" => events.push(self.thread_update(frame)),
            "run.started" => {
                let id = required(frame, "runId")?;
                let agent = field(frame, "agentId").unwrap_or(&self.agent);
                if agent.is_empty() {
                    return Err(malformed("missing agentId"));
                }
                if agent != self.agent {
                    self.thread = agent.into();
                    self.agent = agent.into();
                }
                if let Some(thread) = field(frame, "threadId") {
                    self.thread = thread.into();
                }
                self.run = id.into();
                self.ordinal = frame["runOrdinal"]
                    .as_u64()
                    .unwrap_or(self.ordinal.saturating_add(1));
                self.interaction = Interaction::default();
                self.steer_count = 0;
                events.push(Event::ProviderTurnUpdated {
                    driver: DRIVER.into(),
                    thread_id: Some(
                        self.thread
                            .parse()
                            .map_err(|_| malformed("invalid thread ID"))?,
                    ),
                    provider_turn: json!({
                        "id":id, "nativeTurnId":id, "providerThreadId":self.agent,
                        "runOrdinal":self.ordinal, "status":"running",
                    }),
                    retained_runtime_request_ids: None,
                    extra: Default::default(),
                });
            }
            "interaction.update" => {
                self.check_run(frame)?;
                self.interaction
                    .apply(&self.thread, &self.run, &frame["update"], &mut events)?;
            }
            "run.steered" => {
                self.check_run(frame)?;
                self.steer_count += 1;
                let fallback = format!("{}:steer:{}", self.run, self.steer_count);
                let status = match required(frame, "outcome")? {
                    "revert_to_followup" | "cancelled" => SteerStatus::Cancelled,
                    "complete_delivered" | "delivered" | "accepted" => SteerStatus::Completed,
                    _ => SteerStatus::Pending,
                };
                events.push(Event::SteerUpdated {
                    driver: DRIVER.into(),
                    thread_id: self
                        .thread
                        .parse()
                        .map_err(|_| malformed("invalid thread ID"))?,
                    run_id: self.run.parse().map_err(|_| malformed("invalid run ID"))?,
                    message_id: field(frame, "messageId")
                        .unwrap_or(&fallback)
                        .parse()
                        .map_err(|_| malformed("invalid message ID"))?,
                    status,
                    extra: Default::default(),
                });
            }
            "run.completed" => {
                self.check_run(frame)?;
                let result = frame.get("result").unwrap_or(frame);
                if field(result, "id")
                    .or_else(|| field(result, "runId"))
                    .is_some_and(|id| id != self.run)
                {
                    return Err(malformed("completion belongs to another run"));
                }
                let terminal = self.terminal(result)?;
                self.interaction
                    .finish(&self.thread, &self.run, &mut events);
                events.push(terminal);
                self.run.clear();
                self.interaction = Interaction::default();
            }
            _ => {}
        }
        Ok(events)
    }

    fn check_run(&self, frame: &Value) -> Result<(), Error> {
        if self.run.is_empty() || field(frame, "runId").is_some_and(|id| id != self.run) {
            return Err(malformed("no matching active run"));
        }
        Ok(())
    }

    fn thread_update(&self, frame: &Value) -> Event {
        let mut thread =
            json!({"id":self.agent, "nativeThreadId":self.agent, "threadId":self.thread});
        if let Some(messages) = frame.get("messages") {
            thread["messages"] = messages.clone();
        }
        Event::ProviderThreadUpdated {
            driver: DRIVER.into(),
            provider_thread: thread,
            pending_background_work: None,
            session_scoped: None,
            retained_native_turn_ids: None,
            extra: Default::default(),
        }
    }

    fn terminal(&self, result: &Value) -> Result<Event, Error> {
        let provider_thread_id = self
            .agent
            .parse()
            .map_err(|_| malformed("invalid agent ID"))?;
        let provider_turn_id = self.run.parse().map_err(|_| malformed("invalid run ID"))?;
        let status = match required(result, "status")? {
            "finished" | "completed" | "success" => Success::Completed,
            "cancelled" | "canceled" => Success::Cancelled,
            "interrupted" => Success::Interrupted,
            "error" | "failed" => {
                let error = &result["error"];
                let message = field(error, "message")
                    .or_else(|| error.as_str())
                    .unwrap_or("Cursor run failed");
                let code = field(error, "code").map(str::to_owned);
                return Ok(Event::TurnTerminalFailed {
                    driver: DRIVER.into(),
                    provider_thread_id,
                    provider_turn_id,
                    run_ordinal: self.ordinal,
                    failure_item_ordinal: self.interaction.next_ordinal(),
                    failure: ProviderFailure {
                        class: ProviderFailureClass::ProviderError,
                        message: message.into(),
                        code,
                        retryable: None,
                        reset_at: None,
                    }
                    .classify(result),
                    retry: None,
                    retry_started_at: None,
                    thread_disposition: ThreadDisposition::Reusable,
                    child_turns_continue: None,
                    retained_runtime_request_ids: None,
                    extra: Default::default(),
                });
            }
            _ => return Err(malformed("invalid completion status")),
        };
        Ok(Event::TurnTerminalCompleted {
            driver: DRIVER.into(),
            provider_thread_id,
            provider_turn_id,
            run_ordinal: self.ordinal,
            status,
            reason: field(result, "reason").map(str::to_owned),
            thread_disposition: ThreadDisposition::Reusable,
            retained_runtime_request_ids: None,
            extra: Default::default(),
        })
    }
}
