use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use coop_contracts::{EventBase, OrchestrationCommand, OrchestrationDomainEvent};
use coop_orchestrator::{CommandEnvelope, OutboxDecision, OutboxEffectType};
use coop_server_runtime::event_sink::{
    BootRecoveryMode, CommitCommandInput, EventSink, RECOVERY_PARTIAL_INDEXES,
};
use coop_sqlite::{DeferredIndexPolicy, SqliteKernel, backup::TakeoverOptions};
use rusqlite::Connection;
use serde_json::{Value, json};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct TempDb(PathBuf);

impl TempDb {
    fn new(tag: &str) -> TestResult<Self> {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "coop-direct-recovery-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> PathBuf {
        self.0.join("statev2.sqlite")
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn direct_event(
    id: &str,
    tid: &str,
    run_id: Option<&str>,
    node_id: Option<&str>,
    event_type: &str,
    occurred_at: &str,
    payload: Value,
) -> OrchestrationDomainEvent {
    OrchestrationDomainEvent {
        base: EventBase {
            id: id.to_owned(),
            thread_id: tid.to_owned(),
            run_id: run_id.map(str::to_owned),
            node_id: node_id.map(str::to_owned),
            driver: Some("antigravity".into()),
            provider_instance_id: Some("antigravity".into()),
            raw_event_id: None,
            occurred_at: occurred_at.to_owned(),
        },
        event_type: event_type.to_owned(),
        payload,
    }
}

fn dispatch_cmd(id: &str, tid: &str, msg_id: &str) -> CommandEnvelope {
    let fields = json!({
        "messageId": msg_id,
        "text": "follow-up after restart",
        "modelSelection": {
            "provider": "antigravity",
            "model": "gemini-direct",
            "instanceId": "antigravity"
        },
        "dispatchMode": { "type": "start_immediately" }
    })
    .as_object()
    .cloned()
    .unwrap_or_default();
    CommandEnvelope {
        command_id: id.into(),
        thread_id: tid.into(),
        command: OrchestrationCommand {
            command_type: "message.dispatch".into(),
            fields,
        },
        occurred_at: "2026-12-26T10:05:00.000Z".into(),
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    }
}

fn drop_recovery_indexes(db_path: &Path) -> TestResult {
    let raw = Connection::open(db_path)?;
    for idx in RECOVERY_PARTIAL_INDEXES {
        raw.execute_batch(&format!("DROP INDEX IF EXISTS {idx};"))?;
    }
    raw.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
    Ok(())
}

fn open_deferred_kernel(db_path: &Path) -> TestResult<Arc<SqliteKernel>> {
    let policy = DeferredIndexPolicy {
        startup_delay: Duration::from_secs(30),
        write_quiet_delay: Duration::from_secs(5),
        on_step_start: None,
    };
    Ok(Arc::new(SqliteKernel::open_with_deferred_index_policy(
        db_path,
        TakeoverOptions { large_db_bytes: 1 },
        policy,
    )?))
}

async fn seed_active_direct_run(
    sink: &EventSink,
    tid: &str,
    run_id: &str,
    effects: Vec<OutboxDecision>,
) -> TestResult {
    let stamp = "2026-12-26T10:00:00.000Z";
    let root_node = format!("direct-node:{run_id}");
    let todo_node = format!("node:mcp:{run_id}");
    let plan_id = format!("plan:mcp:{run_id}");
    let item_id = format!("item:mcp:{run_id}");
    let msg_id = format!("msg:stream:{run_id}");
    let model = json!({
        "provider": "antigravity",
        "model": "gemini-direct",
        "instanceId": "antigravity"
    });
    let native = json!({
        "driver": "antigravity",
        "nativeId": format!("mcp:task_plan:{run_id}"),
        "strength": "weak"
    });
    let steps = json!([
        {"id": "1", "text": "Inspect state", "status": "completed"},
        {"id": "2", "text": "Apply patch", "status": "running", "durationAnchorAt": stamp},
        {"id": "3", "text": "Verify result", "status": "pending"}
    ]);
    let events = vec![
        direct_event(
            &format!("evt:thr:{run_id}"),
            tid,
            None,
            None,
            "thread.created",
            stamp,
            json!({
                "id": tid, "createdBy": "agent", "creationSource": "mcp",
                "projectId": "proj:direct", "title": format!("[Gemini Direct] {tid}"),
                "defaultProvider": "antigravity", "providerInstanceId": "antigravity",
                "modelSelection": model, "runtimeMode": "full-access", "interactionMode": "default",
                "branch": null, "worktreePath": null, "activeProviderThreadId": null,
                "forkedFrom": null, "archivedAt": null, "deletedAt": null,
                "lineage": {"parentThreadId": null, "relationshipToParent": null, "rootThreadId": tid},
                "createdAt": stamp, "updatedAt": stamp, "settledAt": null,
                "settledOverride": null, "lastVisitedAt": null
            }),
        ),
        direct_event(
            &format!("evt:run:{run_id}"),
            tid,
            Some(run_id),
            Some(&root_node),
            "run.created",
            stamp,
            json!({
                "id": run_id, "threadId": tid, "ordinal": 1, "providerInstanceId": "antigravity",
                "modelSelection": model, "providerThreadId": null,
                "userMessageId": format!("msg:user:{run_id}"), "rootNodeId": root_node,
                "activeAttemptId": null, "status": "running", "requestedAt": stamp,
                "startedAt": stamp, "completedAt": null, "checkpointId": null, "contextHandoffId": null
            }),
        ),
        direct_event(
            &format!("evt:root:{run_id}"),
            tid,
            Some(run_id),
            Some(&root_node),
            "node.updated",
            stamp,
            json!({
                "id": root_node, "threadId": tid, "runId": run_id, "parentNodeId": null,
                "rootNodeId": root_node, "kind": "root_turn", "status": "running",
                "countsForRun": true, "providerThreadId": null, "providerTurnId": null,
                "nativeItemRef": null, "runtimeRequestId": null, "checkpointScopeId": null,
                "startedAt": stamp, "completedAt": null
            }),
        ),
        direct_event(
            &format!("evt:tnode:{run_id}"),
            tid,
            Some(run_id),
            Some(&todo_node),
            "node.updated",
            stamp,
            json!({
                "id": todo_node, "threadId": tid, "runId": run_id, "parentNodeId": root_node,
                "rootNodeId": root_node, "kind": "todo_list", "status": "running",
                "countsForRun": false, "providerThreadId": null, "providerTurnId": null,
                "nativeItemRef": native, "runtimeRequestId": null, "checkpointScopeId": null,
                "startedAt": stamp, "completedAt": null
            }),
        ),
        direct_event(
            &format!("evt:plan:{run_id}"),
            tid,
            Some(run_id),
            Some(&todo_node),
            "plan.updated",
            stamp,
            json!({
                "id": plan_id, "threadId": tid, "runId": run_id, "nodeId": todo_node,
                "kind": "todo_list", "steps": steps, "status": "active"
            }),
        ),
        direct_event(
            &format!("evt:item:{run_id}"),
            tid,
            Some(run_id),
            Some(&todo_node),
            "turn-item.updated",
            stamp,
            json!({
                "id": item_id, "threadId": tid, "runId": run_id, "nodeId": todo_node,
                "type": "todo_list", "planId": plan_id, "steps": steps, "parentItemId": null,
                "title": null, "providerThreadId": null, "providerTurnId": null,
                "status": "running", "nativeItemRef": native, "startedAt": stamp,
                "completedAt": null, "updatedAt": stamp
            }),
        ),
        direct_event(
            &format!("evt:msg:{run_id}"),
            tid,
            Some(run_id),
            Some(&root_node),
            "message.updated",
            stamp,
            json!({
                "id": msg_id, "threadId": tid, "runId": run_id, "nodeId": root_node,
                "role": "assistant", "text": "in-flight direct stream", "attachments": [],
                "streaming": true, "createdAt": stamp, "updatedAt": stamp
            }),
        ),
    ];
    let committed = sink
        .commit_command(CommitCommandInput {
            command_id: format!("direct:start:{run_id}"),
            command_type: "provider.event".into(),
            aggregate_kind: "thread".into(),
            aggregate_id: tid.to_owned(),
            occurred_at: stamp.into(),
            actor_kind: "agent".into(),
            events,
            effects,
            cancel_outbox: None,
            barrier_threads: vec![],
        })
        .await?;
    assert!(committed.committed);
    Ok(())
}

fn assert_direct_run_terminal_tables(kernel: &SqliteKernel, tid: &str, run_id: &str) -> TestResult {
    let root_node = format!("direct-node:{run_id}");
    let todo_node = format!("node:mcp:{run_id}");
    let plan_id = format!("plan:mcp:{run_id}");
    let item_id = format!("item:mcp:{run_id}");
    let msg_id = format!("msg:stream:{run_id}");

    let (run_status, run_completed, run_raw): (String, Option<String>, String) =
        kernel.read(|db| {
            Ok(db.query_row(
                "SELECT status, completed_at, payload_json FROM orchestration_v2_projection_runs \
                 WHERE thread_id=?1 AND run_id=?2",
                (tid, run_id),
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?)
        })?;
    assert_eq!(run_status, "interrupted");
    assert!(run_completed.is_some());
    let run_json: Value = serde_json::from_str(&run_raw)?;
    assert_eq!(run_json["status"], "interrupted");

    let (plan_status, plan_raw): (String, String) = kernel.read(|db| {
        Ok(db.query_row(
            "SELECT status, payload_json FROM orchestration_v2_projection_plans \
             WHERE thread_id=?1 AND run_id=?2 AND plan_id=?3 AND kind='todo_list'",
            (tid, run_id, &plan_id),
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    })?;
    assert_eq!(plan_status, "active");
    let plan_json: Value = serde_json::from_str(&plan_raw)?;
    assert_eq!(plan_json["status"], "active");
    let plan_steps = plan_json["steps"].as_array().ok_or("missing plan steps")?;
    assert_eq!(plan_steps.len(), 3);
    assert_eq!(plan_steps[0]["status"], "completed");
    assert_eq!(plan_steps[1]["status"], "pending");
    assert!(plan_steps[1].get("durationAnchorAt").is_none());
    assert_eq!(plan_steps[2]["status"], "pending");

    for (node_id, expected_kind) in [(&root_node, "root_turn"), (&todo_node, "todo_list")] {
        let (kind, status, completed, node_raw): (String, String, Option<String>, String) = kernel
            .read(|db| {
                Ok(db.query_row(
                    "SELECT kind, status, completed_at, payload_json \
                     FROM orchestration_v2_projection_nodes \
                     WHERE thread_id=?1 AND run_id=?2 AND node_id=?3",
                    (tid, run_id, node_id),
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )?)
            })?;
        assert_eq!(kind, expected_kind);
        assert_eq!(status, "interrupted");
        assert!(completed.is_some());
        let node_json: Value = serde_json::from_str(&node_raw)?;
        assert_eq!(node_json["status"], "interrupted");
        assert!(node_json["completedAt"].is_string());
    }

    let (item_status, item_raw): (String, String) = kernel.read(|db| {
        Ok(db.query_row(
            "SELECT status, payload_json FROM orchestration_v2_projection_turn_items \
             WHERE thread_id=?1 AND run_id=?2 AND turn_item_id=?3 AND type='todo_list'",
            (tid, run_id, &item_id),
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    })?;
    assert_eq!(item_status, "interrupted");
    let item_json: Value = serde_json::from_str(&item_raw)?;
    assert_eq!(item_json["status"], "interrupted");
    assert!(item_json["completedAt"].is_string());
    assert_eq!(item_json["steps"], plan_json["steps"]);

    let streaming: i64 = kernel.read(|db| {
        Ok(db.query_row(
            "SELECT streaming FROM orchestration_v2_projection_messages \
             WHERE thread_id=?1 AND message_id=?2",
            (tid, &msg_id),
            |r| r.get(0),
        )?)
    })?;
    assert_eq!(streaming, 0);
    Ok(())
}

fn assert_direct_run_still_live(kernel: &SqliteKernel, tid: &str, run_id: &str) -> TestResult {
    let plan_id = format!("plan:mcp:{run_id}");
    let item_id = format!("item:mcp:{run_id}");
    kernel.read(|db| {
        let run_status: String = db.query_row(
            "SELECT status FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2",
            (tid, run_id),
            |r| r.get(0),
        )?;
        assert_eq!(run_status, "running");
        let plan_status: String = db.query_row(
            "SELECT status FROM orchestration_v2_projection_plans \
             WHERE thread_id=?1 AND run_id=?2 AND plan_id=?3",
            (tid, run_id, &plan_id),
            |r| r.get(0),
        )?;
        assert_eq!(plan_status, "active");
        let live_nodes: i64 = db.query_row(
            "SELECT COUNT(*) FROM orchestration_v2_projection_nodes \
             WHERE thread_id=?1 AND run_id=?2 AND status='running'",
            (tid, run_id),
            |r| r.get(0),
        )?;
        assert_eq!(live_nodes, 2);
        let item_status: String = db.query_row(
            "SELECT status FROM orchestration_v2_projection_turn_items \
             WHERE thread_id=?1 AND run_id=?2 AND turn_item_id=?3 AND type='todo_list'",
            (tid, run_id, &item_id),
            |r| r.get(0),
        )?;
        assert_eq!(item_status, "running");
        Ok(())
    })?;
    Ok(())
}

fn outbox_status(kernel: &SqliteKernel, effect_id: &str) -> TestResult<String> {
    Ok(kernel.read(|db| {
        Ok(db.query_row(
            "SELECT status FROM orchestration_v2_effect_outbox WHERE effect_id=?1",
            [effect_id],
            |r| r.get(0),
        )?)
    })?)
}

#[tokio::test]
async fn direct_run_sync_crash_recovery_settles_plans_nodes_and_todo_list_tables() -> TestResult {
    let dir = TempDb::new("sync-direct")?;
    let tid = "t_sync_direct";
    let run_id = "direct-run:sync-crash";
    {
        let seed = Arc::new(SqliteKernel::open(&dir.path())?);
        let sink = EventSink::new(Arc::clone(&seed));
        seed_active_direct_run(
            &sink,
            tid,
            run_id,
            vec![OutboxDecision {
                effect_id: "eff:pre-sync-stale".into(),
                thread_id: tid.into(),
                effect_type: OutboxEffectType::ProviderTurnStart,
                payload: json!({ "runId": run_id }),
            }],
        )
        .await?;
        assert_direct_run_still_live(&seed, tid, run_id)?;
        seed.shutdown()?;
    }

    let kernel = Arc::new(SqliteKernel::open(&dir.path())?);
    let boot = EventSink::prepare_boot_recovery(&kernel)?;
    assert_eq!(boot.mode(), BootRecoveryMode::SynchronousIndexed);
    assert_eq!(boot.sync_settled_runs(), 1);
    assert!(boot.is_completed());

    assert_direct_run_terminal_tables(&kernel, tid, run_id)?;
    assert_eq!(outbox_status(&kernel, "eff:pre-sync-stale")?, "cancelled");

    let sink = EventSink::new(Arc::clone(&kernel));
    let late = sink
        .commit_command(CommitCommandInput {
            command_id: "direct:late:after-crash".into(),
            command_type: "provider.event".into(),
            aggregate_kind: "thread".into(),
            aggregate_id: tid.into(),
            occurred_at: "2026-12-26T10:06:00.000Z".into(),
            actor_kind: "agent".into(),
            events: vec![direct_event(
                "evt:late-msg",
                tid,
                Some(run_id),
                Some(&format!("direct-node:{run_id}")),
                "message.updated",
                "2026-12-26T10:06:00.000Z",
                json!({
                    "id": "msg:late", "threadId": tid, "runId": run_id,
                    "role": "assistant", "text": "stale write", "streaming": false
                }),
            )],
            effects: vec![],
            cancel_outbox: None,
            barrier_threads: vec![],
        })
        .await;
    assert!(late.is_err());
    assert_eq!(EventSink::recover_orphaned_runs(&kernel)?, 0);
    kernel.shutdown()?;
    Ok(())
}

fn outbox_effect(id: &str, tid: &str, kind: OutboxEffectType, run_id: &str) -> OutboxDecision {
    OutboxDecision {
        effect_id: id.into(),
        thread_id: tid.into(),
        effect_type: kind,
        payload: json!({ "runId": run_id }),
    }
}

#[tokio::test]
async fn deferred_watermark_settles_preboot_direct_runs_without_harming_new_effects() -> TestResult
{
    let dir = TempDb::new("deferred-direct")?;
    let (idle_tid, idle_run) = ("t_idle_direct", "direct-run:idle-crash");
    let (reuse_tid, reuse_run) = ("t_reuse_direct", "direct-run:reuse-crash");
    {
        let seed = Arc::new(SqliteKernel::open(&dir.path())?);
        let sink = EventSink::new(Arc::clone(&seed));
        seed_active_direct_run(
            &sink,
            idle_tid,
            idle_run,
            vec![outbox_effect(
                "eff:pre-idle-stale",
                idle_tid,
                OutboxEffectType::ProviderTurnStart,
                idle_run,
            )],
        )
        .await?;
        seed_active_direct_run(
            &sink,
            reuse_tid,
            reuse_run,
            vec![outbox_effect(
                "eff:pre-reuse-stale",
                reuse_tid,
                OutboxEffectType::ProviderTurnStart,
                reuse_run,
            )],
        )
        .await?;
        seed.shutdown()?;
    }
    drop_recovery_indexes(&dir.path())?;

    let kernel = open_deferred_kernel(&dir.path())?;
    let boot = EventSink::prepare_boot_recovery(&kernel)?;
    assert_eq!(boot.mode(), BootRecoveryMode::DeferredWatermark);
    assert!(!boot.is_completed());
    assert!(boot.boot_max_sequence() > 0);
    assert_eq!(outbox_status(&kernel, "eff:pre-idle-stale")?, "cancelled");
    assert_eq!(outbox_status(&kernel, "eff:pre-reuse-stale")?, "cancelled");
    assert_direct_run_still_live(&kernel, idle_tid, idle_run)?;
    assert_direct_run_still_live(&kernel, reuse_tid, reuse_run)?;

    let sink = EventSink::new(Arc::clone(&kernel));
    let rejected = sink.decide_and_commit(dispatch_cmd("post-virtual", reuse_tid, "msg-virtual"));
    assert!(rejected.is_err_and(|e| e.to_string().contains("action=resume")));
    // A normal post-recovery turn requires a real provider model.
    let mut followup = dispatch_cmd("post-reuse-cmd", reuse_tid, "msg-post-reuse");
    followup.command.fields.insert(
        "modelSelection".into(),
        json!({"provider":"antigravity","instanceId":"antigravity","model":"gemini-2.5-pro"}),
    );
    let reuse_commit = sink.decide_and_commit(followup)?;
    assert!(reuse_commit.committed);
    assert_direct_run_terminal_tables(&kernel, reuse_tid, reuse_run)?;

    let (post_tid, post_run) = ("t_post_direct", "direct-run:post-live");
    seed_active_direct_run(
        &sink,
        post_tid,
        post_run,
        vec![
            outbox_effect(
                "eff:post-direct-start",
                post_tid,
                OutboxEffectType::ProviderTurnStart,
                post_run,
            ),
            outbox_effect(
                "eff:post-direct-steer",
                post_tid,
                OutboxEffectType::ProviderTurnSteer,
                post_run,
            ),
            outbox_effect(
                "eff:post-direct-resp",
                post_tid,
                OutboxEffectType::RuntimeRequestRespond,
                post_run,
            ),
        ],
    )
    .await?;

    // Cross-thread post-boot effect on untouched idle_tid exercises live_effect_ids fence directly.
    let cross = sink
        .commit_command(CommitCommandInput {
            command_id: "post:cross-effect".into(),
            command_type: "thread.create".into(),
            aggregate_kind: "thread".into(),
            aggregate_id: "t_post_ctrl".into(),
            occurred_at: "2026-12-26T10:05:30.000Z".into(),
            actor_kind: "system".into(),
            events: vec![direct_event(
                "evt:ctrl-create",
                "t_post_ctrl",
                None,
                None,
                "thread.created",
                "2026-12-26T10:05:30.000Z",
                json!({ "id": "t_post_ctrl", "projectId": "proj:direct", "title": "ctrl" }),
            )],
            effects: vec![OutboxDecision {
                effect_id: "eff:post-on-unsettled-idle".into(),
                thread_id: idle_tid.into(),
                effect_type: OutboxEffectType::ProviderTurnStart,
                payload: json!({ "runId": "post-run-on-idle" }),
            }],
            cancel_outbox: None,
            barrier_threads: vec![],
        })
        .await?;
    assert!(cross.committed);

    let settled = boot.run_deferred_sweep_now()?;
    assert_eq!(settled, 1);
    assert!(boot.is_completed());
    assert_direct_run_terminal_tables(&kernel, idle_tid, idle_run)?;
    assert_direct_run_still_live(&kernel, post_tid, post_run)?;
    for live_id in [
        "eff:post-direct-start",
        "eff:post-direct-steer",
        "eff:post-direct-resp",
        "eff:post-on-unsettled-idle",
    ] {
        assert_eq!(outbox_status(&kernel, live_id)?, "pending");
    }
    let reuse_pending: i64 = kernel.read(|db| {
        Ok(db.query_row(
            "SELECT COUNT(*) FROM orchestration_v2_effect_outbox \
             WHERE thread_id=?1 AND status='pending' AND effect_type='provider-turn.start'",
            [reuse_tid],
            |r| r.get(0),
        )?)
    })?;
    assert_eq!(reuse_pending, 1);
    kernel.shutdown()?;
    Ok(())
}

#[tokio::test]
async fn deferred_watermark_background_sweep_notifies_and_preserves_new_effects() -> TestResult {
    let dir = TempDb::new("deferred-bg")?;
    let bg_tid = "t_bg_direct";
    let bg_run = "direct-run:bg-crash";
    {
        let seed = Arc::new(SqliteKernel::open(&dir.path())?);
        let sink = EventSink::new(Arc::clone(&seed));
        seed_active_direct_run(&sink, bg_tid, bg_run, vec![]).await?;
        seed.shutdown()?;
    }
    drop_recovery_indexes(&dir.path())?;

    let kernel = open_deferred_kernel(&dir.path())?;
    let boot = EventSink::prepare_boot_recovery(&kernel)?;
    assert_eq!(boot.mode(), BootRecoveryMode::DeferredWatermark);

    let sink = EventSink::new(Arc::clone(&kernel));
    seed_active_direct_run(
        &sink,
        "t_bg_new",
        "direct-run:bg-live",
        vec![OutboxDecision {
            effect_id: "eff:bg-live-turn".into(),
            thread_id: "t_bg_new".into(),
            effect_type: OutboxEffectType::ProviderTurnStart,
            payload: json!({ "runId": "direct-run:bg-live" }),
        }],
    )
    .await?;

    assert_eq!(
        kernel.flush_deferred_indexes()?,
        RECOVERY_PARTIAL_INDEXES.len()
    );
    let mut updates = sink.subscribe_thread(bg_tid);
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let task = boot.spawn_deferred_sweep(stop_rx);
    tokio::time::timeout(Duration::from_secs(5), boot.wait_for_sweep()).await?;
    let _ = stop_tx.send(true);
    task.await?;

    assert!(boot.is_completed());
    assert_direct_run_terminal_tables(&kernel, bg_tid, bg_run)?;
    let mut kinds = Vec::new();
    while let Ok(row) = updates.try_recv() {
        kinds.push(row.event.event_type.clone());
    }
    for expected in ["plan.updated", "node.updated", "turn-item.updated"] {
        assert!(
            kinds.iter().any(|k| k == expected),
            "missing {expected}: {kinds:?}"
        );
    }
    assert_direct_run_still_live(&kernel, "t_bg_new", "direct-run:bg-live")?;
    assert_eq!(outbox_status(&kernel, "eff:bg-live-turn")?, "pending");
    kernel.shutdown()?;
    Ok(())
}
