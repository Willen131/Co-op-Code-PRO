//! @layer L2
//! @purpose Event-sourced projection types, pure reducer, and 1M-slot position allocator
//! @invariants Zero I/O; schema_version = 2
//! @public-surface SCHEMA_VERSION, ThreadProjection, ThreadRecord, ThreadLineage, ShellProjection, ProjectedTurnItem, OlderSettledSummary, apply_event_to_projection, TurnItemPositionAllocator, PositionPlacement

mod indexes;
pub mod positions;
pub mod reducer;
pub mod types;

pub use positions::{
    POSITION_CACHE_MAX, PositionPlacement, RUN_ORDINAL_CACHE_MAX, TurnItemPositionAllocator,
};
pub use reducer::{
    apply_event_to_projection, attribute_pending_background_tasks,
    is_queued_provider_thread_placeholder, preserve_completion_delivery,
    preserve_first_resolution, preserve_run_recorded_fields, preserve_token_usage,
};
pub use types::{
    ORCHESTRATION_V2_PROJECTION_SCHEMA_VERSION, OlderSettledSummary, ProjectedTurnItem,
    SCHEMA_VERSION, ShellProjection, ThreadLineage, ThreadProjection, ThreadRecord,
};
