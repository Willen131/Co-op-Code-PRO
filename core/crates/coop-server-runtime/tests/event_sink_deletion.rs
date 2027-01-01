//! Transactional family deletion, cancellation delivery and late snapshot fencing.
use coop_contracts::{EventBase, OrchestrationCommand, OrchestrationDomainEvent};
use coop_orchestrator::CommandEnvelope;
use coop_server_runtime::{
    CommitCommandInput, EventSink, ProviderBatchUnitOutcome, ProviderSnapshotUnit,
};
use coop_sqlite::SqliteKernel;
use serde_json::{Value, json};
use std::sync::Arc;

type TestResult = Result<(), Box<dyn std::error::Error>>;
const NOW: &str = "2026-12-29T00:00:00.000Z";

fn delete(ids: Value) -> CommandEnvelope {
    CommandEnvelope {
        command_id: "delete".into(),
        thread_id: "root".into(),
        command: OrchestrationCommand {
            command_type: "thread.delete".into(),
            fields: [("delegatedThreadIds".to_owned(), ids)]
                .into_iter()
                .collect(),
        },
        occurred_at: NOW.into(),
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    }
}

#[tokio::test]
async fn deletion_keeps_unselected_trees_and_fences_late_writes() -> TestResult {
    let path = std::env::temp_dir().join(format!("sink-deletion-{}.sqlite", rand::random::<u64>()));
    let kernel = Arc::new(SqliteKernel::open(&path)?);
    let sink = EventSink::new(Arc::clone(&kernel));
    kernel.submit_write(|tx| {
        for (id, parent, kind) in [
            ("root","","root"), ("selected","root","app_owned"), ("keep","root","app_owned"),
            ("legacy","root","legacy"), ("legacy-kept","root","legacy"),
            ("native","root","provider_native"), ("native2","selected","provider"),
            ("kept-native","keep","provider_native"), ("side","keep","side"),
            ("deep","side","app_owned"), ("fork","root","fork"), ("inside","fork","app_owned"),
            ("attached","selected","side"), ("unrelated","","root"),
        ] {
            let relationship = match kind {
                "fork" | "side" => Some("fork"), "root" => None, _ => Some("subagent")
            };
            let payload = json!({"id":id, "title":id, "projectId":"p",
                "creationSource": if kind=="provider" {"provider"} else {"web"},
                "lineage":{"parentThreadId":relationship.map(|_|parent),"relationshipToParent":relationship,
                    "sideChat":kind=="side","rootThreadId":"root"}});
            tx.execute("INSERT INTO orchestration_v2_projection_threads
                (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,updated_at,payload_json)
                VALUES (?1,'p',?1,'codex','full-access','default',?2,?2,?3)",(id,NOW,payload.to_string()))?;
            if matches!(kind, "app_owned" | "provider_native") {
                tx.execute("INSERT INTO orchestration_v2_projection_subagents
                    (subagent_id,thread_id,run_id,parent_node_id,child_thread_id,provider,origin,status,updated_at,payload_json)
                    VALUES (?1,?2,'prior','n',?1,'codex',?3,'completed',?4,'{}')",(id,parent,kind,NOW))?;
            }
        }
        for (id,status) in [("root","running"),("selected","waiting"),("keep","running"),("native","queued")] {
            tx.execute("INSERT INTO orchestration_v2_projection_runs
                (run_id,thread_id,ordinal,provider,status,requested_at,payload_json,provider_instance_id)
                VALUES ('r-'||?1,?1,1,'codex',?2,?3,json_object('id','r-'||?1,'ordinal',1,'status',?2),'codex')",
                (id,status,NOW))?;
            tx.execute("INSERT INTO provider_session_runtime(thread_id,provider_name,adapter_key,status,last_seen_at)
                VALUES (?1,'codex','codex','running',?2)",(id,NOW))?;
        }
        for (id,tid,kind,status) in [
            ("rollback","root","provider-thread.rollback","running"),
            ("start","selected","provider-turn.start","running"),
            ("title","native","thread-title.generate","pending"),
            ("other","keep","provider-turn.start","pending"),
        ] {
            tx.execute("INSERT INTO orchestration_v2_effect_outbox
                (effect_id,command_id,thread_id,effect_type,payload_json,status,available_at,created_at,updated_at)
                VALUES (?1,'seed',?2,?3,json_object('runId','r-'||?2),?4,?5,?5,?5)",(id,tid,kind,status,NOW))?;
        }
        Ok(())
    })?;
    for invalid in [
        json!(["native"]),
        json!(["native2"]),
        json!(["inside"]),
        json!(["fork"]),
        json!(["selected", "selected"]),
        json!(["unrelated"]),
    ] {
        assert!(sink.decide_and_commit(delete(invalid)).is_err());
    }
    // Fail at the last projection delete, after child stops, re-rooting and outbox updates.
    kernel.submit_write(|tx| {
        tx.execute_batch(
            "CREATE TEMP TRIGGER block_root BEFORE DELETE ON orchestration_v2_projection_threads
            WHEN OLD.thread_id='root' BEGIN SELECT RAISE(ABORT, 'block root'); END;",
        )?;
        Ok(())
    })?;
    let err = sink
        .decide_and_commit(delete(json!(["selected", "legacy"])))
        .err()
        .ok_or("root deletion unexpectedly succeeded")?;
    assert!(err.to_string().contains("block root"), "{err}");
    kernel.submit_write(|tx| {
        tx.execute_batch("DROP TRIGGER block_root")?;
        assert_eq!(
            tx.query_row(
                "SELECT count(*) FROM orchestration_v2_deleted_thread_ids",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            0
        );
        assert_eq!(
            tx.query_row("SELECT count(*) FROM provider_session_runtime", [], |r| r
                .get::<_, i64>(
                0
            ))?,
            4
        );
        assert_eq!(
            tx.query_row(
                "SELECT count(*) FROM orchestration_v2_effect_outbox WHERE status='cancelled'",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            0
        );
        Ok(())
    })?;
    let commit = sink.decide_and_commit(delete(json!(["selected", "legacy"])))?;
    let mut cancelled = commit.cancelled_effect_ids.clone();
    cancelled.sort();
    assert_eq!(cancelled, ["rollback", "start", "title"]);
    assert_eq!(
        commit.interrupted_runs,
        [
            ("selected".to_owned(), "r-selected".to_owned()),
            ("root".to_owned(), "r-root".to_owned())
        ]
    );
    let deleted: Vec<_> = commit
        .events
        .iter()
        .filter(|e| e.event.event_type == "thread.deleted")
        .map(|e| e.stream_id.as_str())
        .collect();
    assert_eq!(
        deleted,
        [
            "native2", "attached", "selected", "native", "legacy", "root"
        ]
    );
    let replay = sink.decide_and_commit(delete(json!(["selected", "legacy"])))?;
    assert!(
        !replay.committed
            && replay.interrupted_runs.is_empty()
            && replay.cancelled_effect_ids.is_empty()
    );
    kernel.read(|db| {
        for (id,parent,root) in [("keep",None,"keep"),("legacy-kept",None,"legacy-kept"),("side",Some("keep"),"keep"),
            ("kept-native",Some("keep"),"keep"),("deep",Some("side"),"keep"),
            ("fork",None,"fork"),("inside",Some("fork"),"fork")] {
            let (actual,relation,actual_root):(Option<String>,Option<String>,String) = db.query_row(
                "SELECT json_extract(payload_json,'$.lineage.parentThreadId'),
                        json_extract(payload_json,'$.lineage.relationshipToParent'),
                        json_extract(payload_json,'$.lineage.rootThreadId')
                 FROM orchestration_v2_projection_threads WHERE thread_id=?1",[id],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?)))?;
            assert_eq!(actual.as_deref(),parent);
            assert_eq!(relation.is_none(),parent.is_none());
            assert_eq!(actual_root,root);
        }
        assert_eq!(db.query_row("SELECT count(*) FROM provider_session_runtime",[],|r|r.get::<_,i64>(0))?,1);
        assert_eq!(db.query_row("SELECT status FROM orchestration_v2_effect_outbox WHERE effect_id='other'",[],|r|r.get::<_,String>(0))?,"pending");
        assert_eq!(db.query_row("SELECT count(*) FROM orchestration_v2_effect_outbox WHERE command_id='seed' AND status='cancelled'",[],|r|r.get::<_,i64>(0))?,3);
        assert_eq!(db.query_row("SELECT count(*) FROM orchestration_v2_effect_outbox WHERE command_id='delete' AND effect_type='delegated-tasks.stop' AND json_array_length(payload_json,'$.targets')>0",[],|r|r.get::<_,i64>(0))?,0);
        Ok(())
    })?;
    let message = |tid: &str| OrchestrationDomainEvent {
        base: EventBase {
            id: format!("late-{tid}"),
            thread_id: tid.into(),
            run_id: None,
            node_id: None,
            driver: None,
            provider_instance_id: None,
            raw_event_id: None,
            occurred_at: NOW.into(),
        },
        event_type: "message.updated".into(),
        payload: json!({"id":tid,"text":"late"}),
    };
    let late = sink
        .commit_command(CommitCommandInput {
            command_id: "late-provider".into(),
            command_type: "provider.event".into(),
            aggregate_kind: "thread".into(),
            aggregate_id: "selected".into(),
            occurred_at: NOW.into(),
            actor_kind: "provider".into(),
            events: vec![message("selected")],
            effects: vec![],
            cancel_outbox: None,
            barrier_threads: vec![],
        })
        .await;
    assert!(late.is_err());
    for tid in ["selected", "keep"] {
        sink.enqueue_provider_snapshot(ProviderSnapshotUnit::new(tid, tid, message(tid)))?;
    }
    let outcomes = sink.flush_provider_batch().await?;
    assert!(
        matches!(&outcomes[..],[ProviderBatchUnitOutcome::RolledBack(reason), ProviderBatchUnitOutcome::Committed(_)] if reason.contains("deleted"))
    );
    kernel.read(|db|{
        assert_eq!(db.query_row("SELECT count(*) FROM orchestration_v2_projection_messages WHERE thread_id='selected'",[],|r|r.get::<_,i64>(0))?,0);
        Ok(())
    })?;
    drop(sink);
    drop(kernel);
    std::fs::remove_file(path)?;
    Ok(())
}
