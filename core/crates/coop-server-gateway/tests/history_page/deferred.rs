use super::{
    Fixture, HistoryQuery, SqliteKernel, TestResult, history, json, load_thread_history_page,
};
use coop_orchestrator::decode_thread_history_cursor;
use coop_server_gateway::projection_sql_history::{BoundedQuery, load_bounded_thread_snapshot};
use serde_json::Value;

fn work(count: usize) -> TestResult<(Fixture, SqliteKernel)> {
    let fixture = history(count, 0)?;
    fixture.1.submit_write(|tx| {
        tx.execute_batch(r#"
            INSERT INTO orchestration_v2_projection_runs
                (run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
                VALUES ('r','t',1,'codex','completed','1','{"id":"r","status":"completed","ordinal":1}');
            UPDATE orchestration_v2_projection_turn_items
                SET run_id='r', node_id='root', type='command_execution',
                    payload_json=json_set(payload_json,'$.type','command_execution','$.status','completed',
                        '$.nodeId','root','$.runId','r');
        "#)?;
        Ok(())
    })?;
    Ok(fixture)
}

fn deferred() -> HistoryQuery {
    HistoryQuery {
        defer_work: true,
        ..Default::default()
    }
}

fn items(page: &Value) -> TestResult<&Vec<Value>> {
    page["items"]
        .as_array()
        .ok_or_else(|| "missing items".into())
}

fn expand(db: &SqliteKernel, thread: &str, anchor: &Value, expected: &[usize]) -> TestResult {
    let mut query = HistoryQuery {
        view: Some("work".into()),
        cursor: Some(
            anchor["item"]["deferredWork"]["cursor"]
                .as_str()
                .ok_or("cursor")?
                .into(),
        ),
        through_entry_id: Some(anchor["sourceItemId"].as_str().ok_or("anchor")?.into()),
        ..deferred()
    };
    let mut end = decode_thread_history_cursor(query.cursor.as_deref().ok_or("cursor")?)?.p + 1;
    for (index, &length) in expected.iter().enumerate() {
        let page = load_thread_history_page(db, thread, 43, &query)?;
        let rows = items(&page)?;
        assert_eq!(rows.len(), length);
        assert!(serde_json::to_vec(rows)?.len() <= 1_048_576);
        end -= length;
        for (offset, row) in rows.iter().enumerate() {
            assert_eq!(row["position"], end + offset);
            assert_eq!(row["sourceItemId"], format!("i{}", end + offset + 1));
            assert!(row["item"].get("deferredWork").is_none());
            assert_eq!(row["visibility"], anchor["visibility"]);
        }
        query.cursor = page["nextCursor"].as_str().map(String::from);
        if index + 1 == expected.len() {
            assert_eq!(page["hasMoreHistory"], false);
            assert_eq!(page.get("nextCursor"), Some(&Value::Null));
            assert_eq!(rows[0]["sourceItemId"], anchor["sourceItemId"]);
        } else {
            assert_eq!(page["hasMoreHistory"], true);
            let cursor =
                decode_thread_history_cursor(query.cursor.as_deref().ok_or("next cursor")?)?;
            assert_eq!(cursor.inclusive, Some(false));
            assert_eq!(cursor.p, end);
            assert_eq!(cursor.seq, 43);
            assert_eq!(rows[0]["sourceItemId"], cursor.si);
        }
    }
    Ok(())
}

#[test]
fn snapshot_and_history_fold_before_budget_and_work_stops_at_anchor() -> TestResult {
    let (_fixture, db) = work(229)?;
    db.submit_write(|tx| {
        tx.execute_batch("UPDATE orchestration_v2_projection_turn_items
            SET type='assistant_message',payload_json=json_set(payload_json,'$.type','assistant_message')
            WHERE ordinal IN (1,2,229)")?;
        Ok(())
    })?;
    let page = load_thread_history_page(&db, "t", 42, &deferred())?;
    let snapshot = load_bounded_thread_snapshot(
        &db,
        "t",
        42,
        &BoundedQuery {
            defer_work: true,
            compact_turn_items: true,
            ..Default::default()
        },
    )?;
    assert_eq!(snapshot["projection"]["visibleTurnItems"], page["items"]);
    assert_eq!(snapshot["projection"]["turnItems"], json!([]));
    assert_eq!(snapshot["turnItemsOmitLocalVisible"], true);
    assert_eq!(snapshot["latestLocalTurnOrdinal"], 229);
    assert_eq!(page["hasMoreHistory"], false);
    assert_eq!(items(&page)?.len(), 4);
    let anchor = &page["items"][2];
    assert_eq!(anchor["sourceItemId"], "i3");
    let group = &anchor["item"]["deferredWork"];
    assert_eq!(group["itemCount"], 226);
    assert_eq!(group["lastOrdinal"], 228);
    let cursor = decode_thread_history_cursor(group["cursor"].as_str().ok_or("work cursor")?)?;
    assert_eq!(cursor.inclusive, Some(true));
    assert_eq!(cursor.seq, 42);
    assert_eq!(cursor.st, "t");
    assert_eq!(cursor.si, "i228");
    assert_eq!(cursor.p, 227);
    expand(&db, "t", anchor, &[75, 75, 75, 1])?;
    let plain = load_thread_history_page(&db, "t", 42, &HistoryQuery::default())?;
    assert_eq!(items(&plain)?.len(), 75);
    assert_eq!(plain["items"][0]["sourceItemId"], "i155");
    Ok(())
}

#[test]
fn work_bytes_limit_resumes_inside_the_final_page() -> TestResult {
    let (_fixture, db) = work(180)?;
    db.submit_write(|tx| {
        tx.execute("UPDATE orchestration_v2_projection_turn_items SET payload_json=json_set(payload_json,'$.text',?1)
            WHERE ordinal IN (1,2)", ["x".repeat(600_000)])?;
        Ok(())
    })?;
    let page = load_thread_history_page(&db, "t", 42, &deferred())?;
    assert_eq!(items(&page)?.len(), 1);
    expand(&db, "t", &page["items"][0], &[75, 75, 29, 1])?;
    Ok(())
}

#[test]
fn threshold_and_interactions_split_contiguous_groups() -> TestResult {
    let (_fixture, db) = work(150)?;
    let page = load_thread_history_page(&db, "t", 0, &deferred())?;
    assert_eq!(items(&page)?.len(), 75);
    assert_eq!(page["items"][0]["sourceItemId"], "i76");
    let (_fixture, db) = work(307)?;
    db.submit_write(|tx| {
        for (i, kind) in ["plan","todo_list","approval_request","user_input_request"].iter().enumerate() {
            tx.execute("UPDATE orchestration_v2_projection_turn_items SET type=?1,
                payload_json=json_set(payload_json,'$.type',?1) WHERE ordinal=?2", (kind,152+i))?;
        }
        tx.execute("UPDATE orchestration_v2_projection_turn_items SET inline_work_output=1 WHERE ordinal=156", [])?;
        Ok(())
    })?;
    let page = load_thread_history_page(&db, "t", 0, &deferred())?;
    assert_eq!(items(&page)?.len(), 7);
    assert_eq!(page["items"][0]["item"]["deferredWork"]["itemCount"], 151);
    assert_eq!(page["items"][6]["item"]["deferredWork"]["itemCount"], 151);
    for i in 1..=5 {
        assert_eq!(page["items"][i]["sourceItemId"], format!("i{}", 151 + i));
        assert!(page["items"][i]["item"].get("deferredWork").is_none());
    }
    Ok(())
}

#[test]
fn authoritative_attempt_status_and_run_blockers_override_stale_payloads() -> TestResult {
    let (_fixture, db) = work(152)?;
    db.submit_write(|tx| {
        tx.execute_batch("INSERT INTO orchestration_v2_projection_run_attempts
            (attempt_id,thread_id,run_id,attempt_ordinal,root_node_id,provider,provider_thread_id,status,payload_json)
            VALUES ('a','t','r',1,'root','codex','pt','completed','{}');
            UPDATE orchestration_v2_projection_turn_items SET payload_json=json_set(payload_json,
                '$.runStatus','completed','$.attemptStatus','completed')")?;
        Ok(())
    })?;
    for (run, attempt, expected) in [
        ("running", "completed", 75),
        ("waiting", "completed", 75),
        ("failed", "completed", 75),
        ("interrupted", "completed", 75),
        ("blocked", "completed", 75),
        ("completed", "running", 75),
        ("completed", "waiting", 75),
        ("completed", "failed", 75),
        ("completed", "interrupted", 75),
        ("completed", "blocked", 75),
        ("completed", "completed", 1),
        ("running", "superseded", 1),
    ] {
        db.submit_write(move |tx| {
            tx.execute(
                "UPDATE orchestration_v2_projection_runs SET status=?1",
                [run],
            )?;
            tx.execute(
                "UPDATE orchestration_v2_projection_run_attempts SET status=?1",
                [attempt],
            )?;
            Ok(())
        })?;
        let page = load_thread_history_page(&db, "t", 0, &deferred())?;
        assert_eq!(items(&page)?.len(), expected, "{run}/{attempt}");
    }
    db.submit_write(|tx| {
        tx.execute_batch(
            "UPDATE orchestration_v2_projection_runs SET status='completed';
            UPDATE orchestration_v2_projection_turn_items SET type='run_interrupt_request',
            payload_json=json_set(payload_json,'$.type','run_interrupt_request') WHERE ordinal=1",
        )?;
        Ok(())
    })?;
    let blocked = load_thread_history_page(&db, "t", 0, &deferred())?;
    assert_eq!(items(&blocked)?.len(), 75);
    Ok(())
}

#[test]
fn separate_attempts_and_runs_remain_distinct_in_a_fork() -> TestResult {
    let (_fixture, db) = work(453)?;
    db.submit_write(|tx| {
        tx.execute_batch(r#"
            INSERT INTO orchestration_v2_projection_runs
                (run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
                VALUES ('s','t',2,'codex','completed','1','{"id":"s","status":"completed","ordinal":2}');
            INSERT INTO orchestration_v2_projection_run_attempts
                (attempt_id,thread_id,run_id,attempt_ordinal,root_node_id,provider,provider_thread_id,status,payload_json)
                VALUES ('a','t','r',1,'root','codex','pt','superseded','{}'),
                       ('b','t','r',2,'other','codex','pt','completed','{}');
            INSERT INTO orchestration_v2_projection_nodes
                (node_id,thread_id,run_id,root_node_id,kind,status,payload_json)
                VALUES ('child-node','t','r','other','tool_call','completed','{}');
            UPDATE orchestration_v2_projection_turn_items SET node_id='child-node',
                payload_json=json_set(payload_json,'$.nodeId','child-node') WHERE ordinal BETWEEN 152 AND 302;
            UPDATE orchestration_v2_projection_turn_items SET run_id='s',
                payload_json=json_set(payload_json,'$.runId','s') WHERE ordinal>302;
            INSERT INTO orchestration_v2_projection_threads
                (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,updated_at,payload_json)
                VALUES ('fork','p','fork','codex','default','default','2','3','{"forkedFrom":{"type":"run","threadId":"t","runId":"s"}}');
        "#)?;
        Ok(())
    })?;
    let page = load_thread_history_page(&db, "fork", 42, &deferred())?;
    assert_eq!(items(&page)?.len(), 4);
    assert_eq!(page["items"][3]["visibility"], "synthetic");
    for index in 0..3 {
        let anchor = &page["items"][index];
        assert_eq!(anchor["visibility"], "inherited");
        assert_eq!(anchor["position"], index * 151);
        assert_eq!(anchor["item"]["deferredWork"]["itemCount"], 151);
        expand(&db, "fork", anchor, &[75, 75, 1])?;
    }
    Ok(())
}

#[test]
fn older_page_folds_before_the_budget_and_resumes_at_the_first_raw_key() -> TestResult {
    let (_fixture, db) = work(306)?;
    db.submit_write(|tx| {
        tx.execute_batch(
            "UPDATE orchestration_v2_projection_turn_items SET type='assistant_message',
            payload_json=json_set(payload_json,'$.type','assistant_message')
            WHERE ordinal<=80 OR ordinal>231",
        )?;
        Ok(())
    })?;
    let mut query = deferred();
    let newest = load_thread_history_page(&db, "t", 42, &query)?;
    assert_eq!(newest["items"][0]["sourceItemId"], "i232");
    query.cursor = Some(newest["nextCursor"].as_str().ok_or("cursor")?.into());
    let older = load_thread_history_page(&db, "t", 42, &query)?;
    assert_eq!(items(&older)?.len(), 75);
    assert_eq!(older["items"][74]["item"]["deferredWork"]["itemCount"], 151);
    assert_eq!(older["items"][0]["sourceItemId"], "i7");
    query.cursor = Some(older["nextCursor"].as_str().ok_or("cursor")?.into());
    let oldest = load_thread_history_page(&db, "t", 42, &query)?;
    assert_eq!(items(&oldest)?.len(), 6);
    assert_eq!(oldest["hasMoreHistory"], false);
    Ok(())
}

#[test]
fn persistent_work_and_blocks_outside_the_page_remain_visible() -> TestResult {
    let (_fixture, db) = work(303)?;
    db.submit_write(|tx| {
        tx.execute_batch("UPDATE orchestration_v2_projection_turn_items
            SET payload_json=json_set(payload_json,'$.persistentOutput',json('true')) WHERE ordinal=152")?;
        Ok(())
    })?;
    let page = load_thread_history_page(&db, "t", 0, &deferred())?;
    assert_eq!(items(&page)?.len(), 3);
    assert_eq!(page["items"][1]["sourceItemId"], "i152");
    assert_eq!(page["items"][1]["item"]["persistentOutput"], true);
    db.submit_write(|tx| {
        tx.execute_batch(
            "UPDATE orchestration_v2_projection_turn_items
            SET payload_json=json_set(payload_json,'$.blocked',json('true')) WHERE ordinal=1",
        )?;
        Ok(())
    })?;
    let page = load_thread_history_page(&db, "t", 0, &deferred())?;
    assert_eq!(items(&page)?.len(), 75);
    assert_eq!(page["items"][0]["sourceItemId"], "i229");
    Ok(())
}

#[test]
fn steers_and_legacy_messages_do_not_spend_user_turns() -> TestResult {
    let (_fixture, db) = history(23, 0)?;
    db.submit_write(|tx| {
        tx.execute_batch("UPDATE orchestration_v2_projection_turn_items SET type='user_message',
            payload_json=json_set(payload_json,'$.type','user_message','$.inputIntent',
                CASE ordinal%4 WHEN 0 THEN 'queued_turn' WHEN 1 THEN 'turn_start' WHEN 2 THEN 'steer' ELSE NULL END)")?;
        Ok(())
    })?;
    let page = load_thread_history_page(&db, "t", 0, &deferred())?;
    assert_eq!(items(&page)?.len(), 22);
    assert_eq!(page["items"][0]["sourceItemId"], "i2");
    assert_eq!(page["hasMoreHistory"], true);
    Ok(())
}
