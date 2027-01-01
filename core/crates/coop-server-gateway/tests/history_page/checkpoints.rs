use coop_orchestrator::MAX_WIRE_CHECKPOINT_FILES;
use coop_server_gateway::projection_sql_history::{BoundedQuery, load_bounded_thread_snapshot};
use serde_json::json;

use super::{HistoryQuery, TestResult, history, load_thread_history_page};

#[test]
fn window_keeps_local_checkpoint_history_without_loading_old_run_bodies() -> TestResult {
    let (_fixture, db) = history(180, 8)?;
    db.submit_write(|tx| {
        tx.execute_batch(r#"
            WITH runs(id,n,state) AS (VALUES ('old',1,'completed'),('undo',2,'rolled_back'),
                ('unrelated',3,'rolled_back'),('latest',4,'completed'))
            INSERT INTO orchestration_v2_projection_runs
                (run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
                SELECT id,'t',n,'codex',state,'1',json_object('id',id,'ordinal',n,'status',state,
                    'userMessageId','prompt-'||id) FROM runs;
            INSERT INTO orchestration_v2_projection_messages
                (message_id,thread_id,role,streaming,created_at,updated_at,payload_json)
                VALUES ('prompt-undo','t','user',0,'1','2','{"id":"prompt-undo","text":"old prompt"}');
            INSERT INTO orchestration_v2_projection_threads
                (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,updated_at,payload_json)
                VALUES ('child','p','fork','codex','default','default','2','3','{"forkedFrom":{"type":"run","threadId":"t","runId":"old"}}');
            INSERT INTO orchestration_v2_projection_checkpoints
                (checkpoint_id,thread_id,scope_id,run_id,node_id,ordinal_within_scope,status,captured_at,payload_json)
                VALUES ('stale','t','scope','undo','n',2,'stale','1','{"id":"stale","runId":"undo","status":"stale","files":[]}'),
                       ('before','t','scope','old','n',1,'ready','1','{"id":"before","runId":"old","status":"ready"}'),
                       ('baseline','t','scope',NULL,'n',0,'missing','1','{"id":"baseline","appRunOrdinal":0,"status":"missing","scopeId":"scope","ordinalWithinScope":0}');
        "#)?;
        let files = vec![json!({"path":"new","oldPath":"old","kind":"renamed","additions":2,"deletions":1}); 237];
        tx.execute("UPDATE orchestration_v2_projection_checkpoints
            SET payload_json=json_set(payload_json,'$.files',json(?1)) WHERE checkpoint_id='before'",
            [json!(files).to_string()])?;
        tx.execute("UPDATE orchestration_v2_projection_turn_items SET run_id='old',type='checkpoint',
            payload_json=json_set(payload_json,'$.type','checkpoint','$.runId','old',
                '$.checkpointId','before','$.files',json(?1)) WHERE ordinal=1",
            [json!(files).to_string()])?;
        Ok(())
    })?;
    let query = BoundedQuery {
        compact_turn_items: true,
        dedupe_bodies: true,
        defer_work: true,
        ..Default::default()
    };
    let snapshot = load_bounded_thread_snapshot(&db, "t", 42, &query)?;
    let projection = &snapshot["projection"];
    let checkpoints = projection["checkpoints"].as_array().ok_or("checkpoints")?;
    assert_eq!(checkpoints.len(), 3);
    assert_eq!(checkpoints[0]["id"], "baseline");
    assert!(checkpoints[0]["appRunOrdinal"].is_null());
    assert_eq!(checkpoints[0]["files"], json!([]));
    assert_eq!(checkpoints[1]["id"], "before");
    assert_eq!(checkpoints[2]["status"], "stale");
    let runs = projection["runs"].as_array().ok_or("runs")?;
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0]["id"], "undo");
    assert_eq!(runs[0]["status"], "rolled_back");
    assert_eq!(runs[1]["id"], "latest");
    assert_eq!(projection["messages"], json!([]));
    assert_eq!(projection["turnItems"], json!([]));
    let mut cursor = snapshot["historyCursor"].clone();
    for _ in 0..2 {
        let page = load_thread_history_page(
            &db,
            "t",
            42,
            &HistoryQuery {
                cursor: Some(cursor.as_str().ok_or("cursor")?.into()),
                ..Default::default()
            },
        )?;
        cursor = page["nextCursor"].clone();
        if cursor.is_null() {
            let item = &page["items"][0]["item"];
            assert_eq!(item["checkpointId"], "before");
            assert_eq!(item["files"], checkpoints[1]["files"]);
            assert_eq!(item["filesTotal"], checkpoints[1]["filesTotal"]);
        }
    }
    assert!(cursor.is_null());
    let child = load_bounded_thread_snapshot(&db, "child", 42, &query)?;
    assert_eq!(child["projection"]["runs"], json!([]));
    assert_eq!(child["projection"]["checkpoints"], json!([]));
    let inherited = &child["projection"]["visibleTurnItems"][0];
    assert_eq!(inherited["visibility"], "inherited");
    for record in [&checkpoints[1], &inherited["item"]] {
        assert_eq!(
            record["files"].as_array().map(Vec::len),
            Some(MAX_WIRE_CHECKPOINT_FILES)
        );
        assert_eq!(record["files"][0]["oldPath"], "old");
        assert_eq!(
            record["filesTotal"],
            json!({"count":237,"additions":474,"deletions":237})
        );
    }
    Ok(())
}
