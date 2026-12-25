//! @layer L2
//! @purpose Canonical 12-group provider capability model matching `OrchestrationV2ProviderCapabilities`
//! @invariants Zero I/O; serde camelCase wire parity with `@coop-code/contracts`
//! @public-surface ProviderCapabilities and its 12 capability structs

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NativeRefStrength {
    Strong,
    Weak,
    #[default]
    None,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TerminalStatusQuality {
    Strong,
    Weak,
    #[default]
    None,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RuntimePolicyEnforcement {
    Native,
    #[default]
    ClientBoundary,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCapabilities {
    #[serde(default)]
    pub supports_multiple_provider_threads_per_session: bool,
    #[serde(default)]
    pub supports_model_switch_in_session: bool,
    #[serde(default)]
    pub supports_provider_switching_via_handoff: bool,
    #[serde(default)]
    pub supports_runtime_mode_switch_in_session: bool,
    #[serde(default)]
    pub pending_requests_survive_restart: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadCapabilities {
    #[serde(default)]
    pub can_create_empty_thread: bool,
    #[serde(default)]
    pub can_read_thread_snapshot: bool,
    #[serde(default)]
    pub can_rollback_thread: bool,
    #[serde(default)]
    pub can_fork_thread: bool,
    #[serde(default)]
    pub can_fork_from_turn: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_fork_while_source_running: Option<bool>,
    #[serde(default)]
    pub can_fork_from_subagent_thread: bool,
    #[serde(default)]
    pub exposes_native_thread_id: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnCapabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_native_goals: Option<bool>,
    #[serde(default)]
    pub exposes_native_turn_id: bool,
    #[serde(default)]
    pub emits_turn_started: bool,
    #[serde(default)]
    pub emits_turn_completed: bool,
    #[serde(default)]
    pub supports_interrupt: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_native_resume: Option<bool>,
    #[serde(default)]
    pub supports_active_steering: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_steering_interrupts_tools: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_steering_accepts_attachments: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_steering_during_compaction: Option<bool>,
    #[serde(default)]
    pub supports_steering_by_interrupt_restart: bool,
    #[serde(default)]
    pub supports_queued_messages: bool,
    #[serde(default)]
    pub terminal_status_quality: TerminalStatusQuality,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamingCapabilities {
    #[serde(default)]
    pub streams_assistant_text: bool,
    #[serde(default)]
    pub streams_reasoning: bool,
    #[serde(default)]
    pub streams_tool_output: bool,
    #[serde(default)]
    pub streams_plan_text: bool,
    #[serde(default)]
    pub emits_message_completed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCapabilities {
    #[serde(default)]
    pub exposes_tool_item_ids: bool,
    #[serde(default)]
    pub emits_tool_started: bool,
    #[serde(default)]
    pub emits_tool_completed: bool,
    #[serde(default)]
    pub emits_tool_output: bool,
    #[serde(default)]
    pub supports_mcp_tools: bool,
    #[serde(default)]
    pub supports_dynamic_tool_callbacks: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalCapabilities {
    #[serde(default)]
    pub supports_command_approval: bool,
    #[serde(default)]
    pub supports_file_read_approval: bool,
    #[serde(default)]
    pub supports_file_change_approval: bool,
    #[serde(default)]
    pub supports_apply_patch_approval: bool,
    #[serde(default)]
    pub approvals_have_native_request_ids: bool,
    #[serde(default)]
    pub approval_callbacks_are_live_only: bool,
    #[serde(default)]
    pub approvals_can_originate_from_subagents: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanningCapabilities {
    #[serde(default)]
    pub emits_plan_updated: bool,
    #[serde(default)]
    pub emits_todo_list: bool,
    #[serde(default)]
    pub emits_proposed_plan: bool,
    #[serde(default)]
    pub supports_structured_questions: bool,
    #[serde(default)]
    pub plan_deltas_have_item_ids: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentCapabilities {
    #[serde(default)]
    pub supports_subagents: bool,
    #[serde(default)]
    pub exposes_subagent_thread_ids: bool,
    #[serde(default)]
    pub emits_subagent_lifecycle: bool,
    #[serde(default)]
    pub can_wait_for_subagents: bool,
    #[serde(default)]
    pub can_close_subagents: bool,
    #[serde(default)]
    pub can_fork_subagent_thread: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextCapabilities {
    #[serde(default)]
    pub accepts_system_context: bool,
    #[serde(default)]
    pub accepts_developer_context: bool,
    #[serde(default)]
    pub accepts_synthetic_user_context: bool,
    #[serde(default)]
    pub can_generate_summaries: bool,
    #[serde(default)]
    pub can_consume_handoff_summaries: bool,
    #[serde(default)]
    pub supports_delta_handoff: bool,
    #[serde(default)]
    pub supports_full_thread_handoff: bool,
    #[serde(default)]
    pub max_recommended_handoff_chars: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointCapabilities {
    #[serde(default)]
    pub app_can_checkpoint_filesystem: bool,
    #[serde(default)]
    pub supports_nested_checkpoint_scopes: bool,
    #[serde(default)]
    pub provider_can_rollback_conversation: bool,
    #[serde(default)]
    pub provider_rollback_returns_snapshot: bool,
    #[serde(default)]
    pub provider_can_read_conversation_snapshot: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdentityCapabilities {
    #[serde(default)]
    pub native_thread_ids: NativeRefStrength,
    #[serde(default)]
    pub native_turn_ids: NativeRefStrength,
    #[serde(default)]
    pub native_item_ids: NativeRefStrength,
    #[serde(default)]
    pub native_request_ids: NativeRefStrength,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimePolicyCapabilities {
    #[serde(default)]
    pub enforcement: RuntimePolicyEnforcement,
}

/// Complete 12-group provider capability declaration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderCapabilities {
    #[serde(default)]
    pub sessions: SessionCapabilities,
    #[serde(default)]
    pub threads: ThreadCapabilities,
    #[serde(default)]
    pub turns: TurnCapabilities,
    #[serde(default)]
    pub streaming: StreamingCapabilities,
    #[serde(default)]
    pub tools: ToolCapabilities,
    #[serde(default)]
    pub approvals: ApprovalCapabilities,
    #[serde(default)]
    pub planning: PlanningCapabilities,
    #[serde(default)]
    pub subagents: SubagentCapabilities,
    #[serde(default)]
    pub context: ContextCapabilities,
    #[serde(default)]
    pub checkpointing: CheckpointCapabilities,
    #[serde(default)]
    pub identity: IdentityCapabilities,
    #[serde(default)]
    pub runtime_policy: RuntimePolicyCapabilities,
}
