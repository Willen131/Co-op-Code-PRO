//! Forward events in sequence order.
use super::*;

// Avoid queuing expensive reads for disconnected clients. A blocking task
// already executing SQLite will finish on the blocking pool.
pub(super) async fn refresh_snapshot(
    tx: &mpsc::Sender<Value>,
    read: impl Fn() -> Result<Value, GatewayError> + Send + Sync + 'static,
) -> Option<Value> {
    let read = Arc::new(read);
    // Keep the receiver registered across retries. Rows covered by the final
    // snapshot will be skipped using its sequence, and later rows stay queued.
    for delay_ms in [0, 50, 200] {
        if delay_ms > 0 {
            tokio::select! {
                _ = tx.closed() => return None,
                _ = tokio::time::sleep(std::time::Duration::from_millis(delay_ms)) => {}
            }
        }
        if tx.is_closed() {
            return None;
        }
        let attempt = Arc::clone(&read);
        let mut job = tokio::task::spawn_blocking(move || attempt());
        let result = tokio::select! {
            _ = tx.closed() => {
                job.abort();
                return None;
            }
            result = &mut job => result,
        };
        if let Ok(Ok(snapshot)) = result
            && snapshot["snapshotSequence"].is_u64()
            && snapshot["eventLogId"]
                .as_str()
                .is_some_and(|id| !id.is_empty())
        {
            return Some(snapshot);
        }
    }
    // Closing the channel alone is translated to a successful stream exit.
    let _ = tx.send(Value::from(crate::ws_rpc::RESYNC_FAILED)).await;
    None
}

pub(super) fn project_live_event(
    event: &coop_contracts::OrchestrationDomainEvent,
) -> coop_contracts::OrchestrationDomainEvent {
    use coop_orchestrator::WireProjector;
    let payload = match event.event_type.as_str() {
        "turn-item.updated" => WireProjector::project_turn_item_for_wire(&event.payload),
        "checkpoint.captured" => {
            crate::projection_sql_thread::project_checkpoint_for_wire(&event.payload)
        }
        "context-handoff.created" | "context-handoff.updated" => {
            WireProjector::project_context_handoff_for_wire(&event.payload)
        }
        "context-transfer.created" | "context-transfer.updated" => {
            WireProjector::project_context_transfer_for_wire(&event.payload)
        }
        _ => event.payload.clone(),
    };
    coop_contracts::OrchestrationDomainEvent {
        event_type: event.event_type.clone(),
        base: event.base.clone(),
        payload,
    }
}

type SharedRow = Arc<coop_server_runtime::event_sink::SequencedEvent>;

async fn emit_live_events(
    deduper: &mut Option<coop_orchestrator::LiveBodyDeduper>,
    batch: Vec<coop_orchestrator::SequencedLiveEvent<SharedRow>>,
    tx: &mpsc::Sender<Value>,
) -> bool {
    for ready in batch {
        let mut event = project_live_event(&ready.event.event);
        if let Some(deduper) = deduper {
            event = deduper.dedupe_owned(event);
        }
        if tx.send(event_frame(ready.sequence, event)).await.is_err() {
            return false;
        }
    }
    true
}

pub(super) fn event_frame(
    sequence: u64,
    mut event: coop_contracts::OrchestrationDomainEvent,
) -> Value {
    if event.event_type == "thread.visited" {
        event.event_type = "thread.visit-recorded".into();
        event.payload = json!({"lastVisitedAt": event.payload["visitedAt"]});
    }
    let payload = event.payload.take();
    let mut item = json!({"kind": "event", "sequence": sequence, "event": event});
    item["event"]["payload"] = payload;
    item
}

pub(super) async fn forward_thread(
    shell: Arc<ShellStore>,
    thread_id: String,
    options: ThreadOptions,
    mut sequence: u64,
    mut events: broadcast::Receiver<Arc<coop_server_runtime::event_sink::SequencedEvent>>,
    tx: mpsc::Sender<Value>,
) {
    use coop_orchestrator::{
        COALESCE_WINDOW_MS, LiveBodyDeduper, LiveEventCoalescer, SequencedLiveEvent,
    };
    let mut deduper = options.query.dedupe_bodies.then(LiveBodyDeduper::new);
    let mut coalescer = LiveEventCoalescer::<SharedRow>::default();
    let epoch = tokio::time::Instant::now();
    let mut flush_at: Option<tokio::time::Instant> = None;
    loop {
        let sleep_fut = async {
            match flush_at {
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = tx.closed() => return,
            () = sleep_fut => {
                flush_at = None;
                let ready = coalescer.flush();
                if !emit_live_events(&mut deduper, ready, &tx).await { return; }
            }
            result = events.recv() => match result {
                // The snapshot can cover several queued events from one transaction.
                Ok(row) if u64::try_from(row.sequence.as_i64()).is_ok_and(|n| n <= sequence) => continue,
                Ok(row) if !resume::needs_projection(&row.event) => {
                    let Ok(next) = u64::try_from(row.sequence.as_i64()) else { return };
                    sequence = next;
                    let now = tokio::time::Instant::now();
                    let received_at_ms = i64::try_from(now.saturating_duration_since(epoch).as_millis()).unwrap_or(i64::MAX);
                    let ready = coalescer.push_with(SequencedLiveEvent {
                        sequence: next,
                        received_at_ms,
                        event: row,
                    }, |row| &row.event);
                    let buffered = ready.last().is_none_or(|e| e.sequence != next);
                    if !ready.is_empty() {
                        flush_at = None;
                        if !emit_live_events(&mut deduper, ready, &tx).await { return; }
                    }
                    if buffered {
                        let window_ms = u64::try_from(COALESCE_WINDOW_MS).unwrap_or(50);
                        flush_at.get_or_insert_with(|| now + std::time::Duration::from_millis(window_ms));
                    } else {
                        flush_at = None;
                    }
                }
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {
                    let _ = coalescer.flush();
                    flush_at = None;
                    if let Some(cache) = &mut deduper {
                        *cache = LiveBodyDeduper::new();
                    }
                    events = events.resubscribe();
                    let store = Arc::clone(&shell);
                    let id = thread_id.clone();
                    let options = options.clone();
                    let Some(snap) = refresh_snapshot(&tx, move || {
                        thread_snapshot(&store, &id, &options)
                    }).await else { return };
                    let Some(next) = snap["snapshotSequence"].as_u64() else { return };
                    sequence = next;
                    let marker = resume::marker(&snap["eventLogId"],sequence);
                    if tx.send(snap).await.is_err() || tx.send(marker).await.is_err() {
                        return;
                    }
                }
                Err(broadcast::error::RecvError::Closed) => {
                    let _ = emit_live_events(&mut deduper, coalescer.flush(), &tx).await;
                    return;
                }
            }
        }
    }
}
