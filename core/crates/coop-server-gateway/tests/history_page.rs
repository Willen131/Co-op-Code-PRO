use std::error::Error;
use std::path::PathBuf;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use coop_server_gateway::GatewayError;
use coop_server_gateway::projection_sql_history::{HistoryQuery, load_thread_history_page};
use coop_sqlite::SqliteKernel;
use serde_json::json;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

#[path = "history_page/deferred.rs"]
mod deferred;

#[path = "history_page/bodies.rs"]
mod bodies;

#[path = "history_page/checkpoints.rs"]
mod checkpoints;

struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn history(count: usize, bytes: usize) -> TestResult<(Fixture, SqliteKernel)> {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("history-{}", rand::random::<u64>()));
    std::fs::create_dir_all(&dir)?;
    let fixture = Fixture(dir);
    let db = SqliteKernel::open(&fixture.0.join("history.sqlite"))?;
    db.submit_write(move |tx| {
        tx.execute("INSERT INTO orchestration_v2_projection_threads
            (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode, created_at, updated_at, payload_json)
            VALUES ('t','p','thread','codex','default','default','1','2','{}')", [])?;
        tx.execute("WITH RECURSIVE ids(n) AS (SELECT 1 WHERE ?1>0 UNION ALL SELECT n+1 FROM ids WHERE n<?1)
            INSERT INTO orchestration_v2_projection_turn_items
            (turn_item_id, thread_id, ordinal, type, status, updated_at, payload_json)
            SELECT 'i'||n, 't', n, 'assistant_message', 'completed', '1',
            json_object('id','i'||n,'threadId','t','type','assistant_message','ordinal',n,'text',?2)
            FROM ids", (count,"x".repeat(bytes)))?;
        Ok(())
    })?;
    Ok((fixture, db))
}

fn cursor(id: &str, p: usize, inclusive: bool) -> String {
    URL_SAFE_NO_PAD
        .encode(json!({"v":1,"seq":1,"st":"t","si":id,"p":p,"inclusive":inclusive}).to_string())
}

#[test]
fn page_does_not_hydrate_unrelated_tables_or_older_bodies() -> TestResult {
    let (_fixture, db) = history(80, 16)?;
    db.submit_write(|tx| {
        tx.execute_batch(
            "DROP TABLE orchestration_v2_projection_provider_sessions;
            UPDATE orchestration_v2_projection_turn_items SET payload_json=x'ff' WHERE ordinal=1;",
        )?;
        Ok(())
    })?;
    let page = load_thread_history_page(&db, "t", 42, &HistoryQuery::default())?;
    assert_eq!(page["snapshotSequence"], 42);
    assert_eq!(page["items"][0]["sourceItemId"], "i6");
    assert_eq!(page["items"][0]["position"], 5);
    assert_eq!(page["hasMoreHistory"], true);
    Ok(())
}

#[test]
fn cursor_precedes_filter_and_keeps_absolute_position() -> TestResult {
    let (_fixture, db) = history(83, 4)?;
    db.submit_write(|tx| {
        tx.execute_batch("UPDATE orchestration_v2_projection_turn_items SET type='reasoning',payload_json=json_set(payload_json,'$.type','reasoning') WHERE ordinal IN (2,80);
            INSERT INTO orchestration_v2_turn_item_positions VALUES ('t','i3',82), ('t','i82',3);")?;
        Ok(())
    })?;
    let query = HistoryQuery {
        cursor: Some(cursor("i80", 0, false)),
        view: Some("conversation".into()),
        ..Default::default()
    };
    let page = load_thread_history_page(&db, "t", 42, &query)?;
    assert_eq!(page["items"][0]["sourceItemId"], "i5");
    assert_eq!(page["items"][74]["sourceItemId"], "i79");
    let mut next = query.clone();
    next.cursor = Some(page["nextCursor"].as_str().ok_or("cursor")?.into());
    for anchor in [
        next.cursor.clone(),
        Some(cursor("gone", 4, false)),
        Some(cursor("i4", 99, true)),
    ] {
        next.cursor = anchor;
        let older = load_thread_history_page(&db, "t", 43, &next)?;
        assert_eq!(older["items"].as_array().ok_or("items")?.len(), 3);
        assert_eq!(older["items"][1]["sourceItemId"], "i82");
        assert_eq!(older["items"][1]["position"], 2);
        assert_eq!(older["items"][2]["sourceItemId"], "i4");
        assert_eq!(older["hasMoreHistory"], false);
        assert!(older["nextCursor"].is_null());
    }
    let through = HistoryQuery {
        through_entry_id: Some("i82".into()),
        ..query
    };
    let jump = load_thread_history_page(&db, "t", 42, &through)?;
    assert_eq!(jump["items"][0]["sourceItemId"], "i82");
    assert_eq!(jump["hasMoreHistory"], true);
    assert!(matches!(
        load_thread_history_page(&db, "absent", 0, &HistoryQuery::default()),
        Err(GatewayError::NotFound { .. })
    ));
    Ok(())
}

#[test]
fn interrupt_source_survives_snapshot_and_older_conversation_page() -> TestResult {
    let (_fixture, db) = history(78, 4)?;
    db.submit_write(|tx| {
        tx.execute_batch(
            "INSERT INTO orchestration_v2_projection_runs
                (run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
             VALUES ('r','t',1,'codex','interrupted','1',
                 json_object('id','r','ordinal',1,'status','interrupted'));
             UPDATE orchestration_v2_projection_turn_items
             SET type='run_interrupt_result', run_id='r', payload_json=json_object(
                 'id',turn_item_id,'threadId','t','runId','r','type','run_interrupt_result',
                 'ordinal',ordinal,'status','completed','message','') WHERE ordinal<=3;
             UPDATE orchestration_v2_projection_turn_items SET payload_json=json_set(
                 payload_json,'$.interruptSource',CASE ordinal
                     WHEN 1 THEN 'parent_cancel' ELSE 'budget_guard' END)
             WHERE ordinal<=2;",
        )?;
        Ok(())
    })?;
    let (_, full) =
        coop_server_gateway::projection_sql_thread::load_thread_projection(&db, "t", 42)?;
    let mut query = HistoryQuery {
        view: Some("conversation".into()),
        defer_work: true,
        ..Default::default()
    };
    let page = load_thread_history_page(&db, "t", 42, &query)?;
    query.cursor = Some(page["nextCursor"].as_str().ok_or("cursor")?.into());
    query.compact_ids = true;
    let mut older = load_thread_history_page(&db, "t", 42, &query)?;
    coop_contracts::decode_with_id_table(&mut older, None)?;
    let rows = older["items"].as_array().ok_or("older items")?;
    assert_eq!(rows.len(), 3);
    let snapshot = full["visibleTurnItems"].as_array().ok_or("snapshot")?;
    assert_eq!(rows.as_slice(), &snapshot[..3]);
    assert_eq!(rows[0]["item"]["interruptSource"], "parent_cancel");
    assert_eq!(rows[0]["item"]["message"], "");
    assert_eq!(rows[1]["item"]["interruptSource"], "budget_guard");
    assert!(rows[2]["item"].get("interruptSource").is_none());
    Ok(())
}

#[test]
fn hidden_rows_fork_marker_and_page_subagents_match_projection() -> TestResult {
    let (_fixture, db) = history(8, 16)?;
    db.submit_write(|tx| {
        tx.execute_batch(r#"INSERT INTO orchestration_v2_projection_runs
            (run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
            VALUES ('r','t',1,'codex','completed','1','{"id":"r","ordinal":1,"status":"completed"}'),
            ('q','t',2,'codex','queued','1','{"id":"q","ordinal":2,"status":"queued"}'),
            ('b','t',3,'codex','rolled_back','1','{"id":"b","ordinal":3,"status":"rolled_back"}');
            UPDATE orchestration_v2_projection_turn_items SET run_id='r',payload_json=json_set(payload_json,'$.runId','r');
            UPDATE orchestration_v2_projection_turn_items SET run_id='q',type='user_message',
                payload_json=json_set(payload_json,'$.runId','q','$.type','user_message','$.inputIntent','queued_turn') WHERE ordinal=2;
            UPDATE orchestration_v2_projection_turn_items SET run_id='b',payload_json=json_set(payload_json,'$.runId','b') WHERE ordinal=4;
            INSERT INTO orchestration_v2_projection_run_attempts
            (attempt_id,thread_id,run_id,attempt_ordinal,root_node_id,provider,provider_thread_id,status,payload_json)
            VALUES ('a','t','r',1,'node','codex','pt','superseded','{"runId":"r","rootNodeId":"node","status":"superseded"}');
            UPDATE orchestration_v2_projection_turn_items SET node_id='node',type='run_interrupt_result',
                payload_json=json_set(payload_json,'$.nodeId','node','$.type','run_interrupt_result') WHERE ordinal=6;
            INSERT INTO orchestration_v2_projection_threads
            (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,updated_at,payload_json)
            VALUES ('child','p','fork','codex','default','default','2','3','{"forkedFrom":{"type":"run","threadId":"t","runId":"r"}}');
            INSERT INTO orchestration_v2_projection_subagents
            (subagent_id,thread_id,parent_node_id,provider,origin,status,updated_at,payload_json)
            VALUES ('s','t','n','codex','native','completed','1','{"id":"s"}'),
                   ('other','t','n','codex','native','completed','1','{"id":"other"}');
            UPDATE orchestration_v2_projection_turn_items SET payload_json=json_set(payload_json,'$.subagentId','s') WHERE ordinal=7;"#)?;
        Ok(())
    })?;
    for id in ["t", "child"] {
        let (_, full) =
            coop_server_gateway::projection_sql_thread::load_thread_projection(&db, id, 0)?;
        let page = load_thread_history_page(&db, id, 0, &HistoryQuery::default())?;
        assert_eq!(page["items"], full["visibleTurnItems"]);
        assert_eq!(
            page["subagents"],
            if id == "t" {
                json!([{"id":"s"}])
            } else {
                json!([])
            }
        );
    }
    let page = load_thread_history_page(
        &db,
        "child",
        0,
        &HistoryQuery {
            cursor: Some(cursor("i7", 0, false)),
            ..Default::default()
        },
    )?;
    assert_eq!(page["items"].as_array().ok_or("items")?.len(), 3);
    Ok(())
}

#[test]
fn byte_budget_admits_one_oversized_item_and_resume_works() -> TestResult {
    let (_fixture, db) = history(2, 1_048_576)?;
    let page = load_thread_history_page(&db, "t", 0, &HistoryQuery::default())?;
    assert_eq!(page["items"][0]["sourceItemId"], "i2");
    let query = HistoryQuery {
        cursor: Some(page["nextCursor"].as_str().ok_or("cursor")?.into()),
        compact_ids: true,
        ..Default::default()
    };
    let mut older = load_thread_history_page(&db, "t", 0, &query)?;
    coop_contracts::decode_with_id_table(&mut older, None)?;
    assert_eq!(older["items"][0]["sourceItemId"], "i1");
    assert_eq!(older["hasMoreHistory"], false);
    Ok(())
}

#[test]
fn snapshot_and_history_share_turn_boundaries_and_resume_across_ties() -> TestResult {
    use coop_server_gateway::projection_sql_history::{BoundedQuery, load_bounded_thread_snapshot};
    let (_fixture, db) = history(12, 4)?;
    db.submit_write(|tx| {
        tx.execute_batch(
            "UPDATE orchestration_v2_projection_turn_items
            SET type='user_message',payload_json=json_set(payload_json,'$.type','user_message','$.inputIntent','turn_start');
            UPDATE orchestration_v2_projection_turn_items
            SET ordinal=2, payload_json=json_set(payload_json,'$.ordinal',2) WHERE ordinal=3;",
        )?;
        Ok(())
    })?;
    let snapshot = load_bounded_thread_snapshot(&db, "t", 8, &BoundedQuery::default())?;
    let page = load_thread_history_page(&db, "t", 8, &HistoryQuery::default())?;
    assert_eq!(snapshot["projection"]["visibleTurnItems"], page["items"]);
    assert_eq!(
        snapshot["projection"]["turnItems"]
            .as_array()
            .ok_or("items")?
            .len(),
        10
    );
    assert_eq!(snapshot["latestLocalTurnOrdinal"], 12);
    assert_eq!(snapshot["historyCursor"], page["nextCursor"]);
    assert_eq!(page["items"][0]["sourceItemId"], "i3");
    for (anchor, expected) in [
        (page["nextCursor"].as_str().ok_or("cursor")?.to_owned(), 2),
        (cursor("i3", 0, true), 3),
    ] {
        let prev = load_thread_history_page(
            &db,
            "t",
            8,
            &HistoryQuery {
                cursor: Some(anchor),
                ..Default::default()
            },
        )?;
        assert_eq!(prev["items"].as_array().ok_or("items")?.len(), expected);
    }
    let invalid = HistoryQuery {
        cursor: Some("!!!".into()),
        ..Default::default()
    };
    assert!(matches!(
        load_thread_history_page(&db, "absent", 0, &invalid),
        Err(GatewayError::BadRequest { .. })
    ));
    db.submit_write(|tx| {
        tx.execute(
            "UPDATE orchestration_v2_projection_threads SET deleted_at='3' WHERE thread_id='t'",
            [],
        )?;
        Ok(())
    })?;
    assert!(matches!(
        load_thread_history_page(&db, "t", 0, &HistoryQuery::default()),
        Err(GatewayError::NotFound { .. })
    ));
    Ok(())
}

#[test]
fn a_user_turn_outside_the_window_still_sets_the_item_limit() -> TestResult {
    let (_fixture, db) = history(504, 8)?;
    db.submit_write(|tx| {
        tx.execute("UPDATE orchestration_v2_projection_turn_items SET payload_json=x'ff' WHERE ordinal=2", [])?;
        Ok(())
    })?;
    let snapshot = coop_server_gateway::projection_sql_history::load_bounded_thread_snapshot(&db, "t", 8, &Default::default())?;
    assert_eq!(snapshot["projection"]["turnItems"][0]["id"], "i430");
    db.submit_write(|tx|{
        tx.execute("UPDATE orchestration_v2_projection_turn_items SET payload_json=json_object('id','i2','threadId','t','ordinal',2,'type','assistant_message') WHERE ordinal=2", [])?;
        tx.execute("UPDATE orchestration_v2_projection_turn_items
            SET type='user_message',payload_json=json_set(payload_json,'$.type','user_message') WHERE ordinal=1",[])?;
        Ok(())
    })?;
    for view in [None, Some(String::from("conversation"))] {
        let page = load_thread_history_page(
            &db,
            "t",
            8,
            &HistoryQuery {
                view,
                ..Default::default()
            },
        )?;
        assert_eq!(page["items"].as_array().ok_or("items")?.len(), 75);
        assert_eq!(page["items"][0]["sourceItemId"], "i430");
        assert_eq!(page["hasMoreHistory"], true);
    }
    let jump = load_thread_history_page(
        &db,
        "t",
        8,
        &HistoryQuery {
            through_entry_id: Some("i1".into()),
            ..Default::default()
        },
    )?;
    assert_eq!(jump["items"].as_array().ok_or("items")?.len(), 504);
    assert_eq!(jump["hasMoreHistory"], false);
    Ok(())
}

#[test]
fn settled_telemetry_survives_history_window_and_excludes_live_turns() -> TestResult {
    let (_fixture, db) = history(8, 16)?;
    db.submit_write(|tx| {
        tx.execute_batch(r#"INSERT INTO orchestration_v2_projection_provider_turns
          (provider_turn_id, thread_id, provider_thread_id, node_id, ordinal, status, payload_json)
          VALUES ('pt1','t','th','n',1,'completed',
            '{"id":"pt1","tokenUsage":{"inputTokens":800},"turnTokenUsage":{"inputTokens":52,"cachedInputTokens":40,"outputTokens":9,"outputDurationMs":45}}'),
          ('pt2','t','th','n',2,'running','{"id":"pt2","tokenUsage":{"inputTokens":999}}');
          UPDATE orchestration_v2_projection_turn_items SET type='tool_call', provider_turn_id=CASE WHEN ordinal=1 THEN 'pt1' ELSE 'pt2' END;"#)?;
        Ok(())
    })?;
    let (_, projection) = coop_server_gateway::projection_sql_thread::load_thread_projection(&db, "t", 0)?;
    let usage = &projection["telemetry"];
    assert_eq!(usage["turnCount"], 1);
    assert_eq!(usage["stepCount"], 1);
    assert_eq!(usage["totalInputTokens"], 52);
    assert_eq!(usage["totalCachedInputTokens"], 40);
    assert_eq!(usage["totalOutputTokens"], 9);
    // Keep the nine tokens for billing, but 45 ms is too short to measure throughput.
    assert_eq!(usage["totalOutputDurationMs"], 0);
    assert_eq!(usage["timedOutputTokens"], 0);
    Ok(())
}
