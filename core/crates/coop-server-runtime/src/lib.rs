//! @layer L3
//! @purpose Server assembly: event sink, effect worker pool, scheduler, peer links and the server secret store
//! @invariants Server-only: depends on server-safe L0-L2 crates, never on `coop-ffi-desktop-os`, `coop-preview-engine` or `coop-extension-mgr`
//! @public-surface RuntimeError, EventSink, ProviderCommitBatch, PublishLane, ShellChangeLog, EffectWorkerPool, OutboxStore, CommandOutputHub, ScheduledTaskEngine, DueHint, PeerLinks, RemoteDelegation, ServerSecretStore, OnePasswordSecretInjector, built_in_provider_drivers

pub mod claude_tasks;
pub mod editors;
pub mod effect_outbox_store;
pub mod effect_worker;
pub mod event_sink;
pub mod event_sink_batch;
pub mod event_sink_sql;
pub mod output_hub;
pub mod peer_http;
pub mod peer_remote;
pub mod provider_execution;
pub use provider_execution::ProviderExecution;
pub mod provider_registry;
pub mod remote_delegation;
pub mod scheduler;
pub mod scheduler_time;
pub mod scheduler_types;
pub mod secrets;

pub use provider_registry::{
    BUILT_IN_DRIVER_COUNT, BUILT_IN_USAGE_DRIVER_KINDS, built_in_provider_drivers,
};
pub use {coop_pty, coop_sandbox, coop_scm, coop_sys_telemetry};

pub use effect_outbox_store::{DEFAULT_LEASE_TTL_MS, OutboxStore};
pub use effect_worker::{
    EffectExecutionContext, EffectHandler, EffectOutcome, EffectWorkerConfig, EffectWorkerPool,
    SubagentSettlementAction,
};
pub use event_sink::{
    CommitCommandInput, CommitCommandResult, EventSink, ExistingReceiptState, OutboxCancelFilter,
    PROVIDER_BATCH_HOLD_MS, PROVIDER_BATCH_MAX_BYTES, PROVIDER_BATCH_MAX_QUEUED,
    PROVIDER_BATCH_MAX_UNITS, ProviderBatchUnitOutcome, ProviderCommitBatch, ProviderSnapshotUnit,
    PublishLane, PublishLaneGuard, SequencedEvent, ShellChangeEntry, ShellChangeLog,
    coalesce_snapshot_stream, is_batchable_snapshot_type,
};
pub use output_hub::{
    COMMAND_OUTPUT_FRAME_INTERVAL_MS, COMMAND_OUTPUT_OVERFLOW_BYTES,
    COMMAND_OUTPUT_REPLACE_INTERVAL_MS, CommandOutputFrame, CommandOutputFrameKind,
    CommandOutputHub, CommandOutputKey, CommandOutputSubscription, MAX_FINISHED_COMMANDS,
    MAX_LIVE_COMMANDS, TERMINAL_OUTPUT_TAIL_BYTES,
};
pub use peer_remote::{
    COOP_PEER_HOP_HEADER, FOLLOW_INITIAL_BACKOFF_MS, FOLLOW_MAX_BACKOFF_MS,
    FOLLOW_MAX_CONSECUTIVE_DEFECTS, ModeLimitCeiling, ModeLimitCeilingSpec,
    PEER_LINK_REDIRECT_URI, PeerEnvironmentCapabilities, PeerEnvironmentProbe, PeerHttpResponse,
    PeerHttpTransport, PeerLinkRecord, PeerLinks, RemoteDelegation, RemoteDelegationRequest,
    RemoteDelegationTransport, RemoteFinalError, RemoteFollowOutcome, RemoteWaitError,
    RemoteWaitResult, ReqwestPeerHttpTransport, ValidatedRemoteDelegation, assert_not_chained,
    build_outbound_peer_headers, clamp_mode_limit, namespace_client_request_id,
    parse_peer_hop_header, validate_peer_origin,
};
pub use scheduler::{
    CivilDate, DEFAULT_WEBHOOK_QUEUE_CAP, DueHint, FixedOffsetResolver, FnOffsetResolver,
    IDLE_SKIP_HINT_MS, LocalOffsetResolver, MIN_INTERVAL_MS, MISSED_RUN_RECOVERY_WINDOW_MS,
    OverlapPolicy, SCHEDULER_TICK_MS, ScheduledTaskEngine, ScheduledTaskRunContext,
    ScheduledTaskRunner, ScheduledTaskSpec, StartupRecoveryReport, TaskSchedule,
    TriggerDisposition, TriggerSource, WebhookAuthMode, WebhookIngressRequest,
    compute_hmac_sha256_hex, compute_next_fixed_time_ms, verify_webhook_auth,
};
pub use secrets::{
    OP_COMMAND_TIMEOUT_SECS, OnePasswordSecretInjector, OpCommandOutput, OpCommandRunner,
    SERVER_SIGNING_KEY_BYTES, SERVER_SIGNING_KEY_NAME, ServerSecretStore, TokioOpCommandRunner,
    is_op_reference, validate_secret_name,
};

/// Errors raised by the server runtime services.
#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    #[error("event sink failed: {reason}")]
    EventSink { reason: String },
    #[error("effect `{effect}` failed: {reason}")]
    Effect { effect: String, reason: String },
    #[error("outbox lease fence violation for effect `{effect_id}` by worker `{worker_id}`")]
    OutboxFenceViolation { effect_id: String, worker_id: String },
    #[error("scheduled task `{task}` failed: {reason}")]
    ScheduledTask { task: String, reason: String },
    #[error("peer link error: {reason}")]
    PeerLink { reason: String },
    #[error("peer link chaining denied (inbound hop {inbound_hop})")]
    PeerLinkChainingDenied { inbound_hop: u8 },
    #[error("secret store error: {reason}")]
    Secret { reason: String },
    #[error("secret `{name}` already exists")]
    SecretAlreadyExists { name: String },
}

#[cfg(test)]
mod tests {
    use super::RuntimeError;

    #[test]
    fn effect_error_names_the_effect() {
        let error = RuntimeError::Effect {
            effect: "start-turn".to_owned(),
            reason: "spawn".to_owned(),
        };
        assert_eq!(error.to_string(), "effect `start-turn` failed: spawn");
        assert!(format!("{error:?}").contains("Effect"));
    }
}
