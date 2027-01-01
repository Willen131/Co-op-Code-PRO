use super::*;
use crate::provider_execution::tests::{TestResult, dispatch, fixture};
use coop_orchestrator::ClaimPlanOptions;
use std::fs;

pub(super) fn init_repo(root: &Path) -> TestResult {
    fs::create_dir(root)?;
    assert!(
        std::process::Command::new("git")
            .current_dir(root)
            .args(["init", "--quiet"])
            .status()?
            .success()
    );
    Ok(())
}

fn persisted(sink: &EventSink, ordinal: u64) -> TestResult<Value> {
    let (event, projection): (String, String) = sink.kernel().read(|db| {
        Ok(db.query_row(
            "SELECT e.payload_json,c.payload_json
             FROM orchestration_v2_projection_checkpoints c
             JOIN orchestration_events e ON e.event_id='evt:checkpoint.captured:'||c.checkpoint_id
             WHERE c.thread_id='t' AND c.ordinal_within_scope=?1",
            [ordinal],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    })?;
    let event: Value = serde_json::from_str(&event)?;
    assert_eq!(event, serde_json::from_str::<Value>(&projection)?);
    Ok(event)
}

#[tokio::test]
async fn outbox_caps_checkpoint_before_persisting_event_and_projection() -> TestResult {
    let (dir, sink) = fixture()?;
    let root = dir.0.join("repo");
    init_repo(&root)?;
    fs::write(root.join("removed.txt"), "old\n")?;
    let exec = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    exec.submit(&dispatch(&sink, "t", "codex")?, &root)?;
    let store = exec.pool.store();
    let row = store
        .claim_next(
            "worker",
            ClaimPlanOptions {
                now_ms: 1_900_000_000_000,
                ..Default::default()
            },
        )?
        .ok_or("missing turn")?;
    let job = exec
        .jobs
        .lock()
        .get(&row.effect_id)
        .cloned()
        .ok_or("missing job")?;
    let ctx = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
    prepare(&sink, &job).await?;
    let baseline = persisted(&sink, 0)?;
    assert_eq!(baseline["status"], "ready");
    assert_eq!(baseline["files"], json!([]));
    assert!(baseline.get("filesTotal").is_none());
    let mut turn = events::Turn::new(&sink, &ctx, &job);
    turn.thread_id = Some("native".into());
    turn.turn_id = Some("turn".into());
    turn.publish("running", None).await?;
    fs::remove_file(root.join("removed.txt"))?;
    for i in 0..200 {
        fs::write(root.join(format!("file-{i:03}.txt")), format!("new\n{i}\n"))?;
    }
    turn.publish("completed", None).await?;
    store.succeed(&ctx.effect.effect_id, "worker", 1_900_000_000_000)?;
    exec.pool.start();
    exec.drain().await?;
    exec.shutdown().await;
    let captured = persisted(&sink, 1)?;
    assert_eq!(captured["status"], "ready");
    assert_eq!(captured["files"].as_array().map(Vec::len), Some(200));
    assert_eq!(
        captured["filesTotal"],
        json!({"count":201,"additions":400,"deletions":1})
    );
    assert_eq!(
        captured["files"][0],
        json!({
            "path":"file-000.txt","kind":"added","additions":2,"deletions":0
        })
    );
    Ok(())
}

#[test]
fn capture_allows_only_an_unclaimed_successor_behind_its_barrier() -> TestResult {
    let (_dir, sink) = fixture()?;
    dispatch(&sink, "t", "codex")?;
    let (run, ordinal) = sink.kernel().submit_write(|tx| {
        tx.execute_batch(
            "UPDATE orchestration_v2_projection_runs SET status='completed';
             INSERT INTO orchestration_v2_projection_checkpoint_scopes
                (scope_id,thread_id,node_id,kind,ordinal_within_parent,advances_app_run_count,created_at,payload_json)
                VALUES ('s','t','node','root_run',0,1,'now',json_object('cwd','repo'));
             INSERT INTO orchestration_v2_projection_runs
                (run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
                VALUES ('next','t',2,'codex','starting','now','{}');
             INSERT INTO orchestration_v2_effect_outbox
                (rowid,effect_id,command_id,thread_id,effect_type,payload_json,status,attempt_count,available_at,created_at,updated_at)
                VALUES (123,'next','next','t','provider-turn.start',json_object('runId','next'),'pending',0,'0','0','0');",
        )?;
        Ok(tx.query_row("SELECT run_id,ordinal FROM orchestration_v2_projection_runs WHERE status='completed'",
            [], |r| Ok((r.get::<_,String>(0)?,r.get::<_,u64>(1)?)))?)
    })?;
    let target = |id| load_target(&sink, "t", "s", &run, ordinal, id);
    assert!(target(124)?.is_none());
    assert!(target(122)?.is_some());
    sink.kernel().submit_write(|tx| {
        tx.execute(
            "UPDATE orchestration_v2_effect_outbox SET attempt_count=1 WHERE effect_id='next'",
            [],
        )?;
        Ok(())
    })?;
    assert!(target(122)?.is_none());
    Ok(())
}
