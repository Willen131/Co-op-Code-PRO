use std::path::PathBuf;

use coop_sqlite::SqliteKernel;

use super::super::{decode_cursor, encode_cursor, load_thread_history_page};
use super::*;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct Directory(PathBuf);

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fixture() -> TestResult<(Directory, SqliteKernel)> {
    let home = Directory(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../target/tmp")
            .join(format!("history-jump-{}", crate::random_hex(12))),
    );
    std::fs::create_dir_all(&home.0)?;
    let db = SqliteKernel::open(&home.0.join("history.sqlite"))?;
    db.submit_write(|tx| {
        tx.execute_batch(
            "INSERT INTO orchestration_v2_projection_threads
             (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,updated_at,payload_json)
             VALUES ('t','p','thread','codex','default','default','1','2','{}');
             WITH RECURSIVE ids(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM ids WHERE n<360),
             entries AS (SELECT n, CASE WHEN n IN (260,354) THEN 'reasoning' ELSE 'user_message' END AS kind FROM ids)
             INSERT INTO orchestration_v2_projection_turn_items
             (turn_item_id,thread_id,ordinal,type,status,updated_at,payload_json)
             SELECT 'i'||n,'t',n,kind,'completed','1',
                    json_object('id','i'||n,'threadId','t','type',kind,'ordinal',n,
                                'messageId','m-'||n,'inputIntent','turn_start','text','History '||n)
             FROM entries;",
        )?;
        Ok(())
    })?;
    Ok((home, db))
}

fn cursor(item: &str, position: usize, inclusive: bool) -> Option<String> {
    encode_cursor(&ThreadHistoryCursor {
        v: 1,
        seq: 42,
        st: "t".into(),
        si: item.into(),
        p: position,
        inclusive: Some(inclusive),
    })
}

#[test]
fn focused_message_resolves_the_indexed_item_and_pages_both_ways() -> TestResult {
    let (_home, db) = fixture()?;
    let mut query = HistoryQuery {
        view: Some("focus".into()),
        through_entry_id: Some("m-172".into()),
        cursor: cursor("i355", 354, false),
        ..Default::default()
    };
    let page = load_thread_history_page(&db, "t", 42, &query)?;
    assert_eq!(page["items"].as_array().ok_or("items")?.len(), 10);
    assert_eq!(page["items"][0]["sourceItemId"], "i163");
    assert_eq!(page["items"][9]["sourceItemId"], "i172");
    assert_eq!(page["items"][9]["position"], 171);
    query.through_entry_id = None;
    query.cursor = Some(page["nextCursor"].as_str().ok_or("older")?.into());
    let older = load_thread_history_page(&db, "t", 42, &query)?;
    assert_eq!(older["items"][9]["sourceItemId"], "i162");
    query.view = Some("newer".into());
    query.cursor = Some(page["newerCursor"].as_str().ok_or("newer")?.into());
    let newer = load_thread_history_page(&db, "t", 42, &query)?;
    assert_eq!(newer["items"][0]["sourceItemId"], "i173");
    assert_eq!(newer["items"][9]["sourceItemId"], "i182");
    assert_eq!(newer["items"][9]["position"], 181);
    query.view = Some("focus".into());
    query.through_entry_id = Some("i2".into());
    let first = load_thread_history_page(&db, "t", 42, &query)?;
    assert_eq!(first["items"][1]["sourceItemId"], "i2");
    assert!(first["nextCursor"].is_null());
    query.through_entry_id = Some("missing".into());
    assert_eq!(
        load_thread_history_page(&db, "t", 42, &query)?["items"],
        json!([])
    );
    Ok(())
}

#[test]
fn message_id_jump_reuses_local_ranks_in_both_views() -> TestResult {
    for view in [Some(String::from("conversation")), None] {
        // Separate databases so one view cannot warm the other's cursor.
        let (_home, db) = fixture()?;
        let mut query = HistoryQuery {
            view,
            through_entry_id: Some("m-172".into()),
            // An incorrect position must not override a real cursor identity.
            cursor: cursor("i355", 0, false),
            ..Default::default()
        };
        let first = load_thread_history_page(&db, "t", 42, &query)?;
        let items = first["items"].as_array().ok_or("items")?;
        assert_eq!(items.len(), if query.view.is_some() { 10 } else { 11 });
        assert_eq!(items[0]["sourceItemId"], "i344");
        assert_eq!(items[0]["position"], 343);
        assert_eq!(
            items.last().ok_or("end")?["position"],
            if query.view.is_some() { 352 } else { 353 }
        );
        let next = first["nextCursor"].as_str().ok_or("cursor")?;
        let anchor = decode_cursor(next)?;
        assert_eq!(
            db.read(|conn| Ok(remembered_rank(conn, &anchor, 360)))?,
            Some(343)
        );
        query.cursor = Some(next.into());
        let second = load_thread_history_page(&db, "t", 42, &query)?;
        assert_eq!(second["items"][0]["sourceItemId"], "i334");
        assert_eq!(second["items"][9]["position"], 342);
    }
    Ok(())
}

#[test]
fn hidden_or_out_of_range_target_preserves_the_normal_page_budget() -> TestResult {
    let (_home, db) = fixture()?;
    for target in ["i260", "i355", "i356"] {
        let query = HistoryQuery {
            view: Some("conversation".into()),
            through_entry_id: Some(target.into()),
            cursor: cursor("i355", 354, false),
            ..Default::default()
        };
        let page = load_thread_history_page(&db, "t", 42, &query)?;
        let rows = page["items"].as_array().ok_or("items")?;
        assert_eq!(rows.len(), 10);
        assert_eq!(rows[0]["sourceItemId"], "i344");
        assert_eq!(rows[9]["sourceItemId"], "i353");
        assert_eq!(page["hasMoreHistory"], true);
    }
    Ok(())
}

#[test]
fn forced_range_keeps_bounded_keys_and_replays_only_through_the_resolved_cursor() -> TestResult {
    let (_home, db) = fixture()?;
    for (cursor, end) in [
        (cursor("i355", 170, true), 355),
        (cursor("gone", 325, false), 325),
    ] {
        let query = HistoryQuery {
            view: Some("conversation".into()),
            through_entry_id: Some("i80".into()),
            cursor,
            ..Default::default()
        };
        let anchor = decode_cursor(query.cursor.as_deref().ok_or("cursor")?)?;
        let window = db.read(|conn| {
            let parts = segments(conn, "t")?;
            Ok(visible_window(conn, &parts, &query, Some(&anchor))?)
        })?;
        assert!(window.keys.len() <= 2 * MAX_TURN_ITEMS_PER_PAGE);
        assert_eq!(window.overflow_end, Some(end - 1));
        let page = load_thread_history_page(&db, "t", 42, &query)?;
        let rows = page["items"].as_array().ok_or("items")?;
        let expected: Vec<_> = (80..=end).filter(|n| ![260, 354].contains(n)).collect();
        assert_eq!(rows.len(), expected.len());
        for (row, n) in rows.iter().zip(expected) {
            assert_eq!(row["position"], n - 1);
            assert_eq!(row["sourceItemId"], format!("i{n}"));
        }
        let next = decode_cursor(page["nextCursor"].as_str().ok_or("cursor")?)?;
        assert_eq!(next.si, "i80");
        assert_eq!(next.p, 79);
    }
    Ok(())
}
