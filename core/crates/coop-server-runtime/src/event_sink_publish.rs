//! Register the effects of successful transactions before publishing their events.
use super::*;

impl EventSink {
    pub(super) fn publish_result(
        &self,
        tx_out: CommitTxOutput,
    ) -> (CommitCommandResult, usize, Vec<String>) {
        self.publish_staged(tx_out, true)
    }

    pub(super) fn publish_staged(
        &self,
        tx_out: CommitTxOutput,
        live: bool,
    ) -> (CommitCommandResult, usize, Vec<String>) {
        match tx_out {
            CommitTxOutput::Replayed(result_sequence) => (
                CommitCommandResult {
                    committed: false,
                    result_sequence,
                    events: Vec::new(),
                    cancelled_effect_ids: Vec::new(),
                    interrupted_runs: Vec::new(),
                },
                0,
                Vec::new(),
            ),
            CommitTxOutput::Committed {
                lane_counts,
                result_sequence,
                events,
                cancelled_effect_ids,
                interrupted_runs,
                enqueued_effect_ids,
            } => {
                let result = CommitCommandResult {
                    committed: true,
                    result_sequence,
                    events,
                    cancelled_effect_ids,
                    interrupted_runs,
                };
                let count = enqueued_effect_ids.len();
                if live {
                    self.record_live_commit(&result, enqueued_effect_ids);
                }
                self.publish_under_lane(&result.events);
                if count != 0
                    && let Some(wake) = self.lane_hook.lock().clone()
                {
                    for (index, n) in lane_counts.into_iter().enumerate() {
                        if n != 0
                            && let Some(lane) = coop_primitives::OutboxLane::from_u8(index as u8)
                        {
                            wake(lane, n);
                        }
                    }
                }
                let cancelled = result.cancelled_effect_ids.clone();
                (result, count, cancelled)
            }
        }
    }

    fn publish_under_lane(&self, events: &[SequencedEvent]) {
        for ev in events {
            self.command_output.publish(&ev.event);
            self.publish_event(
                ev.sequence,
                &ev.aggregate_kind,
                &ev.stream_id,
                &ev.event,
                || Arc::new(ev.clone()),
            );
        }
    }

    pub(super) fn publish_owned_under_lane(&self, events: Vec<SequencedEvent>) {
        for ev in events {
            self.command_output.publish(&ev.event);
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

    pub(super) fn notify_outbox_hook(
        &self,
        enqueued_effects: usize,
        cancelled_effect_ids: &[String],
    ) {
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
