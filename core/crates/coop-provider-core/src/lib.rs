//! @layer L2
//! @purpose Provider-driver base: driver and session traits, normalized adapter events, subagent projection, quota fallback and replay harness
//! @invariants Base of the `coop-provider-*` family; depends only on L0/L1 and never imports a concrete provider or another L2 crate
//! @public-surface ProviderCoreError, ProviderError, ProviderCapabilities, ProviderAdapterEvent, summarize_diagnostic_frame, ProviderTurnRequest, ProviderDriverMetadata, ProviderAvailabilitySnapshot, ProviderDriver, SUBAGENT_EMPTY_RESULT_DIAGNOSTIC_TURN_ITEM_TYPES, is_completed_run_failure_item, summarize_completed_run_failure, compute_subagent_run_result, is_explicit_quota_or_billing_failure, QuotaFallbackScheduler, ReplayTranscript, ReplayEntry, parse_replay_ndjson, frame_matches, run_driver_replay

pub mod capabilities;
pub mod driver;
pub mod error;
pub mod events;
pub mod quota_fallback;
pub mod replay;
pub mod subagent_projection;

pub use crate::capabilities::{
    ApprovalCapabilities, CheckpointCapabilities, ContextCapabilities, IdentityCapabilities,
    NativeRefStrength, PlanningCapabilities, ProviderCapabilities, RuntimePolicyCapabilities,
    RuntimePolicyEnforcement, SessionCapabilities, StreamingCapabilities, SubagentCapabilities,
    TerminalStatusQuality, ThreadCapabilities, ToolCapabilities, TurnCapabilities,
};
pub use crate::driver::{
    ProviderAvailabilitySnapshot, ProviderDriver, ProviderDriverMetadata, ProviderTurnRequest,
    RESOLVED_ATTACHMENTS_OPTION_KEY, ResolvedAttachment,
};
pub use crate::error::{ProviderCoreError, ProviderError};
pub use crate::events::{
    DIAGNOSTIC_FRAME_DEFAULT_MAX_BYTES, DiagnosticLogLevel, ProviderAdapterEvent, ProviderFailure,
    ProviderFailureClass, SteerStatus, ThreadDisposition, TurnTerminalSuccessStatus,
    summarize_diagnostic_frame,
};
pub use crate::quota_fallback::{
    DEFAULT_QUOTA_COOLDOWN_MINUTES, FallbackCandidate, FallbackExhaustionReason, FallbackRequest,
    FallbackResolution, MIN_QUOTA_COOLDOWN_MINUTES, QuotaFallbackScheduler,
    is_explicit_quota_or_billing_failure, model_supports_vision_input,
    resolve_quota_fallback_selection, select_compatible_fallback_candidate,
};
pub use crate::replay::{
    ANY_PLACEHOLDER, ReplayEntry, ReplayExitStatus, ReplayTranscript, WORKSPACE_PLACEHOLDER,
    frame_matches, materialize_replay_transcript_workspace, materialize_workspace_placeholder,
    parse_replay_ndjson, run_driver_replay, run_driver_replay_with_outbound,
};
pub use crate::subagent_projection::{
    MAX_DIAGNOSTIC_NAME_LENGTH, MAX_DIAGNOSTIC_REASON_LENGTH, MAX_DIAGNOSTIC_SUMMARY_LENGTH,
    PROVIDER_STOP_REASON_SIGNAL, SUBAGENT_EMPTY_RESULT_DIAGNOSTIC_TURN_ITEM_TYPES,
    SubagentAssistantMessage, SubagentRunDescriptor, SubagentRunResult, SubagentRunStatus,
    compute_subagent_run_result, is_completed_run_failure_item, resolve_subagent_result_text,
    subagent_thread_title, summarize_completed_run_failure, with_executed_model_note,
};

#[cfg(test)]
mod tests;
