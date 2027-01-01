//! Order gateway commands and provider writes without making a runtime task own a lock across await.
use super::*;
use std::collections::VecDeque;
use std::sync::mpsc;

type Outcome = Result<CommitCommandResult, SqliteError>;

struct Pending {
    input: CommitCommandInput,
    command: Option<coop_orchestrator::CommandEnvelope>,
    barriers: Vec<String>,
    reply: mpsc::Sender<Outcome>,
}

#[derive(Default)]
pub(super) struct WriteQueue {
    pub(super) serial: Mutex<()>,
    pending: Mutex<VecDeque<Pending>>,
}

impl EventSink {
    /// Flushes up to `64` coalesced snapshot units / `1 MiB` inside one SQLite transaction
    /// with per-unit `SAVEPOINT` isolation and `PublishLane` post-commit ordering.
    pub async fn flush_provider_batch(
        &self,
    ) -> Result<Vec<ProviderBatchUnitOutcome>, RuntimeError> {
        let sink = self.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = sink.writes.serial.lock();
            sink.write_snapshots()
        })
        .await
        .map_err(|err| RuntimeError::EventSink {
            reason: err.to_string(),
        })?
    }

    pub(super) fn flush_before(&self, threads: &[String]) -> Result<(), RuntimeError> {
        self.batch.waiting_writers.fetch_add(1, Ordering::AcqRel);
        let _waiting = WaitingWriterGuard {
            counter: &self.batch.waiting_writers,
        };
        while self.batch.has_pending_for(threads) {
            self.write_snapshots()?;
        }
        Ok(())
    }

    pub(super) fn submit_ordered(
        &self,
        input: CommitCommandInput,
        command: Option<coop_orchestrator::CommandEnvelope>,
        barriers: Vec<String>,
    ) -> Outcome {
        let (reply, result) = mpsc::channel();
        self.writes.pending.lock().push_back(Pending {
            input,
            command,
            barriers,
            reply,
        });
        loop {
            let (hooks, deliveries) = {
                let _guard = self.writes.serial.lock();
                match result.try_recv() {
                    Ok(outcome) => return outcome,
                    Err(mpsc::TryRecvError::Disconnected) => return Err(SqliteError::ShuttingDown),
                    Err(mpsc::TryRecvError::Empty) => {}
                }
                let group: Vec<_> = {
                    let mut queue = self.writes.pending.lock();
                    let count = queue.len().min(PROVIDER_BATCH_MAX_UNITS);
                    queue.drain(..count).collect()
                };
                let mut barriers = Vec::new();
                let mut commands = Vec::new();
                let mut replies = Vec::new();
                for item in group {
                    barriers.extend(item.barriers);
                    commands.push((item.input, item.command));
                    replies.push(item.reply);
                }
                let outcome = self
                    .flush_before(&barriers)
                    .map_err(command::reject)
                    .and_then(|()| {
                        let lane = self.publish_lane.clone();
                        let drivers = self.instance_drivers.read().clone();
                        self.kernel.submit_write(move |tx| {
                            let mut outcomes = Vec::with_capacity(commands.len());
                            for (input, cmd) in commands {
                                tx.execute_batch("SAVEPOINT sink_command")?;
                                let staged = Self::stage_command(tx, input, cmd, Some(&drivers));
                                if staged.is_err() {
                                    tx.execute_batch("ROLLBACK TO sink_command")?;
                                }
                                tx.execute_batch("RELEASE sink_command")?;
                                outcomes.push(staged);
                            }
                            // Acquiring this per command would deadlock the second unit before COMMIT.
                            Ok((lane.acquire_blocking(), outcomes))
                        })
                    });
                let mut hooks = Vec::new();
                let mut deliveries = Vec::with_capacity(replies.len());
                match outcome {
                    Ok((lane_guard, staged)) => {
                        for (reply, unit) in replies.into_iter().zip(staged) {
                            let mapped = unit.map(|output| {
                                let (res, enq, canc) = self.publish_result(output);
                                if enq > 0 || !canc.is_empty() {
                                    hooks.push((enq, canc));
                                }
                                res
                            });
                            deliveries.push((reply, mapped));
                        }
                        drop(lane_guard);
                    }
                    Err(error) => {
                        for reply in replies {
                            deliveries.push((reply, Err(error.clone())));
                        }
                    }
                }
                (hooks, deliveries)
            };
            // Both `writes.serial` and `PublishLaneGuard` are released before invoking hooks.
            for (enq, canc) in hooks {
                self.notify_outbox_hook(enq, &canc);
            }
            for (reply, outcome) in deliveries {
                let _ = reply.send(outcome);
            }
            match result.try_recv() {
                Ok(outcome) => return outcome,
                Err(mpsc::TryRecvError::Disconnected) => return Err(SqliteError::ShuttingDown),
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
    }

    pub(super) fn write_snapshots(&self) -> Result<Vec<ProviderBatchUnitOutcome>, RuntimeError> {
        struct RequeueOnDrop {
            groups: Option<Vec<Vec<ProviderSnapshotUnit>>>,
            requeue: Arc<Mutex<Vec<ProviderSnapshotUnit>>>,
        }
        impl Drop for RequeueOnDrop {
            fn drop(&mut self) {
                if let Some(groups) = self.groups.take() {
                    let mut dst = self.requeue.lock();
                    for group in groups {
                        dst.extend(group);
                    }
                }
            }
        }
        let raw = self.batch.take_raw_batch(Instant::now());
        if raw.is_empty() {
            return Ok(Vec::new());
        }
        let requeue = Arc::new(Mutex::new(Vec::new()));
        let mut guard_groups = RequeueOnDrop {
            groups: Some(crate::event_sink_batch::snapshot_groups(raw)),
            requeue: Arc::clone(&requeue),
        };
        let lane = self.publish_lane.clone();
        let tx_res = self.kernel.submit_write(move |tx| {
            let mut outcomes = Vec::new();
            let mut winners: Vec<(usize, usize, EventSequence, i64)> = Vec::new();
            if let Some(groups) = guard_groups.groups.as_ref() {
                outcomes.reserve(groups.len());
                for (idx, group) in groups.iter().enumerate() {
                    for (u_idx, unit) in group.iter().enumerate().rev() {
                        let sp_name = format!("pcb_{idx}");
                        tx.execute_batch(&format!("SAVEPOINT {sp_name}"))?;
                        let unit_res: Result<(EventSequence, i64), SqliteError> = (|| {
                            if let Some(reason) = &unit.fail_savepoint_reason {
                                return Err(SqliteError::WriteRejected {
                                    reason: reason.clone(),
                                });
                            }
                            if unit.thread_id != unit.event.base.thread_id {
                                return Err(command::reject("snapshot thread mismatch"));
                            }
                            commit_tx::deletion::check_not_deleted(tx, &unit.thread_id)?;
                            if let Some(run) = unit
                                .event
                                .base
                                .run_id
                                .as_deref()
                                .or_else(|| unit.event.payload["runId"].as_str())
                            {
                                recovery::check_run(tx, &unit.thread_id, run)?;
                            }
                            let (seq, stream_version, payload_json) = sql_append_event!(
                                tx,
                                unit.event,
                                "thread",
                                unit.thread_id.as_str(),
                                Option::<&str>::None,
                                "provider",
                                unit.payload_json.as_deref()
                            );
                            let thread =
                                sql_apply_projection!(tx, unit.event, seq, payload_json.as_ref());
                            debug_assert!(
                                thread.is_none(),
                                "thread commands cannot be batched as provider snapshots"
                            );
                            Ok((EventSequence(seq), stream_version))
                        })(
                        );
                        match unit_res {
                            Ok((seq, stream_version)) => {
                                tx.execute_batch(&format!("RELEASE {sp_name}"))?;
                                outcomes.push(ProviderBatchUnitOutcome::Committed(seq));
                                winners.push((idx, u_idx, seq, stream_version));
                                break;
                            }
                            Err(err) => {
                                tx.execute_batch(&format!(
                                    "ROLLBACK TO {sp_name}; RELEASE {sp_name}"
                                ))?;
                                outcomes
                                    .push(ProviderBatchUnitOutcome::RolledBack(err.to_string()));
                            }
                        }
                    }
                }
            }
            let lane_guard = (!winners.is_empty()).then(|| lane.acquire_blocking());
            let mut staged = Vec::with_capacity(winners.len());
            if let Some(mut groups) = guard_groups.groups.take() {
                for (idx, u_idx, sequence, stream_version) in winners {
                    let unit = groups[idx].swap_remove(u_idx);
                    staged.push(SequencedEvent {
                        sequence,
                        aggregate_kind: String::from("thread"),
                        stream_id: unit.thread_id,
                        stream_version,
                        command_id: None,
                        event: unit.event,
                    });
                }
            }
            Ok((lane_guard, outcomes, staged))
        });
        let (lane_guard, outcomes, staged) = tx_res.map_err(|err| {
            let pending = std::mem::take(&mut *requeue.lock());
            self.batch.requeue_front(pending);
            RuntimeError::EventSink {
                reason: err.to_string(),
            }
        })?;
        if let Some(guard) = lane_guard {
            self.publish_owned_under_lane(staged);
            drop(guard);
        }
        Ok(outcomes)
    }
}
