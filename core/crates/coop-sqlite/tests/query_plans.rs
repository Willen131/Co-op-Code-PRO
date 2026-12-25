use coop_sqlite::{SqliteError, SqliteKernel};
use rusqlite::Connection;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Result<Self, SqliteError> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.tmp")
            .join(format!(
                "sqlite-qp-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        if let Some(parent) = dir.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::create_dir(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn explain(conn: &Connection, sql: &str) -> Result<Vec<String>, SqliteError> {
    let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(3))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

#[test]
fn covering_indexes_eliminate_temp_btree_and_table_scans() -> Result<(), SqliteError> {
    let dir = Fixture::new()?;
    let kernel = SqliteKernel::open(&dir.0.join("statev2.sqlite"))?;
    let cases = [
        (
            "Q1 outbox active cover",
            "SELECT rowid, effect_id, thread_id, effect_type, status, available_at, created_at, \
             completed_at, attempt_count, lease_owner, lease_expires_at \
             FROM orchestration_v2_effect_outbox WHERE status IN ('pending', 'running')",
            "idx_outbox_active_cover",
        ),
        (
            "Q2 outbox settled prune cover",
            "SELECT effect_id, effect_type, completed_at, created_at \
             FROM orchestration_v2_effect_outbox \
             WHERE status IN ('succeeded', 'cancelled') AND completed_at < '2026-01-01'",
            "idx_outbox_settled_prune_cover",
        ),
        (
            "Q3 outbox cancel cover",
            "SELECT effect_id FROM orchestration_v2_effect_outbox \
             WHERE thread_id = 't1' AND effect_type = 'x' AND status IN ('pending', 'running')",
            "idx_outbox_thread_type_active_cover",
        ),
        (
            "Q8 v2 command seq cover",
            "SELECT sequence FROM orchestration_events \
             WHERE application_event_version = 2 AND command_id = 'c1'",
            "idx_orch_events_v2_command_seq",
        ),
        (
            "Q9 snapshot pin",
            "SELECT 1 FROM sqlite_schema WHERE rowid = 1",
            "INTEGER PRIMARY KEY",
        ),
        (
            "Q10 scheduled tasks running",
            "SELECT task_id FROM scheduled_tasks WHERE last_run_status = 'running'",
            "idx_scheduled_tasks_running",
        ),
        (
            "Q11 scheduled tasks local event",
            "SELECT task_id FROM scheduled_tasks WHERE enabled = 1 AND local_event_kind = 'evt'",
            "idx_scheduled_tasks_local_event",
        ),
        (
            "Q21 peer links fenced",
            "SELECT environment_id FROM peer_environment_links WHERE fenced = 1 AND expires_at > '2026'",
            "idx_peer_links_fenced_exp",
        ),
        (
            "Q22 v1 settlement sweep",
            "SELECT occurred_at, stream_id FROM orchestration_events \
             WHERE application_event_version = 1 AND aggregate_kind = 'thread' \
               AND event_type = 'thread.settled' AND actor_kind = 'server'",
            "idx_orch_events_v1_settlement_sweep",
        ),
    ];

    kernel.read(|conn| {
        for (name, sql, expected) in cases {
            let plan = explain(conn, sql)?;
            let joined = plan.join(" | ");
            assert!(
                !joined.contains("USE TEMP B-TREE FOR ORDER BY"),
                "{name}: unexpected temp B-tree in plan: {joined}"
            );
            assert!(
                joined.contains(expected),
                "{name}: expected '{expected}' in plan: {joined}"
            );
        }
        Ok(())
    })?;
    Ok(())
}

#[test]
fn v2_projection_covering_indexes_eliminate_temp_btree_and_scans() -> Result<(), SqliteError> {
    let dir = Fixture::new()?;
    let kernel = SqliteKernel::open(&dir.0.join("statev2.sqlite"))?;
    let cases = [
        (
            "messages shell latest",
            "SELECT message_id, role, updated_at, created_at \
             FROM orchestration_v2_projection_messages \
             WHERE thread_id = 't1' \
             ORDER BY updated_at DESC, created_at DESC, message_id DESC",
            "idx_v2_messages_shell_latest",
        ),
        (
            "messages streaming partial",
            "SELECT message_id, created_at FROM orchestration_v2_projection_messages \
             WHERE thread_id = 't1' AND streaming = 1 ORDER BY created_at, message_id",
            "idx_v2_messages_streaming",
        ),
        (
            "threads archived updated",
            "SELECT thread_id, updated_at FROM orchestration_v2_projection_threads \
             WHERE deleted_at IS NULL AND archived_at IS NOT NULL \
             ORDER BY updated_at DESC, thread_id",
            "idx_v2_threads_archived_updated",
        ),
        (
            "runtime requests pending order",
            "SELECT runtime_request_id, kind FROM orchestration_v2_projection_runtime_requests \
             WHERE thread_id = 't1' AND status = 'pending' \
             ORDER BY created_at DESC, runtime_request_id DESC",
            "idx_v2_runtime_req_pending_order",
        ),
        (
            "plans active proposed",
            "SELECT plan_id FROM orchestration_v2_projection_plans \
             WHERE thread_id = 't1' AND kind = 'proposed_plan' AND status = 'active'",
            "idx_v2_plans_active_proposed",
        ),
        (
            "provider threads root order",
            "SELECT provider_thread_id FROM orchestration_v2_projection_provider_threads \
             WHERE thread_id = 't1' AND owner_node_id IS NULL \
             ORDER BY COALESCE(first_run_ordinal, 0), provider_thread_id",
            "idx_v2_provider_threads_root_order",
        ),
        (
            "provider sessions thread updated",
            "SELECT provider_session_id, updated_at FROM orchestration_v2_projection_provider_sessions \
             WHERE thread_id = 't1' ORDER BY updated_at DESC, provider_session_id DESC",
            "idx_v2_provider_sessions_thread_updated",
        ),
        (
            "turn items thread pturn type",
            "SELECT turn_item_id FROM orchestration_v2_projection_turn_items \
             WHERE thread_id = 't1' AND provider_turn_id = 'pt1' AND type = 'assistant_message'",
            "idx_v2_turn_items_thread_pturn_type",
        ),
        (
            "subagents thread parent origin child",
            "SELECT child_thread_id FROM orchestration_v2_projection_subagents \
             WHERE thread_id = 't1' AND parent_node_id = 'n1' AND origin = 'app_owned'",
            "idx_v2_subagents_thread_parent_origin_child",
        ),
        (
            "provider turns thread pt ordinal",
            "SELECT provider_turn_id FROM orchestration_v2_projection_provider_turns \
             WHERE thread_id = 't1' AND provider_thread_id = 'pth1' \
             ORDER BY ordinal, provider_turn_id",
            "idx_v2_provider_turns_thread_pt_ordinal",
        ),
        (
            "checkpoints thread scope ordinal",
            "SELECT checkpoint_id FROM orchestration_v2_projection_checkpoints \
             WHERE thread_id = 't1' AND scope_id = 's1' \
             ORDER BY ordinal_within_scope, checkpoint_id",
            "idx_v2_checkpoints_thread_scope_ordinal",
        ),
    ];

    kernel.read(|conn| {
        for (name, sql, expected) in cases {
            let plan = explain(conn, sql)?;
            let joined = plan.join(" | ");
            assert!(
                !joined.contains("USE TEMP B-TREE FOR ORDER BY"),
                "{name}: unexpected temp B-tree in plan: {joined}"
            );
            assert!(
                joined.contains(expected),
                "{name}: expected '{expected}' in plan: {joined}"
            );
        }
        Ok(())
    })?;
    Ok(())
}
