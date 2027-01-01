use super::*;

#[test]
fn automatic_advance_waits_for_the_matching_checkpoint_settlement()
-> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let home = std::env::temp_dir().join(format!("queued-checkpoint-{}", random_hex(12)));
    std::fs::create_dir(&home)?;
    let store = ShellStore::new(
        Arc::new(SqliteKernel::open(&home.join("state.sqlite"))?),
        home.clone(),
    );
    store.allow_unattached_runs();
    store.dispatch_command(&json!({"type":"thread.create","commandId":"create","projectId":"p","threadId":"t","title":"Test"}))?;
    for (id, mode) in [
        ("first", "start_immediately"),
        ("next", "queue_after_active"),
    ] {
        store.dispatch_command(
            &json!({"type":"message.dispatch","threadId":"t","commandId":id,"messageId":id,
            "text":"hello","attachments":[],"dispatchMode":{"type":mode}}),
        )?;
    }
    store.sqlite.submit_write(|tx| {
        tx.execute_batch(
            "UPDATE orchestration_v2_projection_runs SET status='completed',completed_at='2026-12-22T00:00:00Z',
               payload_json=json_set(payload_json,'$.status','completed') WHERE run_id='run:first';
             INSERT INTO orchestration_v2_effect_outbox
               (effect_id,command_id,thread_id,effect_type,payload_json,status,attempt_count,available_at,created_at,updated_at)
               VALUES ('capture','c','t','checkpoint.capture',json_object('runId','run:first','scopeId','s','ordinal',1),'pending',0,'0','0','0');")?;
        Ok(())
    })?;
    let advance = || -> Result<String, SqliteError> {
        store.start_after_completion("t", "run:first");
        store.sqlite.read(|db| {
            Ok(db.query_row(
                "SELECT status FROM orchestration_v2_projection_runs WHERE run_id='run:next'",
                [],
                |r| r.get(0),
            )?)
        })
    };
    assert_eq!(advance()?, "queued");
    store.sqlite.submit_write(|tx| {
        tx.execute(
            "UPDATE orchestration_v2_effect_outbox SET status='running' WHERE effect_id='capture'",
            [],
        )?;
        Ok(())
    })?;
    assert_eq!(advance()?, "queued");
    store.sqlite.submit_write(|tx| {
        tx.execute("UPDATE orchestration_v2_effect_outbox SET status='succeeded' WHERE effect_id='capture'", [])?;
        Ok(())
    })?;
    assert_eq!(advance()?, "starting");
    assert_eq!(advance()?, "starting");
    drop(store);
    std::fs::remove_dir_all(home)?;
    Ok(())
}
