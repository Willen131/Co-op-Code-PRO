//! @layer L1
//! @purpose In-process resource snapshots, PID-reuse-safe process trees and bounded history
//! @invariants Depends only on L0; samples are attributed by (pid, start_time) and history stays bounded
//! @public-surface TelemetryEngine, SubscriberGuard, ResourceSnapshot, ProcessTreeMetrics, TelemetryError, host_resources, HostResourcesSnapshot

pub mod collector;
pub mod engine;
mod host;
pub mod jank;
pub mod ring;
pub mod tree;
pub mod types;
mod win_snapshot;

pub use engine::{SubscriberGuard, TelemetryEngine};
pub use host::{HostResourcesSnapshot, host_resources};
pub use jank::{
    DEFAULT_JANK_THRESHOLD_MS, DEFAULT_NOTICEABLE_STALL_MS, DEFAULT_SLEEP_JUMP_THRESHOLD_MS,
    DEFAULT_STALL_THRESHOLD_MS, JankConfig, JankDetector, JankSample, sample_wakeup_drift,
    sample_wakeup_drift_with_config,
};
pub use ring::{
    HISTORY_CHUNK_SNAPSHOTS, HISTORY_RETENTION_MS, HistoryLimits, HistoryRing, HistoryStats,
    MAX_HISTORY_AGE_SECS, MAX_HISTORY_BYTES, MAX_HISTORY_ENTRIES, MAX_HISTORY_SNAPSHOTS,
    paginate_history_chunks,
};
pub use tree::{
    ProcessIdentityRow, inaccessible_process_count, matches_external_identity,
    matches_process_start_time, select_tracked_pids, select_tracked_pids_by_identity,
};
pub use types::{
    Capabilities, ExternalProcess, HistoryChunk, IoSemantics, MAX_PROCESS_COMMAND_BYTES,
    MAX_PROCESS_NAME_BYTES, MAX_PROCESS_STATUS_BYTES, MAX_SAMPLE_INTERVAL_MS,
    MIN_SAMPLE_INTERVAL_MS, PROCESS_START_TIME_PRECISION_MS, PROTOCOL_VERSION, ProcessSample,
    ProcessTableEntry, ProcessTreeMetrics, ResourceSnapshot, TelemetryError, clamp_sample_interval,
    truncate_utf8, unix_time_ms,
};
