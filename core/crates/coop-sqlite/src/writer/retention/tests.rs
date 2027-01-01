use super::*;
use crate::SqliteError;

fn fixture() -> Result<Connection, SqliteError> {
    let mut db = Connection::open_in_memory()?;
    crate::migrations::apply(&mut db, false)?;
    db.execute_batch(
        "INSERT INTO orchestration_v2_projection_threads
           (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,
            created_at,updated_at,payload_json)
         VALUES ('t','p','name','test','default','default','now','now','{}');
         INSERT INTO orchestration_v2_projection_runs
           (run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
         VALUES ('r','t',1,'test','completed','now','{}');
         INSERT INTO orchestration_v2_projection_turn_items
           (turn_item_id,thread_id,run_id,ordinal,type,status,updated_at,payload_json)
         VALUES ('i','t','r',1,'command_execution','completed','2020-04-01T00:00:00Z',
                 json_object('id','i','type','command_execution','input','keep',
                             'output',printf('%090000d',1)));
         INSERT INTO orchestration_events
           (event_id,aggregate_kind,stream_id,stream_version,event_type,occurred_at,
            actor_kind,payload_json,metadata_json,application_event_version)
         SELECT 'e','thread','t',1,'turn-item.updated','1600000000000','server',payload_json,'{}',2
         FROM orchestration_v2_projection_turn_items;
         INSERT INTO orchestration_events
           (event_id,aggregate_kind,stream_id,stream_version,event_type,occurred_at,
            actor_kind,payload_json,metadata_json,application_event_version)
         SELECT 'tail','thread','t',2,'turn-item.updated','1600000000000','server',payload_json,'{}',2
         FROM orchestration_v2_projection_turn_items;
         INSERT INTO orchestration_v2_projection_skill_usages(thread_id,source_id,skill_key,used_at)
           VALUES ('t','i','sample','now');
         INSERT INTO orchestration_v2_skill_usage_backfill VALUES ('turn_items',1);",
    )?;
    Ok(db)
}

fn stats(db: &Connection) -> Result<(usize, usize)> {
    db.query_row(
        "SELECT count(*),
        (SELECT length(json_extract(payload_json,'$.output'))
           FROM orchestration_v2_projection_turn_items WHERE turn_item_id='i')
        FROM orchestration_events",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
}

#[test]
fn protects_active_forked_recent_and_unindexed_steps() -> Result<(), SqliteError> {
    for guard in [
        "UPDATE orchestration_v2_projection_runs SET status='running'",
        "UPDATE orchestration_v2_projection_runs SET status='rolled_back'",
        "UPDATE orchestration_v2_projection_turn_items SET status='pending'",
        "UPDATE orchestration_v2_projection_turn_items SET updated_at='1'",
        "INSERT INTO orchestration_v2_projection_runs
           (run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
         VALUES ('r2','t',2,'test','running','now','{}')",
        "UPDATE orchestration_v2_projection_turn_items SET provider_turn_id='p';
         INSERT INTO orchestration_v2_projection_provider_turns
           (provider_turn_id,thread_id,provider_thread_id,node_id,ordinal,status,payload_json)
         VALUES ('p','t','provider','n',1,'rolled_back','{}')",
        "UPDATE orchestration_v2_projection_turn_items SET updated_at=datetime('now')",
        "DELETE FROM orchestration_v2_skill_usage_backfill",
        "UPDATE orchestration_v2_skill_usage_backfill SET last_rowid=0",
        "INSERT INTO orchestration_v2_projection_context_transfers
         (context_transfer_id,source_thread_id,target_thread_id,type,status,updated_at,payload_json)
         VALUES ('a','t','other','fork','completed','now','{}')",
        r#"INSERT INTO orchestration_v2_projection_threads
            (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,
            created_at,updated_at,payload_json)
            VALUES ('child','p','name','test','default','default','now','now',
                    '{"forkedFrom":{"type":"run","threadId":"t","runId":"r"}}')"#,
    ] {
        let mut db = fixture()?;
        db.execute_batch(guard)?;
        StepRetention::default().batch(&mut db)?;
        assert_eq!(stats(&db)?, (2, 90000), "{guard}");
    }
    Ok(())
}

#[test]
fn guards_use_indexed_lookups() -> Result<(), SqliteError> {
    let db = fixture()?;
    let mut explain = db.prepare(&format!("EXPLAIN QUERY PLAN {ELIGIBLE}"))?;
    let details = explain
        .query_map(("i", "t", 1, "command_execution"), |r| {
            r.get::<_, String>(3)
        })?
        .collect::<Result<Vec<_>>>()?;
    for detail in &details {
        assert!(
            !detail.starts_with("SCAN ") || detail == "SCAN CONSTANT ROW",
            "{details:?}"
        );
    }
    Ok(())
}

#[test]
fn deletes_only_old_tool_events_and_advances_watermark_atomically() -> Result<(), SqliteError> {
    let mut db = fixture()?;
    db.execute_batch(
        "CREATE TRIGGER stop BEFORE INSERT ON orchestration_v2_projection_metadata
                     BEGIN SELECT RAISE(ABORT,'stop'); END",
    )?;
    let mut retention = StepRetention::default();
    assert!(retention.batch(&mut db).is_err());
    assert_eq!(stats(&db)?, (2, 90000));
    db.execute_batch("DROP TRIGGER stop")?;
    retention.batch(&mut db)?;
    assert_eq!(stats(&db)?, (1, 16389));
    let scalar = |sql| db.query_row(sql, [], |r| r.get::<_, i64>(0));
    assert_eq!(scalar("SELECT sequence FROM orchestration_events")?, 2);
    assert_eq!(
        scalar(
            "SELECT last_sequence FROM orchestration_v2_projection_metadata
                       WHERE projection_name='event-log-deleted-through'"
        )?,
        1
    );
    assert_eq!(
        scalar(
            "SELECT count(*) FROM orchestration_v2_projection_skill_usages WHERE skill_key='sample'"
        )?,
        1
    );
    assert_eq!(
        scalar(
            "SELECT count(*) FROM orchestration_v2_projection_turn_items
                       WHERE json_extract(payload_json,'$.input')='keep'"
        )?,
        1
    );
    Ok(())
}

#[test]
fn steps_past_a_full_page_of_protected_rows() -> Result<(), SqliteError> {
    let mut db = fixture()?;
    db.execute_batch(
        "UPDATE orchestration_v2_projection_turn_items SET rowid=129;
        UPDATE orchestration_v2_skill_usage_backfill SET last_rowid=129;
        WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<128)
        INSERT INTO orchestration_v2_projection_turn_items
        (rowid,turn_item_id,thread_id,ordinal,type,status,updated_at,payload_json)
        SELECT n,n,'u',n,'user_message','completed','now','{}' FROM ids",
    )?;
    let mut retention = StepRetention::default();
    retention.batch(&mut db)?;
    assert_eq!(stats(&db)?.1, 90000);
    retention.batch(&mut db)?;
    assert_eq!(stats(&db)?.1, 16389);
    Ok(())
}
