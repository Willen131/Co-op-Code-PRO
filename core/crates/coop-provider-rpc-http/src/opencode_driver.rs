//! @layer L2
//! @purpose Unified `OpenCodeProviderDriver` dispatching between OpenCode 1.x and 2.x protocols
//! @invariants Zero unwrap/expect; selects v2 only when probed version has major >= 2
//! @public-surface OpenCodeGeneration, OpenCodeProviderDriver, select_opencode_generation

use coop_provider_core::{
    ApprovalCapabilities, CheckpointCapabilities, ContextCapabilities, IdentityCapabilities,
    NativeRefStrength, PlanningCapabilities, ProviderAdapterEvent, ProviderAvailabilitySnapshot,
    ProviderCapabilities, ProviderCoreError, ProviderDriver, ProviderDriverMetadata,
    RuntimePolicyCapabilities, RuntimePolicyEnforcement, SessionCapabilities,
    StreamingCapabilities, SubagentCapabilities, TerminalStatusQuality, ThreadCapabilities,
    ToolCapabilities, TurnCapabilities,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::opencode_v1::{OpenCodeV1StreamState, normalize_v1_event_with_state};
use crate::opencode_v2_events::normalize_v2_event;

pub const OPENCODE_DRIVER_KIND: &str = "opencode";

/// Protocol generation for an OpenCode server instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum OpenCodeGeneration {
    #[default]
    V1,
    V2,
}

/// Selects v2 when the probed version string reports major version >= 2; defaults to v1.
pub fn select_opencode_generation(version: Option<&str>) -> OpenCodeGeneration {
    let Some(raw) = version else {
        return OpenCodeGeneration::V1;
    };
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let major = trimmed
        .split('.')
        .next()
        .and_then(|part| part.parse::<u64>().ok());
    match major {
        Some(m) if m >= 2 => OpenCodeGeneration::V2,
        _ => OpenCodeGeneration::V1,
    }
}

/// Builds the canonical 12-group capability declaration for OpenCode v1 or v2.
pub fn opencode_capabilities(generation: OpenCodeGeneration) -> ProviderCapabilities {
    let is_v2 = generation == OpenCodeGeneration::V2;
    ProviderCapabilities {
        sessions: SessionCapabilities {
            supports_multiple_provider_threads_per_session: is_v2,
            supports_model_switch_in_session: true,
            supports_provider_switching_via_handoff: true,
            supports_runtime_mode_switch_in_session: false,
            pending_requests_survive_restart: is_v2,
        },
        threads: ThreadCapabilities {
            can_create_empty_thread: true,
            can_read_thread_snapshot: true,
            can_rollback_thread: true,
            can_fork_thread: true,
            can_fork_from_turn: true,
            can_fork_while_source_running: Some(is_v2),
            can_fork_from_subagent_thread: false,
            exposes_native_thread_id: true,
        },
        turns: TurnCapabilities {
            supports_native_goals: Some(is_v2),
            exposes_native_turn_id: true,
            emits_turn_started: true,
            emits_turn_completed: true,
            supports_interrupt: true,
            supports_native_resume: Some(true),
            supports_active_steering: is_v2,
            active_steering_interrupts_tools: Some(false),
            active_steering_accepts_attachments: Some(false),
            active_steering_during_compaction: Some(false),
            supports_steering_by_interrupt_restart: !is_v2,
            supports_queued_messages: is_v2,
            terminal_status_quality: TerminalStatusQuality::Strong,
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
            supports_file_read_approval: true,
            supports_file_change_approval: true,
            supports_apply_patch_approval: false,
            approvals_have_native_request_ids: true,
            approval_callbacks_are_live_only: true,
            approvals_can_originate_from_subagents: true,
        },
        planning: PlanningCapabilities {
            emits_plan_updated: true,
            emits_todo_list: true,
            emits_proposed_plan: false,
            supports_structured_questions: true,
            plan_deltas_have_item_ids: false,
        },
        subagents: SubagentCapabilities {
            supports_subagents: true,
            exposes_subagent_thread_ids: true,
            emits_subagent_lifecycle: true,
            can_wait_for_subagents: false,
            can_close_subagents: false,
            can_fork_subagent_thread: false,
        },
        context: ContextCapabilities {
            accepts_system_context: false,
            accepts_developer_context: false,
            accepts_synthetic_user_context: is_v2,
            can_generate_summaries: true,
            can_consume_handoff_summaries: true,
            supports_delta_handoff: false,
            supports_full_thread_handoff: true,
            max_recommended_handoff_chars: None,
        },
        checkpointing: CheckpointCapabilities {
            app_can_checkpoint_filesystem: true,
            supports_nested_checkpoint_scopes: false,
            provider_can_rollback_conversation: is_v2,
            provider_rollback_returns_snapshot: false,
            provider_can_read_conversation_snapshot: true,
        },
        identity: IdentityCapabilities {
            native_thread_ids: NativeRefStrength::Strong,
            native_turn_ids: NativeRefStrength::Strong,
            native_item_ids: NativeRefStrength::Strong,
            native_request_ids: NativeRefStrength::Strong,
        },
        runtime_policy: RuntimePolicyCapabilities {
            enforcement: RuntimePolicyEnforcement::ClientBoundary,
        },
    }
}

/// Unified `ProviderDriver` for OpenCode 1.x (per-thread HTTP+SSE) and 2.x (shared server).
#[derive(Debug)]
pub struct OpenCodeProviderDriver {
    generation: OpenCodeGeneration,
    metadata: ProviderDriverMetadata,
    v1_state: Mutex<OpenCodeV1StreamState>,
    available: bool,
    reason: Option<String>,
    models: Vec<String>,
}

impl Clone for OpenCodeProviderDriver {
    fn clone(&self) -> Self {
        Self {
            generation: self.generation,
            metadata: self.metadata.clone(),
            v1_state: Mutex::new(self.v1_state.lock().clone()),
            available: self.available,
            reason: self.reason.clone(),
            models: self.models.clone(),
        }
    }
}

impl OpenCodeProviderDriver {
    pub fn new(generation: OpenCodeGeneration) -> Self {
        let metadata = ProviderDriverMetadata {
            driver_kind: OPENCODE_DRIVER_KIND,
            display_name: "OpenCode",
            supports_usage: true,
            capabilities: opencode_capabilities(generation),
        };
        Self {
            generation,
            metadata,
            v1_state: Mutex::new(OpenCodeV1StreamState::new()),
            available: false,
            reason: None,
            models: Vec::new(),
        }
    }

    pub fn from_version(version: Option<&str>) -> Self {
        Self::new(select_opencode_generation(version))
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

    pub const fn generation(&self) -> OpenCodeGeneration {
        self.generation
    }

    pub fn reset_v1_stream_state(&self) {
        self.v1_state.lock().clear();
    }
}

impl Default for OpenCodeProviderDriver {
    fn default() -> Self {
        Self::new(OpenCodeGeneration::V1)
    }
}

impl ProviderDriver for OpenCodeProviderDriver {
    fn metadata(&self) -> &ProviderDriverMetadata {
        &self.metadata
    }

    fn probe_availability(&self) -> ProviderAvailabilitySnapshot {
        ProviderAvailabilitySnapshot {
            driver_kind: OPENCODE_DRIVER_KIND.to_owned(),
            available: self.available,
            reason: self.reason.clone(),
            models: self.models.clone(),
        }
    }

    fn normalize_raw_frame(
        &self,
        raw: &Value,
    ) -> Result<Vec<ProviderAdapterEvent>, ProviderCoreError> {
        match self.generation {
            OpenCodeGeneration::V1 => {
                let mut state = self.v1_state.lock();
                normalize_v1_event_with_state(OPENCODE_DRIVER_KIND, raw, &mut state)
            }
            OpenCodeGeneration::V2 => normalize_v2_event(OPENCODE_DRIVER_KIND, raw),
        }
    }
}
