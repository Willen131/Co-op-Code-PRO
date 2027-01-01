use coop_server_gateway::projection_sql_history::{BoundedQuery, load_bounded_thread_snapshot};
use serde_json::{Value, json};

use super::{HistoryQuery, TestResult, history, load_thread_history_page};

#[test]
fn inherited_message_is_never_replaced_by_a_child_record() -> TestResult {
    let (_fixture, db) = history(1, 0)?;
    db.submit_write(|tx| {
        tx.execute_batch(r#"
            INSERT INTO orchestration_v2_projection_runs
                (run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
                VALUES ('r','t',1,'codex','completed','1','{"id":"r","ordinal":1,"status":"completed"}');
            UPDATE orchestration_v2_projection_turn_items SET run_id='r',
                payload_json=json_set(payload_json,'$.runId','r','$.messageId','m','$.text','same');
            INSERT INTO orchestration_v2_projection_threads
                (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,updated_at,payload_json)
                VALUES ('fork','p','fork','codex','default','default','2','3','{"forkedFrom":{"type":"run","threadId":"t","runId":"r"}}');
            INSERT INTO orchestration_v2_projection_messages
                (message_id,thread_id,role,streaming,created_at,updated_at,payload_json)
                VALUES ('m','fork','assistant',0,'1','2','{"id":"m","text":"same"}');
        "#)?;
        Ok(())
    })?;
    let snapshot = load_bounded_thread_snapshot(
        &db,
        "fork",
        0,
        &BoundedQuery {
            dedupe_bodies: true,
            ..Default::default()
        },
    )?;
    let projection = &snapshot["projection"];
    assert_eq!(projection["messages"][0]["text"], "same");
    let inherited = &projection["visibleTurnItems"][0];
    assert_eq!(inherited["visibility"], "inherited");
    assert_eq!(inherited["item"]["text"], "same");
    assert!(inherited["item"].get("textOmitted").is_none());
    Ok(())
}

#[test]
fn dedupe_is_opt_in_and_reversible_using_only_matching_snapshot_records() -> TestResult {
    let (_fixture, db) = history(6, 0)?;
    db.submit_write(|tx| {
        tx.execute_batch(r#"
            INSERT INTO orchestration_v2_projection_messages
                (message_id,thread_id,role,streaming,created_at,updated_at,payload_json)
                VALUES ('m','t','assistant',0,'1','2','{"id":"m","text":"answer"}'),
                       ('u','t','user',0,'1','2','{"id":"u","text":"question"}');
            INSERT INTO orchestration_v2_projection_checkpoints
                (checkpoint_id,thread_id,scope_id,node_id,ordinal_within_scope,status,captured_at,payload_json)
                VALUES ('c','t','scope','n',1,'completed','1','{"id":"c","files":[{"path":"file.rs"}]}');
            INSERT INTO orchestration_v2_projection_subagents
                (subagent_id,thread_id,parent_node_id,provider,origin,status,updated_at,payload_json)
                VALUES ('s','t','n','codex','native','completed','1','{"id":"s","prompt":"check","result":"done"}');
            UPDATE orchestration_v2_projection_turn_items SET
                payload_json=json_set(payload_json,'$.messageId','m','$.text','answer') WHERE ordinal=1;
            UPDATE orchestration_v2_projection_turn_items SET type='user_message',
                payload_json=json_set(payload_json,'$.type','user_message','$.messageId','u','$.text','question') WHERE ordinal=2;
            UPDATE orchestration_v2_projection_turn_items SET type='checkpoint',
                payload_json=json_set(payload_json,'$.type','checkpoint','$.checkpointId','c',
                    '$.files',json('[{"path":"file.rs"}]')) WHERE ordinal=3;
            UPDATE orchestration_v2_projection_turn_items SET type='subagent',
                payload_json=json_set(payload_json,'$.type','subagent','$.subagentId','s',
                    '$.prompt','check','$.result','done') WHERE ordinal=4;
            UPDATE orchestration_v2_projection_turn_items SET
                payload_json=json_set(payload_json,'$.messageId','m','$.text','different') WHERE ordinal=5;
            UPDATE orchestration_v2_projection_turn_items SET
                payload_json=json_set(payload_json,'$.messageId','missing','$.text','answer') WHERE ordinal=6;
        "#)?;
        Ok(())
    })?;
    let plain = load_bounded_thread_snapshot(&db, "t", 0, &BoundedQuery::default())?;
    let original = &plain["projection"];
    assert_eq!(original["turnItems"][0]["text"], "answer");
    assert_eq!(original["turnItems"][1]["text"], "question");
    assert_eq!(
        original["turnItems"][2]["files"],
        json!([{"path":"file.rs"}])
    );
    assert_eq!(original["turnItems"][3]["prompt"], "check");
    assert_eq!(original["turnItems"][3]["result"], "done");

    for compact_turn_items in [true, false] {
        let snapshot = load_bounded_thread_snapshot(
            &db,
            "t",
            0,
            &BoundedQuery {
                compact_turn_items,
                dedupe_bodies: true,
                defer_work: true,
                ..Default::default()
            },
        )?;
        let projection = &snapshot["projection"];
        for records in ["messages", "checkpoints", "subagents"] {
            assert_eq!(projection[records], original[records]);
        }
        let rows = projection["visibleTurnItems"].as_array().ok_or("rows")?;
        assert_eq!(rows[0]["item"]["text"], "");
        assert_eq!(rows[0]["item"]["textOmitted"], true);
        assert_eq!(rows[1]["item"]["text"], "");
        assert_eq!(rows[1]["item"]["textOmitted"], true);
        assert_eq!(rows[2]["item"]["files"], json!([]));
        assert_eq!(rows[2]["item"]["filesOmitted"], true);
        assert_eq!(rows[3]["item"]["prompt"], "");
        assert_eq!(rows[3]["item"]["promptOmitted"], true);
        assert_eq!(rows[3]["item"].get("result"), Some(&Value::Null));
        assert_eq!(rows[3]["item"]["resultOmitted"], true);
        assert_eq!(rows[4]["item"], original["turnItems"][4]);
        assert_eq!(rows[5]["item"], original["turnItems"][5]);
        if compact_turn_items {
            assert_eq!(projection["turnItems"], json!([]));
            assert_eq!(snapshot["turnItemsOmitLocalVisible"], true);
        } else {
            for (idx, row) in rows.iter().enumerate() {
                assert_eq!(projection["turnItems"][idx], row["item"]);
            }
        }
    }
    let history = load_thread_history_page(&db, "t", 0, &HistoryQuery::default())?;
    assert_eq!(history["items"], original["visibleTurnItems"]);
    Ok(())
}
