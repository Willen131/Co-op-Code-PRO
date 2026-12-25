//! @layer L2
//! @purpose Muse driver metadata, executable availability, and inbound-only replay.
//! @invariants Each replay driver owns its own session state.
//! @public-surface MuseDriver

use crate::{MuseSessionMachine, launch::resolve_executable};
use coop_provider_core::{
    NativeRefStrength, ProviderAdapterEvent, ProviderAvailabilitySnapshot, ProviderCapabilities,
    ProviderCoreError, ProviderDriver, ProviderDriverMetadata, RuntimePolicyEnforcement,
    TerminalStatusQuality,
};
use parking_lot::Mutex;
use serde_json::Value;
use std::path::Path;

pub struct MuseDriver {
    metadata: ProviderDriverMetadata,
    replay: Mutex<MuseSessionMachine>,
}

impl Default for MuseDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl MuseDriver {
    pub fn new() -> Self {
        let mut replay = MuseSessionMachine::new();
        replay.replay = true;
        Self {
            metadata: ProviderDriverMetadata {
                driver_kind: "muse",
                display_name: "Muse Code",
                supports_usage: true,
                capabilities: capabilities(),
            },
            replay: Mutex::new(replay),
        }
    }
}

impl ProviderDriver for MuseDriver {
    fn metadata(&self) -> &ProviderDriverMetadata {
        &self.metadata
    }

    fn probe_availability(&self) -> ProviderAvailabilitySnapshot {
        let available = resolve_executable(Path::new("muse")).is_some();
        ProviderAvailabilitySnapshot {
            driver_kind: "muse".into(),
            available,
            models: vec![],
            reason: (!available).then(|| "Muse CLI was not found on PATH".into()),
        }
    }

    fn normalize_raw_frame(
        &self,
        raw: &Value,
    ) -> Result<Vec<ProviderAdapterEvent>, ProviderCoreError> {
        let mut session = self.replay.lock();
        let epoch = match raw.get("hostEpoch").or_else(|| raw.get("host_epoch")) {
            Some(value) => value
                .as_u64()
                .ok_or_else(|| ProviderCoreError::MalformedFrame {
                    driver: "muse".into(),
                    reason: "host epoch must be an unsigned integer".into(),
                })?,
            None => session.host_epoch(),
        };
        session
            .handle_frame(epoch, raw)
            .map(|result| result.events)
            .map_err(|e| ProviderCoreError::MalformedFrame {
                driver: "muse".into(),
                reason: e.to_string(),
            })
    }
}

fn capabilities() -> ProviderCapabilities {
    let mut caps = ProviderCapabilities::default();
    caps.runtime_policy.enforcement = RuntimePolicyEnforcement::Native;
    caps.sessions.supports_model_switch_in_session = true;
    caps.sessions.supports_provider_switching_via_handoff = true;
    caps.threads.can_create_empty_thread = true;
    caps.threads.can_read_thread_snapshot = true;
    caps.threads.exposes_native_thread_id = true;
    caps.turns.exposes_native_turn_id = true;
    caps.turns.emits_turn_started = true;
    caps.turns.emits_turn_completed = true;
    caps.turns.supports_interrupt = true;
    caps.turns.supports_native_resume = Some(false);
    caps.turns.supports_active_steering = true;
    caps.turns.supports_queued_messages = true;
    caps.turns.terminal_status_quality = TerminalStatusQuality::Strong;
    caps.streaming.streams_assistant_text = true;
    caps.streaming.streams_reasoning = true;
    caps.streaming.streams_tool_output = true;
    caps.streaming.emits_message_completed = true;
    caps.tools.exposes_tool_item_ids = true;
    caps.tools.emits_tool_started = true;
    caps.tools.emits_tool_completed = true;
    caps.tools.emits_tool_output = true;
    caps.tools.supports_mcp_tools = true;
    caps.approvals.supports_command_approval = true;
    caps.approvals.supports_file_read_approval = true;
    caps.approvals.supports_file_change_approval = true;
    caps.approvals.approvals_have_native_request_ids = true;
    caps.approvals.approval_callbacks_are_live_only = true;
    caps.approvals.approvals_can_originate_from_subagents = true;
    caps.planning.emits_plan_updated = true;
    caps.planning.emits_todo_list = true;
    caps.planning.supports_structured_questions = true;
    caps.subagents.supports_subagents = true;
    caps.subagents.emits_subagent_lifecycle = true;
    caps.context.accepts_synthetic_user_context = true;
    caps.context.can_consume_handoff_summaries = true;
    caps.context.supports_delta_handoff = true;
    caps.context.supports_full_thread_handoff = true;
    caps.checkpointing.app_can_checkpoint_filesystem = true;
    caps.checkpointing.provider_can_read_conversation_snapshot = true;
    caps.identity.native_thread_ids = NativeRefStrength::Strong;
    caps.identity.native_turn_ids = NativeRefStrength::Strong;
    caps.identity.native_item_ids = NativeRefStrength::Strong;
    caps.identity.native_request_ids = NativeRefStrength::Strong;
    caps
}
