//! Atomic SQLite EventSink, PublishLane commit-to-publish ordering lock, ShellChangeLog, PubSub & ProviderCommitBatch
//! PublishLane acquired INSIDE SQLite tx before COMMIT and held across post-commit PubSub + ShellChangeLog; 4 snapshot types batched with per-unit SAVEPOINT isolation and per-thread write barriers

use std::collections::HashMap;
use std::ops::ControlFlow;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use coop_contracts::OrchestrationDomainEvent;
use coop_orchestrator::{OutboxDecision, ReceiptStatus};
use coop_primitives::EventSequence;
use coop_sqlite::{SqliteError, SqliteKernel};
use parking_lot::{Mutex, RwLock};
use tokio::sync::broadcast;

use crate::RuntimeError;
pub use crate::event_sink_batch::{
    PROVIDER_BATCH_HOLD_MS, PROVIDER_BATCH_MAX_BYTES, PROVIDER_BATCH_MAX_QUEUED,
    PROVIDER_BATCH_MAX_UNITS, ProviderBatchUnitOutcome, ProviderCommitBatch, ProviderSnapshotUnit,
    PublishLane, PublishLaneGuard, ShellChangeEntry, ShellChangeLog, coalesce_snapshot_stream,
    is_batchable_snapshot_type,
};
pub use crate::event_sink_sql::{ExistingReceiptState, OutboxCancelFilter, SequencedEvent};
use crate::event_sink_sql::{
    sql_append_event, sql_apply_projection, sql_cancel_outbox, sql_check_receipt,
    sql_enqueue_outbox, sql_upsert_receipt,
};

#[path = "event_sink_queue.rs"]
mod queue;
use queue::WriteQueue;

#[path = "event_sink_command.rs"]
mod command;
#[path = "run_recovery.rs"]
pub(crate) mod recovery;
pub use recovery::plan_durations;
#[path = "commit_tx/launch.rs"]
mod launch;
pub use recovery::{BootRecoveryHandle, BootRecoveryMode, RECOVERY_PARTIAL_INDEXES};

pub const PUBSUB_CHANNEL_CAPACITY: usize = 1_024;
pub const THREAD_PUBSUB_PRUNE_INTERVAL: usize = 64;
pub const MAX_THREAD_PUBSUB_CHANNELS: usize = 4_096;

#[derive(Debug, Clone)]
pub struct CommitCommandInput {
    pub command_id: String,
    pub command_type: String,
    pub aggregate_kind: String,
    pub aggregate_id: String,
    pub occurred_at: String,
    pub actor_kind: String,
    pub events: Vec<OrchestrationDomainEvent>,
    pub effects: Vec<OutboxDecision>,
    pub cancel_outbox: Option<OutboxCancelFilter>,
    /// Extra threads whose pending `ProviderCommitBatch` snapshots must settle before this command commits.
    pub barrier_threads: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CommitCommandResult {
    pub committed: bool,
    pub result_sequence: EventSequence,
    pub events: Vec<SequencedEvent>,
    pub cancelled_effect_ids: Vec<String>,
    /// Runs whose executors must be interrupted after deletion or a subtree stop.
    pub interrupted_runs: Vec<(String, String)>,
}

type CommitObserver = Arc<dyn Fn(&CommitCommandResult) + Send + Sync>;
type PreparedCommand =
    ControlFlow<EventSequence, (CommitCommandInput, commit_tx::deletion::Signals)>;

type OutboxHook = Arc<dyn Fn(usize, &[String]) + Send + Sync>;
type LaneHook = Arc<dyn Fn(coop_primitives::OutboxLane, usize) + Send + Sync>;

/// Atomic SQLite EventSink combining `orchestration_events`, projections, `orchestration_command_receipts`,
/// and `orchestration_v2_effect_outbox` with `PublishLane` commit-to-publish ordering and `ProviderCommitBatch`.
#[derive(Clone)]
pub struct EventSink {
    pub(crate) provider_catalog: tokio::sync::watch::Sender<()>,
    pub(crate) instance_drivers: Arc<RwLock<HashMap<String, &'static str>>>,
    kernel: Arc<SqliteKernel>,
    publish_lane: PublishLane,
    command_output: crate::CommandOutputHub,
    writes: Arc<WriteQueue>,
    global_tx: broadcast::Sender<Arc<SequencedEvent>>,
    thread_txs: Arc<Mutex<HashMap<String, broadcast::Sender<Arc<SequencedEvent>>>>>,
    publish_count: Arc<AtomicUsize>,
    shell_log: ShellChangeLog,
    batch: Arc<ProviderCommitBatch>,
    outbox_hook: Arc<Mutex<Option<OutboxHook>>>,
    lane_hook: Arc<Mutex<Option<LaneHook>>>,
    async_observer: Option<CommitObserver>,
    recovery_publisher: Option<Arc<Self>>,
}

impl EventSink {
    pub fn new(kernel: Arc<SqliteKernel>) -> Self {
        Self::with_batch(kernel, ProviderCommitBatch::default())
    }

    pub fn with_batch(kernel: Arc<SqliteKernel>, batch: ProviderCommitBatch) -> Self {
        let (global_tx, _) = broadcast::channel(PUBSUB_CHANNEL_CAPACITY);
        let mut sink = Self {
            provider_catalog: tokio::sync::watch::Sender::new(()),
            instance_drivers: Default::default(),
            kernel,
            publish_lane: PublishLane::new(),
            command_output: crate::CommandOutputHub::new(),
            writes: Default::default(),
            global_tx,
            thread_txs: Arc::new(Mutex::new(HashMap::new())),
            publish_count: Arc::new(AtomicUsize::new(0)),
            shell_log: ShellChangeLog::default(),
            batch: Arc::new(batch),
            outbox_hook: Arc::new(Mutex::new(None)),
            lane_hook: Default::default(),
            async_observer: None,
            recovery_publisher: None,
        };
        sink.attach_recovery_publisher();
        sink
    }

    pub fn kernel(&self) -> &Arc<SqliteKernel> {
        &self.kernel
    }

    pub(crate) fn wake_outbox(&self) {
        if let Some(hook) = self.lane_hook.lock().clone() {
            hook(coop_primitives::OutboxLane::Control, 1);
        }
        self.notify_outbox_hook(1, &[]);
    }

    pub(crate) fn set_lane_hook(&self, hook: LaneHook) {
        *self.lane_hook.lock() = Some(hook);
    }

    pub fn publish_lane(&self) -> &PublishLane {
        &self.publish_lane
    }

    pub fn command_output_hub(&self) -> &crate::CommandOutputHub {
        &self.command_output
    }

    pub fn shell_change_log(&self) -> &ShellChangeLog {
        &self.shell_log
    }

    pub fn provider_batch(&self) -> &Arc<ProviderCommitBatch> {
        &self.batch
    }

    /// Updates the live `providerInstanceId -> driver_kind` map for runtime program refreshes.
    pub fn set_instance_drivers(&self, drivers: HashMap<String, &'static str>) {
        *self.instance_drivers.write() = drivers;
    }

    /// Registers a post-commit callback `(enqueued_effect_count, cancelled_effect_ids)` invoked after releasing `publish_lane` and `writes.serial`.
    pub fn set_outbox_hook(&self, hook: OutboxHook) {
        *self.outbox_hook.lock() = Some(hook);
    }

    /// The durable catalog is authoritative. Bursts only need one pending invalidation.
    pub fn subscribe_provider_catalog(&self) -> tokio::sync::watch::Receiver<()> {
        self.provider_catalog.subscribe()
    }

    pub fn subscribe_all(&self) -> broadcast::Receiver<Arc<SequencedEvent>> {
        self.global_tx.subscribe()
    }

    pub fn subscribe_thread(&self, thread_id: &str) -> broadcast::Receiver<Arc<SequencedEvent>> {
        let mut map = self.thread_txs.lock();
        if map.len() >= MAX_THREAD_PUBSUB_CHANNELS {
            map.retain(|_, tx| tx.receiver_count() > 0);
        }
        let tx = map
            .entry(thread_id.to_owned())
            .or_insert_with(|| broadcast::channel(PUBSUB_CHANNEL_CAPACITY).0);
        tx.subscribe()
    }

    pub fn thread_channel_count(&self) -> usize {
        self.thread_txs.lock().len()
    }

    /// Queues a batchable high-frequency provider snapshot for `ProviderCommitBatch`.
    pub fn enqueue_provider_snapshot(
        &self,
        unit: ProviderSnapshotUnit,
    ) -> Result<usize, RuntimeError> {
        self.batch.enqueue(unit)
    }

    /// Attach to the worker's clone only. Receipt replays and failed commits never notify.
    pub fn with_async_observer(mut self, observer: CommitObserver) -> Self {
        self.async_observer = Some(observer);
        self.attach_recovery_publisher();
        self
    }

    pub(super) fn notify_async_observer(&self, result: &CommitCommandResult) {
        if result.committed
            && let Some(observer) = &self.async_observer
        {
            observer(result);
        }
    }

    /// Atomically commits events, projections, command receipt, and outbox rows in one SQLite tx.
    /// Acquires `publish_lane` inside the SQLite write callback before `COMMIT` and holds it across
    /// post-commit `PubSub` + `ShellChangeLog` publication.
    pub async fn commit_command(
        &self,
        input: CommitCommandInput,
    ) -> Result<CommitCommandResult, RuntimeError> {
        let sink = self.clone();
        tokio::task::spawn_blocking(move || {
            let result = sink.submit_settled(input, None)?;
            sink.notify_async_observer(&result);
            Ok::<_, SqliteError>(result)
        })
        .await
        .map_err(|err| RuntimeError::EventSink {
            reason: format!("commit task join failed: {err}"),
        })?
        .map_err(|err| RuntimeError::EventSink {
            reason: err.to_string(),
        })
    }

    /// Synchronous entry point. Gateway uses the base sink (`async_observer == None`);
    /// background runtime workers use a clone with `.with_async_observer(...)`.
    pub fn decide_and_commit(
        &self,
        cmd: coop_orchestrator::CommandEnvelope,
    ) -> Result<CommitCommandResult, SqliteError> {
        if cmd.command.command_type == "checkpoint.rollback" {
            return self.prepare_rollback(cmd)();
        }
        self.decide_as(cmd, "user")
    }

    /// Actor provenance must come from the calling service, never a caller-supplied command id.
    pub fn decide_agent_cancellation(
        &self,
        cmd: coop_orchestrator::CommandEnvelope,
    ) -> Result<CommitCommandResult, SqliteError> {
        if !matches!(
            cmd.command.command_type.as_str(),
            "run.interrupt" | "queued-run.cancel"
        ) || cmd
            .command
            .fields
            .get("runId")
            .and_then(serde_json::Value::as_str)
            .is_none_or(str::is_empty)
        {
            return Err(command::reject("invalid agent cancellation"));
        }
        self.decide_as(cmd, "agent")
    }

    fn decide_as(
        &self,
        cmd: coop_orchestrator::CommandEnvelope,
        actor: &str,
    ) -> Result<CommitCommandResult, SqliteError> {
        let barrier_threads = cmd.barrier_threads();
        let input = CommitCommandInput {
            command_id: cmd.command_id.clone(),
            command_type: cmd.command.command_type.clone(),
            aggregate_kind: "thread".into(),
            aggregate_id: cmd.thread_id.clone(),
            occurred_at: cmd.occurred_at.clone(),
            actor_kind: actor.into(),
            events: Vec::new(),
            effects: Vec::new(),
            cancel_outbox: None,
            barrier_threads,
        };
        let result = self.submit_settled(input, Some(cmd))?;
        self.notify_async_observer(&result);
        Ok(result)
    }

    fn prepare_command(
        tx: &rusqlite::Transaction<'_>,
        mut input: CommitCommandInput,
        command: Option<coop_orchestrator::CommandEnvelope>,
        drivers: Option<&HashMap<String, &'static str>>,
    ) -> Result<PreparedCommand, SqliteError> {
        match sql_check_receipt!(
            tx,
            input.command_id.as_str(),
            input.aggregate_id.as_str(),
            input.command_type.as_str()
        ) {
            ExistingReceiptState::Accepted(seq) => {
                return Ok(ControlFlow::Break(seq));
            }
            ExistingReceiptState::Rejected(reason) => {
                return Err(SqliteError::WriteRejected {
                    reason: format!("command previously rejected: {reason}"),
                });
            }
            ExistingReceiptState::Conflict {
                expected_aggregate_id,
                actual_aggregate_id,
            } => {
                return Err(SqliteError::WriteRejected {
                    reason: format!(
                        "commandId conflict: expected `{expected_aggregate_id}`, got `{actual_aggregate_id}`"
                    ),
                });
            }
            ExistingReceiptState::Absent => {}
        }

        let mut deletion = commit_tx::deletion::Signals::default();
        if input.command_type == "provider.interrupted-usage" {
            recovery::usage::merge(tx, &mut input)?;
        } else if input.command_type == "provider.live-usage" {
            commit_tx::queue::merge_live_usage(tx, &mut input)?;
        } else if input.command_type == "provider.event" {
            let mut checked = std::collections::HashSet::new();
            for event in &input.events {
                if checked.insert(&event.base.thread_id) {
                    commit_tx::deletion::check_not_deleted(tx, &event.base.thread_id)?;
                }
            }
            commit_tx::queue::check_pending_requests(tx, &input)?;
            commit_tx::control::refresh_waiting(tx, &mut input)?;
            recovery::check_owner(tx, &input)?;
            commit_tx::rollback::stage_turns(tx, &mut input)?;
            recovery::prepare_provider_plans(tx, &mut input)?;
            if input.command_id.starts_with("direct:") {
                commit_tx::direct::prepare(tx, &mut input)?;
            }
        }
        if let Some(mut cmd) = command {
            if input.actor_kind == "agent" {
                recovery::cancellation::validate_target(
                    tx,
                    &input.aggregate_id,
                    &cmd.command.fields,
                )?;
            }
            let queued_reason = (input.actor_kind == "agent"
                && input.command_type == "queued-run.cancel")
                .then(|| recovery::cancellation::reason(&cmd.command.fields))
                .flatten();
            let rolling_back: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox WHERE thread_id=?1
                     AND effect_type='provider-thread.rollback' AND status IN ('pending','running'))",
                    [&cmd.thread_id], |row| row.get(0))?;
            if rolling_back
                && !matches!(
                    cmd.command.command_type.as_str(),
                    "run.interrupt"
                        | "thread.stop"
                        | "provider.start-failed"
                        | "thread.delete"
                        | "scratch.delete"
                )
            {
                return Err(command::reject("checkpoint rollback in progress"));
            }
            if cmd.command.command_type == "thread.stop"
                && let Some(limit) = cmd.max_runtime_mode_ceiling
            {
                let mode: String = tx.query_row("SELECT runtime_mode FROM orchestration_v2_projection_threads WHERE thread_id=?1",
                        [&cmd.thread_id], |row| row.get(0))?;
                if serde_json::from_value::<coop_primitives::RuntimeMode>(mode.into())
                    .map_err(command::reject)?
                    > limit
                {
                    return Err(command::reject("Thread exceeds runtime mode ceiling"));
                }
            }
            if cmd.command.command_type == "delegated_task.request"
                && let Some(instance) = cmd.command.fields["modelSelection"]["instanceId"].as_str()
                && let Some(driver) = drivers.and_then(|map| map.get(instance)).copied()
            {
                cmd.command.fields.insert("driver".into(), driver.into());
            }
            match cmd.command.command_type.as_str() {
                "thread.stop" | "run.interrupt" | "provider.start-failed" => {
                    recovery::stop(tx, &mut input, &cmd.command.fields)?;
                    let fields = &cmd.command.fields;
                    if (input.command_type == "thread.stop"
                        || input.command_type == "run.interrupt"
                            && fields.get("holdQueue").and_then(serde_json::Value::as_bool)
                                == Some(true))
                        && fields
                            .get("stopDelegatedTasks")
                            .and_then(serde_json::Value::as_bool)
                            != Some(false)
                    {
                        commit_tx::stop::cascade(tx, &mut input, &cmd, &mut deletion)?;
                    }
                }
                "thread.created.record"
                | "thread.fork"
                | "thread.merge_back"
                | "thread.title.regeneration.complete"
                | "provider.switch"
                | "thread.model-selection.set"
                | "provider-session.detach" => commit_tx::branch::apply(tx, &mut input, &cmd)?,
                "checkpoint.rollback" => commit_tx::rollback::apply(tx, &mut input, &cmd)?,
                "agent-session.import" | "thread.project.adopt-folder" | "scratch.delete" => {
                    commit_tx::import::apply(tx, &mut input, &cmd, &mut deletion)?
                }
                _ => command::decide_in_transaction!(tx, input, cmd, drivers, deletion),
            }
            for event in &mut input.events {
                let p = &mut event.payload;
                if event.event_type == "run.updated"
                    && p["status"] == "cancelled"
                    && let Some(reason) = &queued_reason
                {
                    p["reason"] = serde_json::json!(reason);
                }
                if event.event_type == "provider-thread.updated"
                    && p["status"] == "not_loaded"
                    && let Some(instance) = p["providerInstanceId"].as_str()
                    && let Some(driver) = drivers.and_then(|map| map.get(instance))
                {
                    p["driver"] = serde_json::json!(driver);
                }
                if input.command_type == "provider.start-failed"
                    && event.event_type == "run.updated"
                    && event.base.driver.is_none()
                {
                    let resolved = p["providerInstanceId"]
                        .as_str()
                        .and_then(|id| drivers.and_then(|map| map.get(id).copied()))
                        .or_else(|| p["modelSelection"]["provider"].as_str())
                        .or_else(|| p["providerInstanceId"].as_str());
                    event.base.driver = resolved.map(str::to_owned);
                }
            }
        }
        commit_tx::control::bind_stops(tx, &mut input)?;
        commit_tx::delegation::settle(tx, &mut input)?;
        launch::project(tx, &mut input)?;
        Self::lineage_notifications(tx, &mut input)?;
        Ok(ControlFlow::Continue((input, deletion)))
    }

    fn stage_command(
        tx: &rusqlite::Transaction<'_>,
        input: CommitCommandInput,
        command: Option<coop_orchestrator::CommandEnvelope>,
        drivers: Option<&HashMap<String, &'static str>>,
    ) -> Result<CommitTxOutput, SqliteError> {
        let compacted_run = commit_tx::queue::compacted_run(&input);
        let (mut input, deletion) = match Self::prepare_command(tx, input, command, drivers)? {
            ControlFlow::Continue(prepared) => prepared,
            ControlFlow::Break(sequence) => return Ok(CommitTxOutput::Replayed(sequence)),
        };
        if matches!(
            input.command_type.as_str(),
            "thread.delete" | "scratch.delete"
        ) {
            // Settlement can append updates for a delegated child's parent.
            input
                .events
                .sort_by_key(|event| event.event_type == "thread.deleted");
        }
        let mut stored = Vec::with_capacity(input.events.len());
        let mut last_seq: i64 = tx.query_row(
            "SELECT COALESCE(MAX(sequence), 0) FROM orchestration_events",
            [],
            |r| r.get(0),
        )?;
        for mut ev in input.events {
            let compacted = compacted_run.is_some() && compacted_run == ev.base.run_id;
            if ev.event_type == "provider-turn.updated" {
                crate::event_sink_sql::provider_turn::merge_prior(tx, &mut ev, compacted)?;
            } else if ev.event_type == "provider-thread.updated"
                && input.command_type == "provider.event"
                && !input.command_id.starts_with("rollback-result:")
            {
                commit_tx::queue::merge_context(tx, &mut ev, compacted)?;
            }
            let stream_id = if input.aggregate_kind == "thread" {
                ev.base.thread_id.clone()
            } else {
                input.aggregate_id.clone()
            };
            let (seq, stream_version, payload_json) = sql_append_event!(
                tx,
                ev,
                input.aggregate_kind.as_str(),
                stream_id.as_str(),
                Some(input.command_id.as_str()),
                input.actor_kind.as_str()
            );
            if let Some(thread) = sql_apply_projection!(tx, ev, seq, payload_json.as_ref()) {
                ev.payload = thread;
            }
            last_seq = seq;
            stored.push(SequencedEvent {
                sequence: EventSequence(seq),
                aggregate_kind: input.aggregate_kind.clone(),
                stream_id,
                stream_version,
                command_id: Some(input.command_id.clone()),
                event: ev,
            });
        }

        let outbox_now_ms = crate::effect_outbox_store::effect_outbox_sql::normalize_outbox_ts_ms(
            input.occurred_at.as_str(),
        );
        sql_enqueue_outbox!(
            tx,
            input.command_id.as_str(),
            outbox_now_ms.as_str(),
            &input.effects
        );
        let mut cancelled = match &input.cancel_outbox {
            Some(filter) => sql_cancel_outbox!(tx, filter, outbox_now_ms.as_str()),
            None => Vec::new(),
        };
        cancelled.extend(deletion.cancelled_effect_ids);
        cancelled.extend(crate::event_sink_sql::cancel_terminal_replies(
            tx,
            &stored,
            outbox_now_ms.as_str(),
        )?);
        sql_upsert_receipt!(
            tx,
            input.command_id.as_str(),
            input.aggregate_kind.as_str(),
            input.aggregate_id.as_str(),
            input.command_type.as_str(),
            input.occurred_at.as_str(),
            last_seq,
            ReceiptStatus::Accepted,
            Option::<&str>::None
        );

        let mut lane_counts = [0; 4];
        for effect in &input.effects {
            lane_counts[effect.effect_type.lane().as_u8() as usize] += 1;
        }
        Ok(CommitTxOutput::Committed {
            lane_counts,
            result_sequence: EventSequence(last_seq),
            events: stored,
            cancelled_effect_ids: cancelled,
            interrupted_runs: deletion.interrupted_runs,
            enqueued_effect_ids: input.effects.into_iter().map(|e| e.effect_id).collect(),
        })
    }
}

#[path = "event_sink_publish.rs"]
mod publish;

#[path = "commit_tx.rs"]
pub(crate) mod commit_tx;
use commit_tx::*;
