use super::{PENDING_REQUESTS, ThreadEnrichmentBatch, load_pending_requests, pending_summary_sql};
use coop_sqlite::{SqliteError, SqliteKernel};
use rusqlite::Connection;
use serde_json::{Value, json};

fn summary(db: &Connection) -> Result<Value, SqliteError> {
    let mut batch = ThreadEnrichmentBatch::default();
    load_pending_requests(db, r#"["t"]"#, &mut batch)?;
    Ok(batch.pending_requests.remove("t").unwrap_or(Value::Null))
}

fn plans(db: &Connection) -> Result<(), SqliteError> {
    let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {}", pending_summary_sql()))?;
    let steps = stmt
        .query_map([r#"["t"]"#], |row| row.get::<_, String>(3))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for alias in ["q", "n", "r", "t", "i"] {
        assert!(
            steps
                .iter()
                .any(|s| s.contains(&format!("SEARCH {alias} "))),
            "{steps:?}"
        );
    }
    let mut idle = db.prepare(&format!(
        "EXPLAIN QUERY PLAN SELECT q.thread_id {PENDING_REQUESTS}"
    ))?;
    let idle_steps = idle
        .query_map([], |row| row.get::<_, String>(3))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert!(
        idle_steps
            .iter()
            .any(|s| s.contains("q USING INDEX") && s.contains("pending")
                || s.contains("q USING INDEX orchestration_v2_projection_requests_recovery_idx")),
        "{idle_steps:?}"
    );
    Ok(())
}

#[test]
fn pending_request_lifetime_priority_and_plans() -> Result<(), SqliteError> {
    let home = std::env::temp_dir().join(format!("shell-requests-{}", crate::auth::random_hex(12)));
    std::fs::create_dir(&home)?;
    let kernel = SqliteKernel::open(&home.join("statev2.sqlite"))?;
    kernel.flush_deferred_indexes()?;
    kernel.submit_write(|db| {
        db.execute_batch(
            "INSERT INTO orchestration_v2_projection_runs
                (run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
                VALUES ('active','t',1,'codex','waiting','01','{}'),
                       ('done','t',2,'codex','completed','02','{}'),
                       ('undo','t',3,'codex','rolled_back','03','{}');
             INSERT INTO orchestration_v2_projection_nodes
                (node_id,thread_id,run_id,root_node_id,kind,status,payload_json)
                SELECT run_id,thread_id,run_id,run_id,'tool',status,'{}'
                FROM orchestration_v2_projection_runs;
             INSERT INTO orchestration_v2_projection_turn_items
                (turn_item_id, thread_id, node_id, ordinal, type, status, updated_at, payload_json)
                VALUES ('card','t','done',1,'user_input_request','waiting','09',
                        '{\"requestId\":\"async\",\"questions\":[{\"question\":\"  Which folder?  \"}]}');",
        )?;
        for (id, node, kind, time, capability) in [
            ("async", "done", "user_input", "09", "message"),
            ("auth", "active", "auth_refresh", "19", "live"),
            ("dynamic", "active", "dynamic_tool_call", "19", "live"),
            ("stale", "done", "permission", "19", "local_approval"),
            ("stopped", "done", "permission", "19", "live"),
            ("orphan", "missing", "permission", "19", "live"),
            ("rollback", "undo", "user_input", "19", "message"),
            ("review", "active", "permission", "07", "live"),
            ("a", "active", "permission", "03", "local_approval"),
            ("b", "active", "permission", "03", "live"),
        ] {
            let mut payload = json!({"responseCapability":{"type":capability}});
            if id == "review" {
                payload["parentReview"] = json!({"status":"reviewing"});
            }
            db.execute(
                "INSERT INTO orchestration_v2_projection_runtime_requests
                    (runtime_request_id,thread_id,node_id,kind,status,created_at,payload_json)
                    VALUES (?1,'t',?2,?3,'pending',?4,?5)",
                (id, node, kind, time, payload.to_string()),
            )?;
        }
        plans(db)?;
        for id in ["b", "a", "review", "async"] {
            let req = summary(db)?;
            assert_eq!(req["id"], id);
            assert_eq!(req["blocking"], id != "async");
            if id == "async" {
                assert_eq!(req["questionPreview"], "Which folder?");
            }
            assert_eq!(
                db.execute(
                    "UPDATE orchestration_v2_projection_runtime_requests
                SET status='resolved' WHERE runtime_request_id=?1",
                    [id]
                )?,
                1
            );
        }
        assert_eq!(summary(db)?, Value::Null);
        let count: usize =
            db.query_row(&format!("SELECT count(*) {PENDING_REQUESTS}"), [], |r| {
                r.get(0)
            })?;
        assert_eq!(count, 0);
        Ok(())
    })?;
    kernel.shutdown()?;
    drop(kernel);
    std::fs::remove_dir_all(home)?;
    Ok(())
}
