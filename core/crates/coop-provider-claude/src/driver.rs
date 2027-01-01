use std::path::Path;

use coop_provider_core::{
    ProviderAdapterEvent, ProviderAvailabilitySnapshot, ProviderCapabilities, ProviderCoreError,
    ProviderDriver, ProviderDriverMetadata, ProviderTurnRequest, TerminalStatusQuality,
};
use parking_lot::Mutex;
use serde_json::Value;

use crate::{DRIVER_KIND, model::MODEL_ALIASES, stream_json::StreamState};

/// A normalizer belongs to one ordered CLI stream, including its background tasks.
pub struct ClaudeDriver {
    metadata: ProviderDriverMetadata,
    pub(crate) state: Mutex<StreamState>,
}

impl Default for ClaudeDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl ClaudeDriver {
    pub fn new() -> Self {
        Self::with_state(StreamState::default())
    }

    pub fn for_turn(request: &ProviderTurnRequest) -> Self {
        Self::with_state(StreamState::for_turn(request))
    }

    fn with_state(state: StreamState) -> Self {
        let mut caps = ProviderCapabilities::default();
        caps.sessions.supports_model_switch_in_session = true;
        caps.sessions.supports_runtime_mode_switch_in_session = true;
        caps.threads.can_read_thread_snapshot = true;
        caps.threads.can_rollback_thread = true;
        caps.threads.can_fork_thread = true;
        caps.threads.can_fork_from_turn = true;
        caps.threads.exposes_native_thread_id = true;
        caps.turns.supports_interrupt = true;
        caps.turns.supports_native_resume = Some(true);
        caps.turns.supports_native_goals = Some(true);
        caps.turns.supports_active_steering = true;
        caps.turns.active_steering_interrupts_tools = Some(false);
        caps.turns.supports_queued_messages = true;
        caps.turns.emits_turn_started = true;
        caps.turns.emits_turn_completed = true;
        caps.turns.terminal_status_quality = TerminalStatusQuality::Strong;
        caps.streaming.streams_assistant_text = true;
        caps.streaming.streams_reasoning = true;
        caps.streaming.emits_message_completed = true;
        caps.tools.supports_mcp_tools = true;
        caps.tools.exposes_tool_item_ids = true;
        caps.tools.emits_tool_started = true;
        caps.tools.emits_tool_completed = true;
        caps.tools.emits_tool_output = true;
        caps.approvals.supports_command_approval = true;
        caps.approvals.supports_file_read_approval = true;
        caps.approvals.supports_file_change_approval = true;
        caps.approvals.approvals_have_native_request_ids = true;
        caps.approvals.approval_callbacks_are_live_only = true;
        caps.planning.emits_plan_updated = true;
        caps.planning.emits_todo_list = true;
        caps.planning.emits_proposed_plan = true;
        caps.planning.supports_structured_questions = true;
        caps.subagents.supports_subagents = true;
        caps.subagents.emits_subagent_lifecycle = true;
        caps.subagents.can_close_subagents = true;
        caps.context.accepts_system_context = true;
        caps.checkpointing.provider_can_read_conversation_snapshot = true;
        caps.checkpointing.provider_can_rollback_conversation = true;
        Self {
            metadata: ProviderDriverMetadata {
                driver_kind: DRIVER_KIND,
                display_name: "Claude Code",
                supports_usage: true,
                capabilities: caps,
            },
            state: Mutex::new(state),
        }
    }
}

impl ProviderDriver for ClaudeDriver {
    fn metadata(&self) -> &ProviderDriverMetadata {
        &self.metadata
    }

    fn probe_availability(&self) -> ProviderAvailabilitySnapshot {
        let available = std::env::var_os("PATH").is_some_and(|path| {
            std::env::split_paths(&path).any(|dir| {
                let program = if cfg!(windows) {
                    "claude.exe"
                } else {
                    "claude"
                };
                executable(&dir.join(program))
            })
        });
        ProviderAvailabilitySnapshot {
            driver_kind: DRIVER_KIND.into(),
            available,
            reason: (!available).then(|| "Claude Code executable missing from PATH".into()),
            models: MODEL_ALIASES.map(String::from).into(),
        }
    }

    fn normalize_raw_frame(
        &self,
        raw: &Value,
    ) -> Result<Vec<ProviderAdapterEvent>, ProviderCoreError> {
        self.state.lock().normalize(raw)
    }
}

fn executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    path.is_file()
}
