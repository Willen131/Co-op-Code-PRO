use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_orchestrator::{OutboxDecision, OutboxEffectType};
use coop_primitives::EventSequence;
use coop_server_runtime::{
    CommitCommandInput, EventSink, OutboxCancelFilter, ProviderBatchUnitOutcome,
    ProviderCommitBatch, ProviderSnapshotUnit, RuntimeError, coalesce_snapshot_stream,
    is_batchable_snapshot_type,
};
use coop_sqlite::SqliteKernel;
use serde_json::json;

struct TempDbDir(PathBuf);

impl TempDbDir {
    fn new(tag: &str) -> Result<Self, Box<dyn std::error::Error>> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.tmp")
            .join(format!(
                "rt-{tag}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDbDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn make_event(id: &str, thread_id: &str, event_type: &str, payload: serde_json::Value) -> OrchestrationDomainEvent {
    OrchestrationDomainEvent {
        base: EventBase {
            id: id.to_owned(),
            thread_id: thread_id.to_owned(),
            run_id: None,
            node_id: None,
            driver: None,
            provider_instance_id: None,
            raw_event_id: None,
            occurred_at: String::from("2026-12-20T00:00:00.000Z"),
        },
        event_type: event_type.to_owned(),
        payload,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn event_sink_commits_atomically_and_preserves_publish_lane_order()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDbDir::new("sink-order")?;
    let kernel = Arc::new(SqliteKernel::open(&dir.0.join("statev2.sqlite"))?);
    let sink = EventSink::new(Arc::clone(&kernel));
    let mut sub = sink.subscribe_all();

    let first = sink
        .commit_command(CommitCommandInput {
            command_id: String::from("cmd-create-1"),
            command_type: String::from("thread.create"),
            aggregate_kind: String::from("thread"),
            aggregate_id: String::from("thr-1"),
            occurred_at: String::from("1000"),
            actor_kind: String::from("user"),
            events: vec![make_event(
                "ev-1",
                "thr-1",
                "thread.created",
                json!({ "projectId": "proj-1", "title": "Hello" }),
            )],
            effects: vec![OutboxDecision {
                effect_id: String::from("eff-1"),
                thread_id: String::from("thr-1"),
                effect_type: OutboxEffectType::ThreadTitleGenerate,
                payload: json!({ "hint": "Hello" }),
            }],
            cancel_outbox: None,
            barrier_threads: vec![],
        })
        .await?;
    assert!(first.committed);
    assert_eq!(first.result_sequence, EventSequence(1));

    // Replaying same commandId is idempotent and does not emit duplicate events.
    let replay = sink
        .commit_command(CommitCommandInput {
            command_id: String::from("cmd-create-1"),
            command_type: String::from("thread.create"),
            aggregate_kind: String::from("thread"),
            aggregate_id: String::from("thr-1"),
            occurred_at: String::from("1000"),
            actor_kind: String::from("user"),
            events: vec![],
            effects: vec![],
            cancel_outbox: None,
            barrier_threads: vec![],
        })
        .await?;
    assert!(!replay.committed);
    assert_eq!(replay.result_sequence, EventSequence(1));

    // Conflicting aggregateId with same commandId must be rejected.
    let conflict = sink
        .commit_command(CommitCommandInput {
            command_id: String::from("cmd-create-1"),
            command_type: String::from("thread.create"),
            aggregate_kind: String::from("thread"),
            aggregate_id: String::from("thr-other"),
            occurred_at: String::from("1000"),
            actor_kind: String::from("user"),
            events: vec![],
            effects: vec![],
            cancel_outbox: None,
            barrier_threads: vec![],
        })
        .await;
    assert!(matches!(conflict, Err(RuntimeError::EventSink { .. })));

    // Fire 64 concurrent commits and verify PubSub observes strictly monotonic sequences.
    let mut handles = Vec::new();
    for i in 0..64 {
        let sink_c = sink.clone();
        handles.push(tokio::spawn(async move {
            sink_c
                .commit_command(CommitCommandInput {
                    command_id: format!("cmd-conc-{i}"),
                    command_type: String::from("message.dispatch"),
                    aggregate_kind: String::from("thread"),
                    aggregate_id: String::from("thr-1"),
                    occurred_at: format!("{}", 2000 + i),
                    actor_kind: String::from("user"),
                    events: vec![make_event(
                        &format!("ev-conc-{i}"),
                        "thr-1",
                        "message.updated",
                        json!({ "id": format!("msg-{i}"), "role": "user", "streaming": false }),
                    )],
                    effects: vec![],
                    cancel_outbox: if i == 0 {
                        Some(OutboxCancelFilter {
                            thread_id: String::from("thr-1"),
                            effect_types: vec![OutboxEffectType::ThreadTitleGenerate],
                            effect_ids: vec![],
                        })
                    } else {
                        None
                    },
                    barrier_threads: vec![],
                })
                .await
        }));
    }
    for h in handles {
        let res = h.await??;
        assert!(res.committed);
    }

    let mut observed = Vec::new();
    for _ in 0..65 {
        let ev = sub.recv().await?;
        observed.push(ev.sequence.0);
    }
    assert_eq!(observed, (1..=65).collect::<Vec<_>>());
    let changes = sink
        .shell_change_log()
        .changes_since(EventSequence(0))
        .ok_or("missing shell changes")?;
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].sequence, EventSequence(65));
    Ok(())
}

#[tokio::test]
async fn provider_commit_batch_coalesces_isolates_savepoints_and_enforces_barriers()
-> Result<(), Box<dyn std::error::Error>> {
    assert!(is_batchable_snapshot_type("node.updated"));
    assert!(is_batchable_snapshot_type("message.updated"));
    assert!(is_batchable_snapshot_type("turn-item.updated"));
    assert!(is_batchable_snapshot_type("plan.updated"));
    assert!(!is_batchable_snapshot_type("thread.created"));

    // Coalescing invariant: supersede same entity only when no new entity appears in between.
    let u1 = ProviderSnapshotUnit::new(
        "t1",
        "m1",
        make_event("e1", "t1", "message.updated", json!({ "id": "m1", "v": 1 })),
    );
    let u2 = ProviderSnapshotUnit::new(
        "t1",
        "m1",
        make_event("e2", "t1", "message.updated", json!({ "id": "m1", "v": 2 })),
    );
    let u3 = ProviderSnapshotUnit::new(
        "t1",
        "m2",
        make_event("e3", "t1", "message.updated", json!({ "id": "m2", "v": 1 })),
    );
    let u4 = ProviderSnapshotUnit::new(
        "t1",
        "m1",
        make_event("e4", "t1", "message.updated", json!({ "id": "m1", "v": 3 })),
    );
    let coalesced = coalesce_snapshot_stream(vec![u1, u2, u3, u4]);
    assert_eq!(coalesced.len(), 3);
    assert_eq!(coalesced[0].event.base.id, "e2");
    assert_eq!(coalesced[1].event.base.id, "e3");
    assert_eq!(coalesced[2].event.base.id, "e4");

    // Per-unit SAVEPOINT isolation: failing middle unit rolls back without aborting siblings.
    let dir = TempDbDir::new("sink-batch")?;
    let kernel = Arc::new(SqliteKernel::open(&dir.0.join("statev2.sqlite"))?);
    let sink = EventSink::with_batch(Arc::clone(&kernel), ProviderCommitBatch::default());
    let mut sub = sink.subscribe_thread("thr-b");

    sink.enqueue_provider_snapshot(ProviderSnapshotUnit::new(
        "thr-b",
        "n1",
        make_event("ev-n1", "thr-b", "node.updated", json!({ "id": "n1" })),
    ))?;
    let mut bad = ProviderSnapshotUnit::new(
        "thr-b",
        "p-bad",
        make_event("ev-bad", "thr-b", "plan.updated", json!({ "id": "p-bad" })),
    );
    bad.fail_savepoint_reason = Some(String::from("simulated unit failure"));
    sink.enqueue_provider_snapshot(bad)?;
    sink.enqueue_provider_snapshot(ProviderSnapshotUnit::new(
        "thr-b",
        "ti1",
        make_event("ev-ti1", "thr-b", "turn-item.updated", json!({ "id": "ti1", "ordinal": 1 })),
    ))?;

    let outcomes = sink.flush_provider_batch().await?;
    assert_eq!(outcomes.len(), 3);
    assert!(matches!(outcomes[0], ProviderBatchUnitOutcome::Committed(_)));
    assert!(matches!(outcomes[1], ProviderBatchUnitOutcome::RolledBack(_)));
    assert!(matches!(outcomes[2], ProviderBatchUnitOutcome::Committed(_)));

    let first_pub = sub.recv().await?;
    let second_pub = sub.recv().await?;
    assert_eq!(first_pub.event.base.id, "ev-n1");
    assert_eq!(second_pub.event.base.id, "ev-ti1");

    // Per-thread write barrier flushes queued snapshots before ordinary command commits.
    sink.enqueue_provider_snapshot(ProviderSnapshotUnit::new(
        "thr-b",
        "m-pending",
        make_event("ev-pending", "thr-b", "message.updated", json!({ "id": "m-pending" })),
    ))?;
    assert_eq!(sink.provider_batch().pending_len(), 1);
    let cmd_res = sink
        .commit_command(CommitCommandInput {
            command_id: String::from("cmd-after-barrier"),
            command_type: String::from("thread.metadata.update"),
            aggregate_kind: String::from("thread"),
            aggregate_id: String::from("thr-b"),
            occurred_at: String::from("3000"),
            actor_kind: String::from("user"),
            events: vec![make_event(
                "ev-after-barrier",
                "thr-b",
                "thread.metadata-updated",
                json!({ "projectId": "p", "title": "After" }),
            )],
            effects: vec![],
            cancel_outbox: None,
            barrier_threads: vec![],
        })
        .await?;
    assert_eq!(sink.provider_batch().pending_len(), 0);
    let pub_pending = sub.recv().await?;
    let pub_cmd = sub.recv().await?;
    assert_eq!(pub_pending.event.base.id, "ev-pending");
    assert_eq!(pub_cmd.event.base.id, "ev-after-barrier");
    assert!(pub_pending.sequence < pub_cmd.sequence);
    assert_eq!(cmd_res.result_sequence, pub_cmd.sequence);
    sink.enqueue_provider_snapshot(ProviderSnapshotUnit::new(
        "thr-b", "m-before-replay",
        make_event("ev-before-replay", "thr-b", "message.updated", json!({"id":"m-before-replay"})),
    ))?;
    let replay = sink.decide_and_commit(coop_orchestrator::CommandEnvelope {
        command_id: "cmd-after-barrier".into(),
        thread_id: "thr-b".into(),
        command: serde_json::from_value(json!({"type":"thread.metadata.update","title":"After"}))?,
        occurred_at: "3001".into(),
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    })?;
    assert!(!replay.committed);
    assert_eq!(replay.result_sequence, cmd_res.result_sequence);
    assert_eq!(sub.try_recv()?.event.base.id, "ev-before-replay");
    assert_eq!(sink.provider_batch().pending_len(), 0);
    let snapshot = |event:&str|ProviderSnapshotUnit::new("thr-b","m-fallback",
        make_event(event,"thr-b","message.updated",json!({"id":"m-fallback","text":event})));
    sink.enqueue_provider_snapshot(snapshot("last-good"))?;
    let mut failed=snapshot("bad-replacement");
    failed.fail_savepoint_reason=Some("rejected snapshot".into());
    sink.enqueue_provider_snapshot(failed)?;
    let results=sink.flush_provider_batch().await?;
    assert!(matches!(results.first(),Some(ProviderBatchUnitOutcome::RolledBack(_))));
    assert_eq!(sub.try_recv()?.event.base.id,"last-good");
    Ok(())
}

#[tokio::test]
async fn partial_turn_item_update_preserves_existing_ordinal_and_status()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDbDir::new("partial-ti")?;
    let kernel = Arc::new(SqliteKernel::open(&dir.0.join("statev2.sqlite"))?);
    let sink = EventSink::new(Arc::clone(&kernel));

    sink.enqueue_provider_snapshot(ProviderSnapshotUnit::new(
        "thr-p",
        "ti-1",
        make_event(
            "ev-ti-full",
            "thr-p",
            "turn-item.updated",
            json!({ "id": "ti-1", "ordinal": 7, "type": "assistant_message", "status": "completed" }),
        ),
    ))?;
    sink.flush_provider_batch().await?;

    sink.enqueue_provider_snapshot(ProviderSnapshotUnit::new(
        "thr-p",
        "ti-1",
        make_event(
            "ev-ti-partial",
            "thr-p",
            "turn-item.updated",
            json!({ "id": "ti-1", "text": "patched" }),
        ),
    ))?;
    sink.flush_provider_batch().await?;

    let (ordinal, status): (i64, String) = kernel.read(|conn| {
        conn.query_row(
            "SELECT ordinal, status FROM orchestration_v2_projection_turn_items WHERE turn_item_id = 'ti-1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(Into::into)
    })?;
    assert_eq!(ordinal, 7);
    assert_eq!(status, "completed");
    Ok(())
}

#[tokio::test]
async fn event_sink_shares_arc_fanout_and_prunes_dead_thread_channels()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDbDir::new("sink-arc-prune")?;
    let kernel = Arc::new(SqliteKernel::open(&dir.0.join("statev2.sqlite"))?);
    let sink = EventSink::new(Arc::clone(&kernel));

    let mut all_sub = sink.subscribe_all();
    let mut thr_sub = sink.subscribe_thread("thr-live");
    for i in 0..70 {
        let rx = sink.subscribe_thread(&format!("thr-dead-{i}"));
        drop(rx);
    }
    assert_eq!(sink.thread_channel_count(), 71);

    for i in 0..64 {
        sink.commit_command(CommitCommandInput {
            command_id: format!("cmd-prune-{i}"),
            command_type: String::from("message.dispatch"),
            aggregate_kind: String::from("thread"),
            aggregate_id: String::from("thr-live"),
            occurred_at: format!("{}", 1000 + i),
            actor_kind: String::from("user"),
            events: vec![make_event(
                &format!("ev-prune-{i}"),
                "thr-live",
                "message.updated",
                json!({ "id": format!("m-{i}") }),
            )],
            effects: vec![],
            cancel_outbox: None,
            barrier_threads: vec![],
        })
        .await?;
    }
    assert_eq!(sink.thread_channel_count(), 1);
    let from_all = all_sub.recv().await?;
    let from_thr = thr_sub.recv().await?;
    assert!(Arc::ptr_eq(&from_all, &from_thr));

    sink.commit_command(CommitCommandInput {
        command_id: String::from("cmd-del-live"),
        command_type: String::from("thread.delete"),
        aggregate_kind: String::from("thread"),
        aggregate_id: String::from("thr-live"),
        occurred_at: String::from("9000"),
        actor_kind: String::from("user"),
        events: vec![make_event("ev-del", "thr-live", "thread.deleted", json!({}))],
        effects: vec![],
        cancel_outbox: None,
        barrier_threads: vec![],
    })
    .await?;
    assert_eq!(sink.thread_channel_count(), 0);
    Ok(())
}
