use super::*;
use std::{fs, path::PathBuf};

type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const FIND: &str = "orchestration.searchThread";
const STREAM: &str = "orchestration.searchThreadStream";

struct Directory(PathBuf);

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture() -> TestResult<(Directory, Arc<SqliteKernel>)> {
    let dir = Directory(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../target/tmp")
            .join(format!("find-{}", crate::random_hex(12))),
    );
    fs::create_dir_all(&dir.0)?;
    let db = SqliteKernel::open(&dir.0.join("test.sqlite"))?;
    db.submit_write(|tx| {
        tx.execute_batch(r#"
          INSERT INTO projection_projects(project_id,title,workspace_root,scripts_json,created_at,updated_at)
            VALUES ('p','test','/repo','[]','now','now');
          INSERT INTO orchestration_v2_projection_threads
            (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,updated_at,payload_json)
            VALUES ('t','p','test','codex','full-access','default','2026-01-01','now','{}'),
                   ('other','p','test','codex','full-access','default','2026-01-02','now','{}');
          INSERT INTO orchestration_events
            (sequence,event_id,aggregate_kind,stream_id,stream_version,event_type,occurred_at,actor_kind,payload_json,metadata_json,application_event_version)
            VALUES (12,'e','thread','t',1,'created','now','user','{}','{}',2),
                   (19,'f','thread','other',1,'created','now','user','{}','{}',2),
                   (25,'g','thread','t',2,'created','now','user','{}','{}',1);
          INSERT INTO orchestration_v2_projection_runs
            (run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
            VALUES ('r','t',1,'codex','completed','now','{}'),
                   ('q','t',2,'codex','queued','now','{}'),
                   ('old','t',3,'codex','rolled_back','now','{}');
        "#)?;
        for (ordinal,item) in [
            (2,json!({"id":"a","type":"assistant_message","messageId":"reply","runId":"r","text":"Check the build, CHECK THE BUILD","streaming":false})),
            (1,json!({"id":"u","type":"user_message","messageId":"user","runId":"r","text":"Check **the build**"})),
            (3,json!({"id":"plan","type":"proposed_plan","runId":null,"markdown":"# Check the build\n## Summary\n[docs](https://hidden.example)"})),
            (4,json!({"id":"z","type":"user_message","messageId":"pending","runId":"q","text":"check the build","inputIntent":"queued_turn"})),
            (5,json!({"id":"b","type":"assistant_message","messageId":"gone","runId":"old","text":"check the build","streaming":false})),
        ] {
            tx.execute("INSERT INTO orchestration_v2_projection_turn_items
                (turn_item_id,thread_id,run_id,ordinal,type,status,updated_at,payload_json)
                VALUES (?1,'t',?2,?3,?4,'completed','now',?5)",
                rusqlite::params![item["id"].as_str(),item["runId"].as_str(),ordinal,item["type"].as_str(),item.to_string()])?;
        }
        Ok(())
    })?;
    Ok((dir, Arc::new(db)))
}

async fn find(db: &Arc<SqliteKernel>, args: Value) -> TestResult<Value> {
    let WsRpcOutcome::Unary(value) = dispatch(FIND, args, db.clone()).await? else {
        return Err("expected unary result".into());
    };
    Ok(value)
}

#[tokio::test]
async fn selects_visible_text_and_wraps_from_anchor() -> TestResult {
    let (_dir, db) = fixture()?;
    let result = find(&db,json!({"threadId":"t","query":" check the build ","start":{"entryId":"user","occurrence":0},"offset":-1})).await?;
    assert_eq!(
        result,
        json!({"snapshotSequence":12,"activeIndex":3,"totalMatches":4,
        "match":{"entryId":"plan","runId":null,"occurrence":0},
        "navigation":[{"entryId":"user","runId":"r","startIndex":0,"count":1},
                      {"entryId":"reply","runId":"r","startIndex":1,"count":2},
                      {"entryId":"plan","runId":null,"startIndex":3,"count":1}]})
    );
    for query in ["hidden.example", "Summary"] {
        let empty = find(&db, json!({"threadId":"t","query":query})).await?;
        assert_eq!(
            empty,
            json!({"snapshotSequence":12,"totalMatches":0,"activeIndex":0,"match":null,"navigation":[]})
        );
    }
    Ok(())
}

#[tokio::test]
async fn stream_keeps_first_and_final_on_one_snapshot() -> TestResult {
    let (_dir, db) = fixture()?;
    let input = json!({"threadId":"t","query":"check","start":{"entryId":"reply","occurrence":1}});
    let WsRpcOutcome::LiveStream {
        mut rx,
        initial_chunks,
        is_terminal,
    } = dispatch(STREAM, input.clone(), db.clone()).await?
    else {
        return Err("expected live stream".into());
    };
    assert!(!is_terminal && initial_chunks.is_empty());
    assert_eq!(rx.max_capacity(), 1);
    let first = rx.recv().await.ok_or("missing preview")?;
    assert_eq!(
        first,
        json!({"complete":false,"snapshotSequence":12,"totalMatches":1,"activeIndex":0,
        "match":{"entryId":"reply","runId":"r","occurrence":1}})
    );
    db.submit_write(|tx| {
        tx.execute(
            "DELETE FROM orchestration_v2_projection_turn_items WHERE turn_item_id='a'",
            [],
        )?;
        Ok(())
    })?;
    let last = rx.recv().await.ok_or("missing final")?;
    assert_eq!(last["totalMatches"], 4);
    assert_eq!(last["activeIndex"], 2);
    assert_eq!(last["match"], first["match"]);
    assert_eq!(last["snapshotSequence"], 12);
    assert!(rx.recv().await.is_none());
    assert_eq!(find(&db, input).await?["totalMatches"], 2);
    Ok(())
}

#[tokio::test]
async fn fails_closed_for_invalid_input_deleted_thread_and_unsupported_rendering() -> TestResult {
    let (_dir, db) = fixture()?;
    for args in [
        json!({"threadId":"t","query":" "}),
        json!({"threadId":"t","query":"x","index":-1}),
        json!({"threadId":"t","query":"x","theme":null}),
        json!({"threadId":"t","query":"x","skills":[{}]}),
    ] {
        assert!(matches!(
            dispatch(STREAM, args, db.clone()).await,
            Err(GatewayError::BadRequest { .. })
        ));
    }
    db.submit_write(|tx| {
        tx.execute("UPDATE orchestration_v2_projection_turn_items SET payload_json=json_set(payload_json,'$.text','<picture><img src=\"x\"></picture>') WHERE turn_item_id='a'",[])?;
        tx.execute("UPDATE orchestration_v2_projection_threads SET deleted_at='now' WHERE thread_id='other'",[])?;
        Ok(())
    })?;
    assert!(matches!(
        dispatch(STREAM, json!({"threadId":"t","query":"x"}), db.clone()).await,
        Err(GatewayError::ServiceUnavailable { .. })
    ));
    assert!(matches!(
        dispatch(FIND, json!({"threadId":"other","query":"x"}), db).await,
        Err(GatewayError::NotFound { .. })
    ));
    Ok(())
}

#[tokio::test]
async fn inherits_through_fork_and_uses_ancestor_revision_after_rollback() -> TestResult {
    let (_dir, db) = fixture()?;
    db.submit_write(|tx|{
        tx.execute_batch(r#"
            UPDATE orchestration_v2_projection_threads
            SET payload_json='{"forkedFrom":{"type":"run","threadId":"t","runId":"r"}}'
            WHERE thread_id='other';
            UPDATE orchestration_v2_projection_runs SET status='rolled_back',completed_at='2026-01-03' WHERE run_id='r';
            UPDATE orchestration_events SET sequence=29 WHERE sequence=12;
        "#)?;
        Ok(())
    })?;
    let request = json!({"threadId":"other","query":"check","index":999,"offset":-1});
    let inherited = find(&db, request.clone()).await?;
    assert_eq!(inherited["snapshotSequence"], 29);
    assert_eq!(inherited["totalMatches"], 3);
    assert_eq!(inherited["activeIndex"], 2);
    assert_eq!(inherited["match"]["entryId"], "reply");
    db.submit_write(|tx|{
        tx.execute("UPDATE orchestration_v2_projection_runs SET completed_at='2026-01-01' WHERE run_id='r'",[])?;
        Ok(())
    })?;
    assert_eq!(find(&db, request).await?["totalMatches"], 0);
    Ok(())
}

#[tokio::test]
async fn bounds_navigation_and_suppresses_preview_for_explicit_selection() -> TestResult {
    let (_dir, db) = fixture()?;
    db.submit_write(|tx| {
        tx.execute_batch(
            r#"
            WITH RECURSIVE numbers(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM numbers WHERE n<22)
            INSERT INTO orchestration_v2_projection_turn_items
                (turn_item_id,thread_id,run_id,ordinal,type,status,updated_at,payload_json)
                SELECT 'x'||n,'other',NULL,n,'user_message','completed','now',
                    json_object('id','x'||n,'type','user_message','messageId','msg'||n,
                                'runId',NULL,'text','aaa')
                FROM numbers;
        "#,
        )?;
        Ok(())
    })?;
    let WsRpcOutcome::LiveStream { mut rx, .. } = dispatch(
        STREAM,
        json!({"threadId":"other","query":"aa","index":0}),
        db,
    )
    .await?
    else {
        return Err("expected live stream".into());
    };
    let result = rx.recv().await.ok_or("missing final")?;
    assert_eq!(result["totalMatches"], 22);
    let entries = result["navigation"]
        .as_array()
        .ok_or("missing navigation")?;
    assert_eq!(entries.len(), 17);
    assert_eq!(entries[0]["startIndex"], 14);
    assert_eq!(entries[8]["entryId"], "msg1");
    assert!(rx.recv().await.is_none());
    Ok(())
}

#[tokio::test]
async fn receiver_drop_stops_scan_and_releases_reserved_capacity() -> TestResult {
    let (_dir, db) = fixture()?;
    let input = Input::parse(&json!({"threadId":"t","query":"check"}))?;
    let mut scan = snapshot::load(&db, input, &CancellationToken::new())?;
    let (tx, rx) = mpsc::channel(1);
    drop(rx);
    assert!(scan.preview(&tx).is_none());
    assert!(!scan.entries.is_empty(), "fixture must provide searchable items");
    assert!(scan.entries.iter().all(|e| e.count.is_none()));
    assert!(scan.finish(|| tx.is_closed()).is_none());
    Ok(())
}

#[test]
fn matches_displayed_labels_inline_code_and_unicode() -> TestResult {
    let skills = HashMap::from([("test-coop-app".to_string(), "Coop App Testing".to_string())]);
    let segments = render::segments(
        "assistant_message",
        "Use $test-coop-app now\n\nSee [label](src/main.ts#L3C2) and \x60/tmp/example.rs:42\x60",
        &skills,
    )?;
    assert_eq!(
        segments,
        [
            "Use Coop App Testing now",
            "See label main.ts · L3:C2 and example.rs · L42"
        ]
    );
    assert_eq!(fold("İt’s ΟΣ"), "it's οσ");
    Ok(())
}

#[tokio::test]
async fn folds_answers_and_hides_empty_replies_only_for_valid_embeds() -> TestResult {
    let (_dir, db) = fixture()?;
    db.submit_write(|tx| {
        tx.execute_batch(r#"
            UPDATE orchestration_v2_projection_turn_items SET payload_json=
                json_set(payload_json,'$.messageId','async-answer:req') WHERE turn_item_id='u';
            UPDATE orchestration_v2_projection_turn_items SET payload_json=
                json_set(payload_json,'$.text','') WHERE turn_item_id='a';
            INSERT INTO orchestration_v2_projection_turn_items
                (turn_item_id,thread_id,run_id,ordinal,type,status,updated_at,payload_json) VALUES
                ('ask','t','r',6,'user_input_request','completed','now',
                 '{"id":"ask","type":"user_input_request","runId":"r","questionAnswer":{"requestId":"req"}}'),
                ('tool','t','r',7,'dynamic_tool','completed','now',
                 '{"id":"tool","type":"dynamic_tool","runId":"r","status":"completed","toolName":"html_render","output":{"htmlRender":{"attachmentId":"v"}}}');
        "#)?;
        Ok(())
    })?;
    assert_eq!(
        find(&db, json!({"threadId":"t","query":"check"})).await?["totalMatches"],
        1
    );
    let input = json!({"threadId":"t","query":"empty response"});
    assert_eq!(find(&db, input.clone()).await?["totalMatches"], 1);
    db.submit_write(|tx|{
        tx.execute("UPDATE orchestration_v2_projection_turn_items SET payload_json=
            json_set(payload_json,'$.output.htmlRender.title','Test','$.output.htmlRender.height',120)
            WHERE turn_item_id='tool'",[])?;
        Ok(())
    })?;
    assert_eq!(find(&db, input).await?["totalMatches"], 0);
    Ok(())
}
