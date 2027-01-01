use super::*;
use crate::{CommitCommandInput, EventSink, ProviderBatchUnitOutcome, ProviderSnapshotUnit};
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_orchestrator::wire_projection::WireProjector;
use serde_json::json;
use std::sync::Arc;

const NOW: &str = "2026-12-29T00:00:00.000Z";

fn event(id: &str, kind: &str, payload: Value) -> OrchestrationDomainEvent {
    OrchestrationDomainEvent {
        base: EventBase {
            id: id.into(),
            thread_id: "thread".into(),
            run_id: None,
            node_id: None,
            provider_instance_id: Some("codex-work".into()),
            driver: Some("codex".into()),
            occurred_at: NOW.into(),
            raw_event_id: None,
        },
        event_type: kind.into(),
        payload,
    }
}

fn commit(id: &str, events: Vec<OrchestrationDomainEvent>) -> CommitCommandInput {
    CommitCommandInput {
        command_id: id.into(),
        command_type: "provider.event".into(),
        aggregate_kind: "thread".into(),
        aggregate_id: "thread".into(),
        occurred_at: NOW.into(),
        actor_kind: "provider".into(),
        events,
        effects: Vec::new(),
        cancel_outbox: None,
        barrier_threads: Vec::new(),
    }
}

fn keys(kernel: &SqliteKernel) -> Result<Vec<String>, SqliteError> {
    kernel.read(|db| {
        let mut stmt = db.prepare(
            "SELECT skill_key FROM orchestration_v2_projection_skill_usages
             WHERE thread_id='thread' AND provider_instance_id='codex-work' ORDER BY skill_key",
        )?;
        Ok(stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    })
}

#[tokio::test]
async fn real_sink_deduplicates_large_inputs_and_keeps_index_during_retention()
-> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::temp_dir().join(format!("skill-{}.sqlite", rand::random::<u64>()));
    let db = Arc::new(SqliteKernel::open(&path)?);
    let sink = EventSink::new(Arc::clone(&db));
    let items = vec![
        event(
            "create",
            "thread.created",
            json!({"id":"thread","projectId":"p","title":"test","providerInstanceId":"codex-work"}),
        ),
        event(
            "text",
            "message.updated",
            json!({"id":"msg", "role":"user",
            "text":"/review $vendor:refactor $HOME /tmp/skill test$invalid $12.00"}),
        ),
        event(
            "invoke",
            "turn-item.updated",
            json!({"id":"t1","type":"dynamic_tool","toolName":"plugin__skill",
            "input":{"skill":"plugin:audit"},"output":"$ignored"}),
        ),
        event(
            "terminal",
            "turn-item.updated",
            json!({"id":"t2","type":"command_execution",
            "input":"echo /not/read/SKILL.md; Get-Content 'C:\\some path\\lint\\SKILL.md'"}),
        ),
        event(
            "ignore",
            "turn-item.updated",
            json!({"id":"t3","type":"dynamic_tool","toolName":"Write",
            "input":{"file_path":"/skills/wrong/SKILL.md"}}),
        ),
    ];
    assert!(
        sink.commit_command(commit("initial", items))
            .await?
            .committed
    );
    let read = json!({"id":"t4","type":"dynamic_tool","toolName":"read_multiple_files",
        "input":{"data":"x".repeat(20000),"paths":["/tmp/a/SKILL.md","/tmp/b/SKILL.md","/tmp/b/SKILL.md"]}});
    for id in ["start", "done"] {
        let payload = event(id, "turn-item.updated", read.clone());
        sink.enqueue_provider_snapshot(ProviderSnapshotUnit::new("thread", "t4", payload))?;
        assert!(matches!(
            sink.flush_provider_batch().await?.as_slice(),
            [ProviderBatchUnitOutcome::Committed(_)]
        ));
    }
    let expected = [
        "a",
        "b",
        "lint",
        "plugin:audit",
        "review",
        "vendor:refactor",
    ];
    assert_eq!(keys(&db)?, expected);
    db.submit_write(|tx| {
        assert_eq!(
            tx.execute("DELETE FROM orchestration_v2_projection_skill_usages", [])?,
            6
        );
        Ok(())
    })?;
    for kind in [false, true, false, true] {
        assert!(!backfill_page(&db, kind)?);
    }
    assert_eq!(keys(&db)?, expected);
    db.submit_write(|tx| {
        assert_eq!(
            tx.execute("DELETE FROM orchestration_v2_projection_turn_items", [])?,
            4
        );
        Ok(())
    })?;
    assert_eq!(keys(&db)?, expected);
    let deleted = event("deleted", "thread.deleted", json!({"id":"thread"}));
    assert!(
        sink.commit_command(commit("delete", vec![deleted]))
            .await?
            .committed
    );
    assert!(keys(&db)?.is_empty());
    drop(sink);
    drop(db);
    std::fs::remove_file(path)?;
    Ok(())
}

#[tokio::test]
async fn upgrade_rescans_both_sources_and_resumes_between_pages()
-> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::temp_dir().join(format!("skill-v2-{}.sqlite", rand::random::<u64>()));
    let db = Arc::new(SqliteKernel::open(&path)?);
    let sink = EventSink::new(Arc::clone(&db));
    let items = vec![
        event(
            "create",
            "thread.created",
            json!({"id":"thread","projectId":"p","title":"test","providerInstanceId":"codex-work"}),
        ),
        event(
            "user",
            "message.updated",
            json!({"id":"first","role":"user","text":"请用$code-skeleton分析",
            "context":{"records":[{"kind":"skill","name":"context"}]}}),
        ),
    ];
    assert!(sink.commit_command(commit("start", items)).await?.committed);
    assert_eq!(keys(&db)?, ["code-skeleton", "context"]);
    let wire = WireProjector::project_turn_item_for_wire(&json!({
        "id":"read","type":"dynamic_tool","toolName":"client_view_file",
        "input":{"File_Path":"/tools/wire/SKILL.md","content":"private".repeat(4096)}
    }));
    assert_eq!(wire["input"]["truncated"], true);
    sink.enqueue_provider_snapshot(ProviderSnapshotUnit::new(
        "thread",
        "read",
        event("batch", "turn_item.updated", wire),
    ))?;
    assert!(matches!(
        sink.flush_provider_batch().await?.as_slice(),
        [ProviderBatchUnitOutcome::Committed(_)]
    ));
    assert_eq!(keys(&db)?, ["code-skeleton", "context", "wire"]);
    db.submit_write(|tx| {
        tx.execute_batch(
            "DELETE FROM orchestration_v2_projection_skill_usages;
            INSERT INTO orchestration_v2_skill_usage_backfill VALUES
            ('extractor_version',1),('messages',999),('turn_items',999);",
        )?;
        for index in 1..=PAGE {
            tx.execute(
                "INSERT INTO orchestration_v2_projection_messages
                (message_id,thread_id,role,streaming,created_at,updated_at,payload_json)
                VALUES(?1,'thread','user',0,?2,?2,?3)",
                (
                    format!("m{index}"),
                    NOW,
                    json!({"role":"user","text":format!("/skill:tool{index}")}).to_string(),
                ),
            )?;
        }
        Ok(())
    })?;
    prepare_backfill(&db)?;
    assert!(!backfill_page(&db, false)?);
    assert_eq!(keys(&db)?, ["wire"]);
    assert!(backfill_page(&db, true)?);
    assert_eq!(keys(&db)?.len(), PAGE + 2);
    prepare_backfill(&db)?;
    assert!(!backfill_page(&db, true)?);
    assert_eq!(keys(&db)?.len(), PAGE + 3);
    db.read(|conn| {
        let version: i64 = conn.query_row(
            "SELECT last_rowid FROM orchestration_v2_skill_usage_backfill
            WHERE source='extractor_version'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(version, 2);
        Ok(())
    })?;
    drop(sink);
    drop(db);
    std::fs::remove_file(path)?;
    Ok(())
}
