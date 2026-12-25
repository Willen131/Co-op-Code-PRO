//! @layer L2
//! @purpose Pure deterministic orchestration decider, projection reducer and wire projector
//! @invariants In-memory only: no I/O, no subprocesses and no other L2 crate
//! @public-surface OrchestratorDecider, ThreadProjection, ShellProjection, OutboxDecision, WireProjector, OrchestratorError

pub mod decider;
pub mod error;
pub mod outbox;
pub mod paging;
pub mod paging_history;
pub mod projection;
pub mod wire_live;
pub mod wire_projection;

pub use decider::{
    CommandEnvelope, CommandReceipt, DecisionOutcome, FollowUpTrigger, LockOrderPlan, LockStep,
    LockTopology, MAX_DIAGNOSTIC_NAME_LENGTH, MAX_DIAGNOSTIC_REASON_LENGTH,
    MAX_DIAGNOSTIC_SUMMARY_LENGTH, OrchestratorDecider, ReceiptStatus,
    SUBAGENT_EMPTY_RESULT_DIAGNOSTIC_TURN_ITEM_TYPES, SequentialReactionLocks,
    SubagentFinalizationResult, SubagentRunOutcome, finalize_app_owned_subagent,
    is_completed_run_failure_item, is_zero_event_allowed_command, plan_locks_for_command,
    plan_run_update_locks, release_unattended_holds, summarize_completed_run_failure,
};
pub use error::OrchestratorError;
pub use outbox::{
    ALL_OUTBOX_EFFECT_TYPES, ClaimCandidate, ClaimPlanOptions, DEFAULT_EFFECT_WORKER_CONCURRENCY,
    OutboxDecision, OutboxEffectType, OutboxRow, OutboxStatus, PROCESS_BOUND, PRUNE_BATCH_SIZE,
    ProcessLossReconciliationPlan, REPLAY_SAFE_AFTER_PROCESS_LOSS, SETTLED_EFFECT_RETENTION_MS,
    check_lease_fence, check_lease_fence_at, max_running_title_generations,
    plan_expired_lease_recovery, plan_next_claim, plan_prune_settled,
    reconcile_after_process_loss,
};
pub use paging::{
    ACKNOWLEDGED_THREAD_EVENTS, DEFERRED_WORK_ITEM_TYPES, HistoryPagePolicy, HistoryPageResult,
    MAX_CHANGED_AGGREGATES, NEWEST_SETTLED_KEPT, OLDER_THREAD_USER_TURN_LIMIT,
    SHELL_DEDUP_LRU_CAP, SHELL_REPLAY_PAYLOAD_BUDGET_BYTES, SHELL_RESUME_MAX_GAP, ShellResumeInput,
    ShellResumePlan, ShellThreadSummary, ShellTrimOptions, THREAD_HISTORY_CURSOR_MAX_LENGTH,
    THREAD_HISTORY_INLINE_WORK_ITEM_LIMIT, THREAD_HISTORY_MAX_ENCODED_BYTES,
    THREAD_HISTORY_MAX_ITEMS, THREAD_HISTORY_MAX_RAW_TURNS, THREAD_HISTORY_MAX_TURN_ITEMS,
    THREAD_HISTORY_MAX_USER_TURNS, THREAD_RESUME_MAX_RAW_PAYLOAD_BYTES,
    THREAD_RESUME_MAX_REPLAY_EVENTS, ThreadHistoryCursor, ThreadResumeInput, ThreadResumePlan,
    ThreadSnapshotReason, TrimmedShellThreads, UNCHANGED_THREAD_SHELL_RESEND_MS,
    UnchangedShellSkipper, decode_thread_history_cursor, encode_thread_history_cursor,
    fold_deferred_work_groups, is_fork_history_replacement_event, plan_shell_resume,
    plan_thread_resume, select_history_page, trim_shell_threads,
};
pub use projection::{
    ORCHESTRATION_V2_PROJECTION_SCHEMA_VERSION, OlderSettledSummary, POSITION_CACHE_MAX,
    PositionPlacement, ProjectedTurnItem, RUN_ORDINAL_CACHE_MAX, SCHEMA_VERSION, ShellProjection,
    ThreadLineage, ThreadProjection, ThreadRecord, TurnItemPositionAllocator,
    apply_event_to_projection, attribute_pending_background_tasks,
    is_queued_provider_thread_placeholder, preserve_completion_delivery,
    preserve_first_resolution, preserve_run_recorded_fields, preserve_token_usage,
};
pub use wire_projection::{
    COALESCE_WINDOW_MS, LIVE_DEDUPE_MEMORY, LiveBodyDeduper, LiveEventCoalescer,
    MAX_DETAIL_STRING_BYTES, MAX_DYNAMIC_VALUE_BYTES, MAX_ON_DEMAND_BYTES,
    MAX_PENDING_COALESCE_UPDATES, MAX_TOOL_OUTPUT_IMAGES, MAX_WIRE_CHECKPOINT_FILES,
    SequencedLiveEvent, WireProjector, cap_checkpoint_files, command_indicates_failure,
    project_for_wire, summarize_dynamic_value,
};
