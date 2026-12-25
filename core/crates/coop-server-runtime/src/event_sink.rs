//! @layer L3
//! @purpose Atomic SQLite EventSink, PublishLane commit-to-publish ordering lock, ShellChangeLog, PubSub & ProviderCommitBatch
//! @invariants PublishLane acquired INSIDE SQLite tx before COMMIT and held across post-commit PubSub + ShellChangeLog; 4 snapshot types batched with per-unit SAVEPOINT isolation and per-thread write barriers
//! @public-surface PROVIDER_BATCH_MAX_UNITS, PROVIDER_BATCH_MAX_BYTES, PROVIDER_BATCH_HOLD_MS, PROVIDER_BATCH_MAX_QUEUED, PublishLane, PublishLaneGuard, ShellChangeEntry, ShellChangeLog, CommitCommandInput, CommitCommandResult, ProviderSnapshotUnit, ProviderBatchUnitOutcome, ProviderCommitBatch, EventSink, is_batchable_snapshot_type, coalesce_snapshot_stream

use std::collections::HashMap;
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
mod recovery;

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
}

type CommitObserver = Arc<dyn Fn(&CommitCommandResult) + Send + Sync>;

type OutboxHook = Arc<dyn Fn(usize, &[String]) + Send + Sync>;

/// Atomic SQLite EventSink combining `orchestration_events`, projections, `orchestration_command_receipts`,
/// and `orchestration_v2_effect_outbox` with `PublishLane` commit-to-publish ordering and `ProviderCommitBatch`.
#[derive(Clone)]
pub struct EventSink {
    pub(crate) instance_drivers: Arc<RwLock<HashMap<String, &'static str>>>,
    kernel: Arc<SqliteKernel>,
    publish_lane: PublishLane,
    writes: Arc<WriteQueue>,
    global_tx: broadcast::Sender<Arc<SequencedEvent>>,
    thread_txs: Arc<Mutex<HashMap<String, broadcast::Sender<Arc<SequencedEvent>>>>>,
    publish_count: Arc<AtomicUsize>,
    shell_log: ShellChangeLog,
    batch: Arc<ProviderCommitBatch>,
    outbox_hook: Arc<Mutex<Option<OutboxHook>>>,
    async_observer: Option<CommitObserver>,
}

impl EventSink {
    pub fn new(kernel: Arc<SqliteKernel>) -> Self {
        Self::with_batch(kernel, ProviderCommitBatch::default())
    }

    pub fn with_batch(kernel: Arc<SqliteKernel>, batch: ProviderCommitBatch) -> Self {
        let (global_tx, _) = broadcast::channel(PUBSUB_CHANNEL_CAPACITY);
        Self {
            instance_drivers: Default::default(),
            kernel,
            publish_lane: PublishLane::new(),
            writes: Default::default(),
            global_tx,
            thread_txs: Arc::new(Mutex::new(HashMap::new())),
            publish_count: Arc::new(AtomicUsize::new(0)),
            shell_log: ShellChangeLog::default(),
            batch: Arc::new(batch),
            outbox_hook: Arc::new(Mutex::new(None)),
            async_observer: None,
        }
    }

    pub fn kernel(&self) -> &Arc<SqliteKernel> {
        &self.kernel
    }

    pub fn publish_lane(&self) -> &PublishLane {
        &self.publish_lane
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

    /// Per-thread write barrier: flushes pending `ProviderCommitBatch` units touching `threads`
    /// before an ordinary command begins its SQLite transaction.
    pub async fn barrier_for_threads(&self, threads: &[String]) -> Result<(), RuntimeError> {
        let sink = self.clone();
        let threads = threads.to_vec();
        tokio::task::spawn_blocking(move || {
            let _guard = sink.writes.serial.lock();
            sink.flush_before(&threads)
        }).await.map_err(|err| RuntimeError::EventSink { reason: err.to_string() })?
    }

    /// Attach to the worker's clone only. Receipt replays and failed commits never notify.
    pub fn with_async_observer(mut self, observer: CommitObserver) -> Self {
        self.async_observer = Some(observer);
        self
    }

    /// Atomically commits events, projections, command receipt, and outbox rows in one SQLite tx.
    /// Acquires `publish_lane` inside the SQLite write callback before `COMMIT` and holds it across
    /// post-commit `PubSub` + `ShellChangeLog` publication.
    pub async fn commit_command(
        &self,
        input: CommitCommandInput,
    ) -> Result<CommitCommandResult, RuntimeError> {
        let mut barrier_threads = input.barrier_threads.clone();
        if input.aggregate_kind == "thread" && !barrier_threads.contains(&input.aggregate_id) {
            barrier_threads.push(input.aggregate_id.clone());
        }
        for ev in &input.events {
            if !barrier_threads.contains(&ev.base.thread_id) {
                barrier_threads.push(ev.base.thread_id.clone());
            }
        }
        let sink = self.clone();
        tokio::task::spawn_blocking(move || {
            let result = sink.submit_ordered(input, None, barrier_threads)?;
            if result.committed && let Some(observer) = &sink.async_observer {
                observer(&result);
            }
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

    /// Synchronous gateway entry point. The caller serializes shell publications.
    pub fn decide_and_commit(
        &self,
        cmd: coop_orchestrator::CommandEnvelope,
    ) -> Result<CommitCommandResult, SqliteError> {
        let mut barrier_threads = vec![cmd.thread_id.clone()];
        if let Some(ids)=cmd.command.fields.get("delegatedThreadIds").and_then(serde_json::Value::as_array){
            barrier_threads.extend(ids.iter().filter_map(serde_json::Value::as_str).map(str::to_owned));
        }
        for key in ["sourceThreadId", "targetThreadId", "parentThreadId", "childThreadId"] {
            if let Some(id) = cmd.command.fields.get(key).and_then(serde_json::Value::as_str) {
                barrier_threads.push(id.to_owned());
            }
        }
        let input = CommitCommandInput {
            command_id: cmd.command_id.clone(),
            command_type: cmd.command.command_type.clone(),
            aggregate_kind: "thread".into(),
            aggregate_id: cmd.thread_id.clone(),
            occurred_at: cmd.occurred_at.clone(),
            actor_kind: "user".into(),
            events: Vec::new(),
            effects: Vec::new(),
            cancel_outbox: None,
            barrier_threads: Vec::new(),
        };
        self.submit_ordered(input, Some(cmd), barrier_threads)
    }

    fn stage_command(
        tx: &rusqlite::Transaction<'_>,
        mut input: CommitCommandInput,
        command: Option<coop_orchestrator::CommandEnvelope>,
        drivers: Option<&HashMap<String, &'static str>>,
    ) -> Result<CommitTxOutput, SqliteError> {
            match sql_check_receipt!(tx, input.command_id.as_str(), input.aggregate_id.as_str(), input.command_type.as_str())
            {
                ExistingReceiptState::Accepted(seq) => {
                    return Ok(CommitTxOutput::Replayed(seq));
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

            if input.command_type == "provider.event" {
                recovery::check_owner(tx, &input)?;
            }
            if let Some(mut cmd) = command {
                let rolling_back: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox WHERE thread_id=?1
                     AND effect_type='provider-thread.rollback' AND status IN ('pending','running'))",
                    [&cmd.thread_id], |row| row.get(0))?;
                if rolling_back && !matches!(cmd.command.command_type.as_str(), "run.interrupt" | "thread.stop" | "provider.start-failed") {
                    return Err(command::reject("checkpoint rollback in progress"));
                }
                match cmd.command.command_type.as_str() {
                    "thread.stop" | "run.interrupt" | "provider.start-failed" => recovery::stop(tx, &mut input, &cmd.command.fields)?,
                    "thread.created.record" | "thread.fork" | "thread.merge_back" |
                    "thread.title.regeneration.complete" | "provider.switch" | "thread.model-selection.set" | "provider-session.detach" =>
                        commit_tx::branch::apply(tx, &mut input, &cmd)?,
                    "checkpoint.rollback" => commit_tx::rollback::apply(tx, &mut input, &cmd)?,
                    "agent-session.import" | "thread.project.adopt-folder" | "scratch.delete" =>
                        commit_tx::import::apply(tx, &mut input, &cmd)?,
                    _ => command::decide_in_transaction!(tx, input, cmd, drivers),
                }
                for event in &mut input.events {
                    let p = &mut event.payload;
                    if event.event_type == "provider-thread.updated" && p["status"] == "not_loaded"
                        && let Some(instance) = p["providerInstanceId"].as_str()
                        && let Some(driver) = drivers.and_then(|map| map.get(instance))
                    {
                        p["driver"] = serde_json::json!(driver);
                    }
                }
            }
            commit_tx::delegation::settle(tx, &mut input)?;
            let mut stored = Vec::with_capacity(input.events.len());
            let mut last_seq: i64 = tx.query_row(
                "SELECT COALESCE(MAX(sequence), 0) FROM orchestration_events",
                [],
                |r| r.get(0),
            )?;
            for ev in input.events {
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
                sql_apply_projection!(tx, ev, seq, payload_json.as_ref());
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

            let effects_count = input.effects.len();
            let outbox_now_ms = crate::effect_outbox_store::effect_outbox_sql::normalize_outbox_ts_ms(
                input.occurred_at.as_str(),
            );
            sql_enqueue_outbox!(
                tx,
                input.command_id.as_str(),
                outbox_now_ms.as_str(),
                &input.effects
            );
            let cancelled = match &input.cancel_outbox {
                Some(filter) => sql_cancel_outbox!(tx, filter, outbox_now_ms.as_str()),
                None => Vec::new(),
            };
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

            Ok(CommitTxOutput::Committed {
                result_sequence: EventSequence(last_seq),
                events: stored,
                cancelled_effect_ids: cancelled,
                enqueued_effects: effects_count,
            })
    }

    fn publish_result(&self, tx_out: CommitTxOutput) -> (CommitCommandResult, usize, Vec<String>) {
        match tx_out {
            CommitTxOutput::Replayed(result_sequence) => (
                CommitCommandResult {
                    committed: false,
                    result_sequence,
                    events: Vec::new(),
                    cancelled_effect_ids: Vec::new(),
                },
                0,
                Vec::new(),
            ),
            CommitTxOutput::Committed {
                result_sequence,
                events,
                cancelled_effect_ids,
                enqueued_effects,
            } => {
                self.publish_under_lane(&events);
                let cancelled_for_hook = cancelled_effect_ids.clone();
                (
                    CommitCommandResult {
                        committed: true,
                        result_sequence,
                        events,
                        cancelled_effect_ids,
                    },
                    enqueued_effects,
                    cancelled_for_hook,
                )
            }
        }
    }

    /// Flushes up to `64` coalesced snapshot units / `1 MiB` inside one SQLite transaction
    /// with per-unit `SAVEPOINT` isolation and `PublishLane` post-commit ordering.
    pub async fn flush_provider_batch(
        &self,
    ) -> Result<Vec<ProviderBatchUnitOutcome>, RuntimeError> {
        let sink = self.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = sink.writes.serial.lock();
            sink.write_snapshots()
        }).await.map_err(|err|RuntimeError::EventSink{reason:err.to_string()})?
    }

    fn publish_under_lane(&self, events: &[SequencedEvent]) {
        for ev in events {
            self.publish_event(
                ev.sequence,
                &ev.aggregate_kind,
                &ev.stream_id,
                &ev.event,
                || Arc::new(ev.clone()),
            );
        }
    }

    fn publish_owned_under_lane(&self, events: Vec<SequencedEvent>) {
        for ev in events {
            let seq = ev.sequence;
            let agg_kind = ev.aggregate_kind.clone();
            let stream_id = ev.stream_id.clone();
            let event_type_deleted = ev.event.event_type == "thread.deleted";
            let base_thread_id = if event_type_deleted {
                Some(ev.event.base.thread_id.clone())
            } else {
                None
            };
            self.publish_event_raw(
                seq,
                &agg_kind,
                &stream_id,
                base_thread_id.as_deref(),
                || Arc::new(ev),
            );
        }
    }

    fn notify_outbox_hook(&self, enqueued_effects: usize, cancelled_effect_ids: &[String]) {
        if let Some(hook) = self.outbox_hook.lock().clone()
            && (enqueued_effects > 0 || !cancelled_effect_ids.is_empty())
        {
            hook(enqueued_effects, cancelled_effect_ids);
        }
    }

    fn publish_event(
        &self,
        sequence: EventSequence,
        aggregate_kind: &str,
        stream_id: &str,
        event: &OrchestrationDomainEvent,
        make_shared: impl FnOnce() -> Arc<SequencedEvent>,
    ) {
        let deleted_tid =
            (event.event_type == "thread.deleted").then_some(event.base.thread_id.as_str());
        self.publish_event_raw(
            sequence,
            aggregate_kind,
            stream_id,
            deleted_tid,
            make_shared,
        );
    }

    fn publish_event_raw(
        &self,
        sequence: EventSequence,
        aggregate_kind: &str,
        stream_id: &str,
        deleted_thread_id: Option<&str>,
        make_shared: impl FnOnce() -> Arc<SequencedEvent>,
    ) {
        self.shell_log.record(aggregate_kind, stream_id, sequence);
        let send_global = self.global_tx.receiver_count() > 0;
        let thread_tx = {
            let mut map = self.thread_txs.lock();
            let tx = if let Some(tid) = deleted_thread_id {
                if tid != stream_id {
                    map.remove(tid);
                }
                map.remove(stream_id)
            } else if let Some(tx) = map.get(stream_id) {
                if tx.receiver_count() == 0 {
                    map.remove(stream_id);
                    None
                } else {
                    Some(tx.clone())
                }
            } else {
                None
            };
            let count = self.publish_count.fetch_add(1, Ordering::Relaxed) + 1;
            if count.is_multiple_of(THREAD_PUBSUB_PRUNE_INTERVAL) && !map.is_empty() {
                map.retain(|_, sender| sender.receiver_count() > 0);
            }
            tx
        };
        if send_global || thread_tx.is_some() {
            let shared = make_shared();
            if send_global {
                let _ = self.global_tx.send(Arc::clone(&shared));
            }
            if let Some(tx) = thread_tx {
                let _ = tx.send(shared);
            }
        }
    }
}

#[path = "commit_tx.rs"]
pub(crate) mod commit_tx;
use commit_tx::*;
