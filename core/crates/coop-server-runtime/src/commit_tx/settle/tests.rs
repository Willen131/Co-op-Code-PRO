use crate::EventSink;
use coop_orchestrator::CommandEnvelope;
use coop_sqlite::SqliteKernel;
use serde_json::json;
use std::sync::Arc;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn settlement_preserves_user_queue_and_cancels_automatic_wakes_atomically() -> TestResult {
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../.tmp")
        .join(format!("settle-{:016x}", rand::random::<u64>()));
    std::fs::create_dir(&dir)?;
    let kernel = Arc::new(SqliteKernel::open(&dir.join("test.sqlite"))?);
    let sink = EventSink::new(Arc::clone(&kernel));
    kernel.submit_write(|tx| {
        tx.execute_batch(r#"
            INSERT INTO orchestration_v2_projection_threads
              (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,updated_at,payload_json)
              VALUES ('t','p','test','codex','auto','default','2026-01-01','2026-01-01','{"id":"t"}');
            INSERT INTO orchestration_v2_projection_runs
              (run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
              VALUES ('p','t',1,'codex','completed','2026-01-01',
                 '{"id":"p","status":"completed","delegatedCompletion":{"disposition":"open","nextGeneration":2,"delivery":{"messageId":"m"}}}'),
                 ('q','t',2,'codex','queued','2026-01-01',
                 '{"id":"q","status":"queued","userMessageId":"m","queuePosition":1}'),
                 ('u','t',3,'codex','queued','2026-01-01',
                 '{"id":"u","status":"queued","userMessageId":"manual","queuePosition":2}');
            INSERT INTO orchestration_v2_projection_messages
              (message_id,thread_id,run_id,role,streaming,created_at,updated_at,payload_json)
              VALUES ('m','t','q','user',0,'2026-01-01','2026-01-01',
                 '{"id":"m","role":"user","createdBy":"agent","delegatedCompletion":{"parentRunId":"p"}}'),
                 ('manual','t','u','user',0,'2026-01-01','2026-01-01',
                 '{"id":"manual","role":"user","createdBy":"user"}');
        "#)?;
        Ok(())
    })?;
    let cmd = CommandEnvelope {
        command_id: "settle".into(),
        command: serde_json::from_value(json!({
            "type":"thread.auto-settle","snapshotAt":"2026-01-02T00:00:00Z"
        }))?,
        thread_id: "t".into(),
        occurred_at: "2026-01-03T00:00:00Z".into(),
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    };
    assert!(sink.decide_and_commit(cmd.clone()).is_err());
    kernel.submit_write(|tx| {
        tx.execute_batch(r#"
            UPDATE orchestration_v2_projection_messages
              SET payload_json=json_set(payload_json,'$.scheduledTaskId','s') WHERE message_id='manual';
            INSERT INTO orchestration_v2_projection_runtime_requests
              (runtime_request_id,thread_id,node_id,kind,status,created_at,payload_json)
              VALUES ('request','t','question','user_input','pending','2026-01-01',
                '{"id":"request","nodeId":"question","kind":"user_input","status":"pending","createdAt":"2026-01-01","responseCapability":{"type":"live"}}');
            INSERT INTO orchestration_v2_projection_subagents
              (subagent_id,thread_id,run_id,parent_node_id,provider,origin,status,updated_at,payload_json)
              VALUES ('child','t','p','n','codex','app_owned','running','2026-01-01',
                '{"id":"child","runId":"p","driver":"codex","providerInstanceId":"codex","origin":"app_owned","parentNodeId":"n","status":"running"}');
            INSERT INTO orchestration_v2_projection_provider_sessions
              (provider_session_id,thread_id,provider,status,updated_at,payload_json)
              VALUES ('session','t','codex','ready','2026-01-01','{}');
            INSERT INTO orchestration_v2_projection_turn_items
              (turn_item_id,thread_id,ordinal,type,status,updated_at,payload_json)
              VALUES ('link','t',0,'link_request','waiting','2026-01-01',
                '{"id":"link","type":"link_request","status":"waiting","linkStatus":"pending","ordinal":0}');
        "#)?;
        Ok(())
    })?;
    assert!(sink.decide_and_commit(cmd.clone()).is_err());
    kernel.submit_write(|tx| {
        tx.execute_batch(
            r#"
            UPDATE orchestration_v2_projection_runtime_requests
              SET payload_json=json_set(payload_json,'$.responseCapability.type','message');
            CREATE TRIGGER reject_settlement BEFORE UPDATE ON orchestration_v2_projection_threads
              WHEN json_extract(NEW.payload_json,'$.settledOverride')='settled'
              BEGIN SELECT RAISE(ABORT, 'reject settlement'); END;
        "#,
        )?;
        Ok(())
    })?;
    assert!(sink.decide_and_commit(cmd.clone()).is_err());
    kernel.submit_write(|tx| {
        assert_eq!(
            tx.query_row(
                "SELECT count(*) FROM orchestration_v2_projection_runs WHERE status='queued'",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            2
        );
        tx.execute_batch("DROP TRIGGER reject_settlement")?;
        Ok(())
    })?;
    let result = sink.decide_and_commit(cmd.clone())?;
    assert_eq!(result.events.len(), 8);
    assert!(!sink.decide_and_commit(cmd)?.committed);
    kernel.read(|db| {
        assert_eq!(db.query_row("SELECT count(*) FROM orchestration_v2_projection_runs WHERE status='cancelled'
            AND completed_at IS NOT NULL AND json_extract(payload_json,'$.queuePosition') IS NULL", [],|r|r.get::<_,i64>(0))?, 2);
        assert_eq!(db.query_row("SELECT json_extract(payload_json,'$.delegatedCompletion.disposition') FROM orchestration_v2_projection_runs WHERE run_id='p'", [],|r|r.get::<_,String>(0))?, "disposed");
        assert_eq!(db.query_row("SELECT completion_delivery_state FROM orchestration_v2_projection_subagents WHERE subagent_id='child' AND status='running'", [],|r|r.get::<_,String>(0))?, "disposed");
        assert_eq!(db.query_row("SELECT json_extract(payload_json,'$.decision') FROM orchestration_v2_projection_runtime_requests WHERE status='resolved'", [],|r|r.get::<_,String>(0))?, "cancel");
        assert_eq!(db.query_row("SELECT json_extract(payload_json,'$.linkStatus') FROM orchestration_v2_projection_turn_items WHERE turn_item_id='link'", [],|r|r.get::<_,String>(0))?, "cancelled");
        assert_eq!(db.query_row("SELECT count(*) FROM orchestration_v2_effect_outbox WHERE thread_id='t' AND effect_type='provider-session.detach'", [],|r|r.get::<_,i64>(0))?, 1);
        Ok(())
    })?;
    drop(sink);
    drop(kernel);
    std::fs::remove_dir_all(dir)?;
    Ok(())
}
