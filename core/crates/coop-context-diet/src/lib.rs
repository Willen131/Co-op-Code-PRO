//! @layer L2
//! @purpose Tiered MCP gateway, folded output diet, briefing packs, receipt gate, delegation and budget guard
//! @invariants Never imports coop-mcp or any provider crate; folded references never dangle; zero panics
//! @public-surface ContextDietError, McpMountTier, McpExtensionToolGroup, MountedMcpProfile, McpTieredGateway, OutputDietStore, fold_tool_output, BriefingPackBuilder, SubagentReceiptGate, validate_delegation_request, DelegatedApprovalEngine, PresetBudgetGuard, project_composer_context_for_provider, expand_assistant_citations_for_provider, with_message_sender_note, format_message_with_attachment_paths, resolve_prewarm_tool_groups, should_offload_main_turn_images, format_offloaded_image_placeholder

pub mod approval_engine;
pub mod approval_redlines;
pub mod briefing_pack;
pub mod budget_guard;
pub mod composer_context;
mod composer_context_attachments;
mod composer_context_citations;
mod composer_context_format;
pub mod delegation;
pub mod error;
pub mod output_diet;
pub mod output_diet_store;
pub mod prewarm;
pub mod receipt_gate;
pub mod receipt_gate_vcs;
pub mod tiered_gateway;
pub mod tiered_gateway_schema;
pub mod vision_offload;

pub use crate::approval_engine::{
    ApprovalHistoryEntry, ApprovalRequestContext, ApprovalRequestKind, BatchWakeAction,
    ChildApprovalStatus, DelegatedApprovalEngine, EligibilityOutcome, MAX_CONSECUTIVE_DECLINES,
    MAX_PARENT_APPROVAL_REVIEWS, ParentReconcileInput, ReconcileAction, ReviewDecision,
    active_local_review, escape_untrusted_approval_payload,
    evaluate_delegated_approval_eligibility, format_untrusted_child_approval_wake,
    scan_high_risk_redlines,
};
pub use crate::briefing_pack::{
    BriefingPackBuilder, BriefingPackResult, BuildBriefingContextInput, MAX_BRIEFING_CONTEXT_CHARS,
    MAX_FILE_READ_BYTES, MAX_FOCUS_FILES, MAX_ONE_HOP_FILES, extract_exported_signatures,
    is_within_workspace_root,
};
pub use crate::budget_guard::{
    BudgetConfig, BudgetEvaluationInput, BudgetGuardDecision, LOOP_DETECTION_THRESHOLD,
    MAX_TRACKED_RUNS, PRESET_SOFT_WRAP_UP_STEER_MESSAGE, PRESET_TOOL_STEP_WRAP_UP_STEER_MESSAGE,
    PresetBudgetGuard, ROUND_GAP_MS, SteerKind, SubstantiveToolItem, THREAD_TAG_RELAY_NEEDED,
    THREAD_TAG_TOOL_BUDGET_WRAP, ToolCallKind, ToolItemStatus, build_substantive_tool_signature,
    count_tool_rounds, detect_repeated_tool_call_loop,
};
pub use crate::delegation::{
    ApprovalDelegation, DelegationIsolation, DelegationMode, DelegationRequestInput,
    MAX_DELEGATION_DEPTH, MAX_RELAY_INDEX, ParentDelegationContext, PresetDelegationSpec,
    READ_ONLY_SUBAGENT_BRIEFING_GUARD, RelaySourceContext, ValidatedDelegation, may_parent_review,
    validate_delegation_request,
};
pub use crate::error::ContextDietError;
pub use crate::output_diet::{
    DEFAULT_OUTPUT_DIET_THRESHOLD_CHARS, FoldToolOutputInput, FoldToolOutputResult,
    estimate_tokens, fold_tool_output, strip_ansi_and_progress,
};
pub use crate::output_diet_store::{
    DEFAULT_EXPAND_MAX_CHARS, DEFAULT_MAX_THREAD_BYTES, DEFAULT_MAX_THREADS, ExpandCallerScope,
    ExpandRefInput, ExpandRefResult, MAX_EXPAND_MAX_CHARS, MAX_LINEAGE_HOPS,
    MIN_EXPAND_MAX_CHARS, OutputDietStore, StoreAndFoldInput, StoreAndFoldResult,
    ThreadDietSavings, can_read_owner_thread,
};
pub use crate::receipt_gate::{
    EvaluateSettlementInput, MAX_GATE_ENTRIES, MAX_RECEIPT_TEXT_CHARS, NetWorkspaceChanges,
    ScopeStatus, SteerReason, SubagentGateConfig, SubagentReceiptGate, SubagentReceiptGateOutcome,
    SubagentVerifiedReceipt, VerifyCommandOutput, VerifyStatus, WorkspaceBaselineSnapshot,
    capture_workspace_baseline_snapshot, compute_net_workspace_changes, find_out_of_scope_files,
    format_verified_receipt_text, glob_pattern_to_regex,
};
pub use crate::tiered_gateway::{
    COOP_TOOL_CALL_NAME, COOP_TOOL_HELP_NAME, CompactToolSpec, EnabledWhen, FORGE_ONLY_TOOLS,
    GatewayAccessDenial, LINKS_ONLY_TOOLS, MAX_DESCRIPTION_CHARS, MAX_ENUM_LITERALS,
    MAX_SCHEMA_DEPTH, MCP_BROWSER_GROUP_TOOLS, MCP_CORE_TOOL_NAMES, MCP_DEVICES_GROUP_TOOLS,
    MCP_GATEWAY_TOOL_NAMES, MCP_PREVIEW_GROUP_TOOLS, MCP_READONLY_LEAF_TOOL_NAMES,
    McpExtensionToolGroup, McpMountTier, McpTieredGateway, MountedMcpProfile,
    SUBAGENT_HIDDEN_TOOLS, TOOL_SEARCH_NAME, ToolVisibilityScope, enhance_validation_error_text,
    find_closest_tool_names, format_unknown_tool_message, levenshtein_distance,
    render_json_schema_type, strip_coop_tool_prefix,
};
pub use crate::composer_context::{
    COMPOSER_CONTEXT_MAX_RECORDS, KNOWN_COMPOSER_CONTEXT_KINDS, PROVIDER_SEND_TURN_MAX_INPUT_CHARS,
    escape_composer_context_payload_text, expand_assistant_citations_for_provider,
    format_message_with_attachment_paths, project_composer_context_for_provider,
    with_message_sender_note,
};
pub use crate::prewarm::{
    PREWARM_GROUP_ORDER, detect_prewarm_tool_groups_from_prompt, has_visual_context_records,
    merge_prewarm_tool_groups, resolve_prewarm_tool_groups,
    resolve_prewarm_tool_groups_with_context,
};
pub use crate::vision_offload::{
    FormatOffloadedImagePlaceholderInput, OffloadedImageDescriptor, VisionOffloadDecisionInput,
    format_offloaded_image_placeholder, model_supports_vision_input,
    should_offload_main_turn_images,
};
