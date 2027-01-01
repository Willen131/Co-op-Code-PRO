use super::super::{EventBase, capture, checkpoint_tests::init_repo, project};
use super::*;
use crate::provider_execution::tests::{TestResult, fixture};
use std::fs;

#[test]
fn previous_ready_uses_indexed_range_and_run_lookup() -> TestResult {
    let (_dir, sink) = fixture()?;
    let plan = sink.kernel().read(|db| {
        let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {PREVIOUS_READY}"))?;
        let rows = stmt.query_map(("t", "s", 8), |row| row.get::<_, String>(3))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?.join("\n"))
    })?;
    assert!(
        plan.contains("SEARCH c") && plan.contains("ordinal_within_scope<?"),
        "{plan}"
    );
    assert!(
        plan.contains("SEARCH r") && plan.contains("run_id=?"),
        "{plan}"
    );
    assert!(
        !plan.contains("SCAN ") && !plan.contains("TEMP B-TREE"),
        "{plan}"
    );
    Ok(())
}

async fn snapshot(sink: &EventSink, root: &Path, ordinal: u64) -> TestResult<Value> {
    let base = EventBase {
        id: format!("capture-{ordinal}"),
        thread_id: "t".into(),
        run_id: Some(format!("r{ordinal}")),
        node_id: Some("node".into()),
        driver: Some("codex".into()),
        provider_instance_id: Some("codex".into()),
        raw_event_id: None,
        occurred_at: "2026-12-01T01:02:03.000Z".into(),
    };
    let event = capture(sink, &base, root, "s", ordinal, ordinal).await;
    Ok(sink.kernel().submit_write(move |tx| {
        project(tx, &event)?;
        Ok(event.payload)
    })?)
}

fn prepare_scope(sink: &EventSink) -> TestResult {
    sink.kernel().submit_write(|tx| {
        tx.execute_batch(
            "INSERT INTO orchestration_v2_projection_checkpoint_scopes
                (scope_id,thread_id,node_id,kind,ordinal_within_parent,advances_app_run_count,created_at,payload_json)
                VALUES ('s','t','node','root_run',0,1,'now','{}');",
        )?;
        Ok(())
    })?;
    Ok(())
}

#[tokio::test]
async fn diffs_skip_gaps_stale_checkpoints_and_rolled_back_runs() -> TestResult {
    let (dir, sink) = fixture()?;
    let root = dir.0.join("repo");
    init_repo(&root)?;
    prepare_scope(&sink)?;
    sink.kernel().submit_write(|tx| {
        tx.execute_batch(
            "INSERT INTO orchestration_v2_projection_runs
                (run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
                VALUES ('r1','t',1,'codex','completed','now','{}'),
                       ('r2','t',2,'codex','interrupted','now','{}'),
                       ('r3','t',3,'codex','completed','now','{}'),
                       ('r8','t',8,'codex','completed','now','{}');",
        )?;
        Ok(())
    })?;
    assert_eq!(snapshot(&sink, &root, 0).await?["status"], "ready");
    let original = " 中文 文件.txt";
    fs::write(root.join(original), "first\n")?;
    let first = snapshot(&sink, &root, 1).await?;
    assert_eq!(
        first["files"],
        json!([{
            "path":original,"kind":"added","additions":1,"deletions":0
        }])
    );
    assert!(first.get("filesTotal").is_none());
    fs::rename(root.join(original), root.join("new.txt"))?;
    let third = snapshot(&sink, &root, 3).await?;
    assert_eq!(
        third["files"],
        json!([{
            "oldPath":original,"path":"new.txt","kind":"renamed","additions":0,"deletions":0
        }])
    );

    sink.kernel().submit_write(|tx| {
        tx.execute_batch(
            "UPDATE orchestration_v2_projection_runs SET status='rolled_back' WHERE run_id='r3';
             INSERT INTO orchestration_v2_projection_checkpoints
                (checkpoint_id,thread_id,scope_id,node_id,ordinal_within_scope,status,captured_at,payload_json)
                VALUES ('stale','t','s','node',4,'stale','now','{}'),
                       ('missing','t','s','node',5,'missing','now','{}'),
                       ('other-scope','t','other','node',6,'ready','now','{}'),
                       ('other-thread','other','s','node',7,'ready','now','{}'),
                       ('future','t','s','node',9,'ready','now','{}');",
        )?;
        Ok(())
    })?;
    fs::rename(root.join("new.txt"), root.join(original))?;
    fs::write(root.join(original), "first\nnext\n")?;
    fs::write(root.join("data.bin"), b"a\0b")?;
    let after = snapshot(&sink, &root, 8).await?;
    assert_eq!(
        after["files"],
        json!([
            {"path":original,"kind":"modified","additions":1,"deletions":0},
            {"path":"data.bin","kind":"added","additions":0,"deletions":0}
        ])
    );

    Ok(())
}

#[tokio::test]
async fn no_ready_baseline_keeps_capture_ready() -> TestResult {
    let (dir, sink) = fixture()?;
    let root = dir.0.join("repo");
    init_repo(&root)?;
    prepare_scope(&sink)?;
    fs::write(root.join("first.txt"), "first\n")?;
    let first = snapshot(&sink, &root, 1).await?;
    assert_eq!(first["status"], "ready");
    assert_eq!(first["files"], json!([]));
    assert!(first.get("filesTotal").is_none());
    Ok(())
}

#[tokio::test]
async fn invalid_stored_ref_never_falls_back_to_an_existing_ordinal_ref() -> TestResult {
    let (dir, sink) = fixture()?;
    let root = dir.0.join("repo");
    init_repo(&root)?;
    prepare_scope(&sink)?;
    let baseline = snapshot(&sink, &root, 0).await?;
    assert_eq!(baseline["status"], "ready");
    for (previous, stored) in [
        (0_u64, Some("--stat".to_owned())),
        (1, Some(checkpoint_ref_for_scope("s", 0))),
        (2, Some(checkpoint_ref_for_scope("other", 2))),
        (3, None),
    ] {
        sink.kernel().submit_write(move |tx| {
            tx.execute(
                "UPDATE orchestration_v2_projection_checkpoints
                 SET payload_json=json_set(payload_json,'$.ref',?1)
                 WHERE thread_id='t' AND scope_id='s' AND ordinal_within_scope=?2",
                (stored, previous),
            )?;
            Ok(())
        })?;
        fs::write(root.join("change.txt"), format!("{previous}\n"))?;
        let captured = snapshot(&sink, &root, previous + 1).await?;
        assert_eq!(captured["status"], "ready");
        assert_eq!(captured["files"], json!([]), "baseline {previous}");
    }
    Ok(())
}

#[tokio::test]
async fn lost_baseline_ref_keeps_capture_ready_and_usable_next_turn() -> TestResult {
    let (dir, sink) = fixture()?;
    let root = dir.0.join("repo");
    init_repo(&root)?;
    prepare_scope(&sink)?;
    assert_eq!(snapshot(&sink, &root, 0).await?["status"], "ready");
    VcsEngine::new()
        .delete_checkpoint_ref(&root, "s", 0)
        .await?;
    fs::write(root.join("removed.txt"), "old\n")?;
    let unavailable = snapshot(&sink, &root, 1).await?;
    assert_eq!(unavailable["status"], "ready");
    assert_eq!(unavailable["files"], json!([]));
    assert!(unavailable.get("filesTotal").is_none());
    fs::remove_file(root.join("removed.txt"))?;
    assert_eq!(
        snapshot(&sink, &root, 2).await?["files"],
        json!([{
            "path":"removed.txt","kind":"deleted","additions":0,"deletions":1
        }])
    );
    Ok(())
}
