use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use coop_contracts::OrchestrationCommand;
use coop_orchestrator::CommandEnvelope;
use coop_sqlite::{DeferredIndexPolicy, SqliteKernel, backup::TakeoverOptions};
use parking_lot::Mutex;
use rusqlite::Connection;
use serde_json::{Map, Value, json};

use super::{
    ACTIVE, ACTIVE_PROVIDER_SESSIONS, ACTIVE_PROVIDER_THREADS, BootRecoveryMode,
    RECOVERY_PARTIAL_INDEXES, TRANSIENT_OUTBOX_TYPES,
};
use crate::event_sink::{CommitCommandResult, EventSink};

#[path = "usage_tests.rs"]
mod usage_tests;
#[path = "outbox_tests.rs"]
mod outbox_tests;
#[path = "cancellation_tests.rs"]
mod cancellation_tests;
#[path = "lifecycle_tests.rs"]
mod lifecycle_tests;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct TempDb(PathBuf);

impl TempDb {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "coop-run-recovery-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        Self(dir)
    }

    fn path(&self) -> PathBuf {
        self.0.join("statev2.sqlite")
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn explain_plan(db: &Connection, sql: &str) -> Result<Vec<String>, rusqlite::Error> {
    let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(3))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn assert_zero_scan(label: &str, details: &[String]) {
    assert!(!details.is_empty(), "{label}: empty query plan");
    for line in details {
        if line == "SCAN CONSTANT ROW" {
            continue;
        }
        assert!(
            !line.to_ascii_uppercase().contains("SCAN"),
            "{label}: unexpected SCAN in query plan: {details:?}"
        );
    }
    assert!(
        details
            .iter()
            .any(|d| d.contains("SEARCH ") && d.contains("INDEX")),
        "{label}: expected SEARCH ... USING INDEX/COVERING INDEX, got {details:?}"
    );
}

fn cmd(id: &str, tid: &str, kind: &str, fields: Value) -> CommandEnvelope {
    CommandEnvelope {
        command_id: id.into(),
        thread_id: tid.into(),
        command: OrchestrationCommand {
            command_type: kind.into(),
            fields: fields.as_object().cloned().unwrap_or_default(),
        },
        occurred_at: "2026-12-25T10:00:00.000Z".into(),
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    }
}

fn create_thread_cmd(id: &str, tid: &str) -> CommandEnvelope {
    cmd(
        id,
        tid,
        "thread.create",
        json!({
            "projectId": "proj:1",
            "title": tid,
            "defaultProvider": "codex",
            "providerInstanceId": "codex",
            "modelSelection": {"provider": "codex", "model": "gpt-5", "instanceId": "codex"},
            "runtimeMode": "full-access",
            "interactionMode": "default"
        }),
    )
}

fn dispatch_cmd(id: &str, tid: &str, msg_id: &str) -> CommandEnvelope {
    cmd(
        id,
        tid,
        "message.dispatch",
        json!({
            "messageId": msg_id,
            "text": "hello",
            "modelSelection": {"provider": "codex", "model": "gpt-5", "instanceId": "codex"},
            "dispatchMode": {"type": "start_immediately"}
        }),
    )
}

#[test]
fn explain_query_plan_all_seven_recovery_queries_use_index_with_zero_scan() -> TestResult {
    let dir = TempDb::new("eqp");
    let kernel = Arc::new(SqliteKernel::open(&dir.path())?);
    let sink = EventSink::new(Arc::clone(&kernel));
    sink.decide_and_commit(create_thread_cmd("c1", "t1"))?;
    sink.decide_and_commit(dispatch_cmd("m1", "t1", "msg1"))?;

    let queries: Vec<(&str, String)> = vec![
        ("exists_runs", format!("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs WHERE status IN {ACTIVE})")),
        ("exists_attempts", format!("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_run_attempts WHERE status IN {ACTIVE})")),
        ("exists_compaction", format!("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items WHERE type='compaction' AND status IN {ACTIVE} AND run_id IS NOT NULL)")),
        ("exists_subagents", format!("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_subagents WHERE origin='provider_native' AND status IN {ACTIVE} AND run_id IS NOT NULL)")),
        ("exists_outbox", format!("SELECT EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox WHERE status IN ('pending','running') AND effect_type IN {TRANSIENT_OUTBOX_TYPES})")),
        ("exists_provider_threads", format!("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_provider_threads WHERE status IN {ACTIVE_PROVIDER_THREADS})")),
        ("exists_provider_sessions", format!("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_provider_sessions WHERE status IN {ACTIVE_PROVIDER_SESSIONS})")),
        ("select_union_runs", format!(
            "SELECT thread_id,run_id FROM orchestration_v2_projection_runs WHERE status IN {ACTIVE} \
             UNION SELECT thread_id,run_id FROM orchestration_v2_projection_run_attempts WHERE status IN {ACTIVE} \
             UNION SELECT thread_id,run_id FROM orchestration_v2_projection_turn_items WHERE type='compaction' AND status IN {ACTIVE} AND run_id IS NOT NULL \
             UNION SELECT thread_id,run_id FROM orchestration_v2_projection_subagents WHERE origin='provider_native' AND status IN {ACTIVE} AND run_id IS NOT NULL"
        )),
        ("update_outbox", format!(
            "UPDATE orchestration_v2_effect_outbox SET status='cancelled',lease_owner=NULL,lease_expires_at=NULL,updated_at='x',completed_at='x' \
             WHERE status IN ('pending','running') AND effect_type IN {TRANSIENT_OUTBOX_TYPES}"
        )),
        ("update_provider_threads", format!(
            "UPDATE orchestration_v2_projection_provider_threads SET status='idle',updated_at='x' \
             WHERE status IN {ACTIVE_PROVIDER_THREADS}"
        )),
        ("update_provider_sessions", format!(
            "UPDATE orchestration_v2_projection_provider_sessions SET status='stopped',updated_at='x' \
             WHERE status IN {ACTIVE_PROVIDER_SESSIONS}"
        )),
    ];

    kernel.read(|db| {
        for (label, sql) in &queries {
            let plan = explain_plan(db, sql)?;
            assert_zero_scan(label, &plan);
        }
        let dirty_plan = explain_plan(
            db,
            &format!(
                "SELECT \
                 EXISTS(SELECT 1 FROM orchestration_v2_projection_runs WHERE status IN {ACTIVE}) \
                 OR EXISTS(SELECT 1 FROM orchestration_v2_projection_run_attempts WHERE status IN {ACTIVE}) \
                 OR EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items WHERE type='compaction' AND status IN {ACTIVE} AND run_id IS NOT NULL) \
                 OR EXISTS(SELECT 1 FROM orchestration_v2_projection_subagents WHERE origin='provider_native' AND status IN {ACTIVE} AND run_id IS NOT NULL) \
                 OR EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox WHERE status IN ('pending','running') AND effect_type IN {TRANSIENT_OUTBOX_TYPES}) \
                 OR EXISTS(SELECT 1 FROM orchestration_v2_projection_provider_threads WHERE status IN {ACTIVE_PROVIDER_THREADS}) \
                 OR EXISTS(SELECT 1 FROM orchestration_v2_projection_provider_sessions WHERE status IN {ACTIVE_PROVIDER_SESSIONS})"
            ),
        )?;
        assert_zero_scan("combined_dirty", &dirty_plan);
        for idx in RECOVERY_PARTIAL_INDEXES {
            assert!(
                dirty_plan.iter().any(|line| line.contains(idx)),
                "combined_dirty plan did not use {idx}: {dirty_plan:?}"
            );
        }
        Ok(())
    })?;

    // Verify per-thread lazy point-settlement queries ALSO use zero-SCAN even when all 7 recovery partial indexes are dropped.
    kernel.shutdown()?;
    let raw = Connection::open(dir.path())?;
    for idx in RECOVERY_PARTIAL_INDEXES {
        raw.execute_batch(&format!("DROP INDEX IF EXISTS {idx};"))?;
    }
    let per_thread_queries = [
        ("lazy_runs", format!("SELECT run_id FROM orchestration_v2_projection_runs WHERE thread_id='t1' AND status IN {ACTIVE}")),
        ("lazy_attempts", format!("SELECT run_id FROM orchestration_v2_projection_run_attempts WHERE thread_id='t1' AND status IN {ACTIVE}")),
        ("lazy_compaction", format!("SELECT run_id FROM orchestration_v2_projection_turn_items WHERE thread_id='t1' AND type='compaction' AND status IN {ACTIVE} AND run_id IS NOT NULL")),
        ("lazy_subagents", format!("SELECT run_id FROM orchestration_v2_projection_subagents WHERE thread_id='t1' AND origin='provider_native' AND status IN {ACTIVE} AND run_id IS NOT NULL")),
        ("lazy_outbox", format!("SELECT effect_id FROM orchestration_v2_effect_outbox WHERE thread_id='t1' AND status IN ('pending','running') AND effect_type IN {TRANSIENT_OUTBOX_TYPES}")),
        ("lazy_pt", format!("SELECT provider_thread_id FROM orchestration_v2_projection_provider_threads WHERE thread_id='t1' AND status IN {ACTIVE_PROVIDER_THREADS}")),
        ("lazy_ps", format!("SELECT provider_session_id FROM orchestration_v2_projection_provider_sessions WHERE thread_id='t1' AND status IN {ACTIVE_PROVIDER_SESSIONS}")),
    ];
    for (label, sql) in &per_thread_queries {
        let plan = explain_plan(&raw, sql)?;
        assert_zero_scan(label, &plan);
    }
    Ok(())
}

#[test]
fn synchronous_indexed_boot_path_settles_immediately_when_indexes_present() -> TestResult {
    let dir = TempDb::new("sync-boot");
    let kernel = Arc::new(SqliteKernel::open(&dir.path())?);
    let sink = EventSink::new(Arc::clone(&kernel));
    sink.decide_and_commit(create_thread_cmd("c1", "t1"))?;
    sink.decide_and_commit(dispatch_cmd("m1", "t1", "msg1"))?;

    let handle = EventSink::prepare_boot_recovery(&kernel)?;
    assert_eq!(handle.mode(), BootRecoveryMode::SynchronousIndexed);
    assert_eq!(handle.sync_settled_runs(), 1);
    assert!(handle.is_completed());
    let status: String = kernel.read(|db| {
        Ok(db.query_row(
            "SELECT status FROM orchestration_v2_projection_runs WHERE thread_id='t1'",
            [],
            |r| r.get(0),
        )?)
    })?;
    assert_eq!(status, "interrupted");
    kernel.shutdown()?;
    Ok(())
}

#[test]
fn pre_boot_vs_post_boot_watermark_concurrency_never_kills_live_runs() -> TestResult {
    let dir = TempDb::new("watermark");
    {
        let seed = Arc::new(SqliteKernel::open(&dir.path())?);
        let sink = EventSink::new(Arc::clone(&seed));
        for (cid, mid, tid) in [("c-idle", "m-idle", "t_idle"), ("c-reuse", "m-reuse", "t_reuse")] {
            sink.decide_and_commit(create_thread_cmd(cid, tid))?;
            sink.decide_and_commit(dispatch_cmd(mid, tid, mid))?;
        }
        sink.decide_and_commit(create_thread_cmd("c-pt", "t_orphan_pt"))?;
        seed.submit_write(|tx| {
            tx.execute_batch(
                "UPDATE orchestration_v2_projection_provider_threads SET status='running' WHERE thread_id IN ('t_idle','t_reuse'); \
                 INSERT INTO orchestration_v2_projection_provider_threads(provider_thread_id,thread_id,provider,status,updated_at,payload_json,driver,provider_instance_id) \
                   VALUES ('pt_only','t_orphan_pt','codex','running','2026-12-25T09:00:00Z','{\"id\":\"pt_only\",\"status\":\"running\"}','codex','codex'); \
                 INSERT INTO orchestration_v2_projection_provider_sessions(provider_session_id,thread_id,provider,status,updated_at,payload_json,driver,provider_instance_id) \
                   VALUES ('ps_idle','t_idle','codex','running','2026-12-25T09:00:00Z','{\"id\":\"ps_idle\",\"status\":\"running\"}','codex','codex'), \
                          ('ps_reuse','t_reuse','codex','running','2026-12-25T09:00:00Z','{\"id\":\"ps_reuse\",\"status\":\"running\"}','codex','codex'), \
                          ('ps_only','t_orphan_pt','codex','running','2026-12-25T09:00:00Z','{\"id\":\"ps_only\",\"status\":\"running\"}','codex','codex');"
            )?;
            Ok(())
        })?;
        seed.shutdown()?;
    }
    {
        let raw = Connection::open(dir.path())?;
        for idx in RECOVERY_PARTIAL_INDEXES {
            raw.execute_batch(&format!("DROP INDEX IF EXISTS {idx};"))?;
        }
        raw.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
    }

    let policy = DeferredIndexPolicy {
        startup_delay: Duration::from_secs(30),
        write_quiet_delay: Duration::from_secs(5),
        on_step_start: None,
    };
    let t0 = Instant::now();
    let kernel = Arc::new(SqliteKernel::open_with_deferred_index_policy(
        &dir.path(),
        TakeoverOptions { large_db_bytes: 1 },
        policy,
    )?);
    let boot = EventSink::prepare_boot_recovery(&kernel)?;
    assert!(t0.elapsed() < Duration::from_millis(200), "boot took {:?}", t0.elapsed());
    assert_eq!(boot.mode(), BootRecoveryMode::DeferredWatermark);
    assert!(!boot.is_completed());
    assert!(boot.boot_max_sequence() > 0);

    // Pre-boot orphan on untouched t_idle has NOT been scanned synchronously at boot.
    let idle_before: String = kernel.read(|db| {
        Ok(db.query_row("SELECT status FROM orchestration_v2_projection_runs WHERE thread_id='t_idle'", [], |r| r.get(0))?)
    })?;
    assert_eq!(idle_before, "starting");

    let sink = EventSink::new(Arc::clone(&kernel));
    // First command on t_reuse triggers <1ms lazy point-settlement of pre-boot orphan, allowing start_immediately!
    let t_lazy = Instant::now();
    let reuse_commit = sink.decide_and_commit(dispatch_cmd("m-reuse-post", "t_reuse", "msg-reuse-post"))?;
    assert!(t_lazy.elapsed() < Duration::from_millis(100));
    assert!(reuse_commit.committed);
    let reuse_new_run = reuse_commit
        .events
        .iter()
        .find(|e| e.event.event_type == "run.created")
        .and_then(|e| e.event.payload["id"].as_str())
        .ok_or("missing reuse new run")?
        .to_owned();

    // Brand-new post-boot thread t_live with active run, provider_thread, provider_session, outbox.
    sink.decide_and_commit(create_thread_cmd("c-live", "t_live"))?;
    let live_commit = sink.decide_and_commit(dispatch_cmd("m-live", "t_live", "msg-live"))?;
    let live_run = live_commit
        .events
        .iter()
        .find(|e| e.event.event_type == "run.created")
        .and_then(|e| e.event.payload["id"].as_str())
        .ok_or("missing live run")?
        .to_owned();
    kernel.submit_write(|tx| {
        tx.execute_batch(
            "UPDATE orchestration_v2_projection_provider_threads SET status='running' WHERE thread_id='t_live'; \
             INSERT INTO orchestration_v2_projection_provider_sessions(provider_session_id,thread_id,provider,status,updated_at,payload_json,driver,provider_instance_id) \
               VALUES ('ps_live','t_live','codex','running','2026-12-25T10:01:00Z','{\"id\":\"ps_live\",\"status\":\"running\"}','codex','codex');"
        )?;
        Ok(())
    })?;

    // Run deferred background sweep now and prove pre-boot orphans settle while post-boot runs survive 100%.
    let settled = boot.run_deferred_sweep_now()?;
    assert_eq!(settled, 1);
    assert!(boot.is_completed());
    kernel.read(|db| {
        let q = |sql: &str| db.query_row(sql, [], |r| r.get::<_, String>(0));
        assert_eq!(q("SELECT status FROM orchestration_v2_projection_runs WHERE thread_id='t_idle'")?, "interrupted");
        assert_eq!(q("SELECT status FROM orchestration_v2_projection_provider_threads WHERE thread_id='t_idle'")?, "idle");
        assert_eq!(q("SELECT status FROM orchestration_v2_projection_provider_sessions WHERE provider_session_id='ps_idle'")?, "stopped");
        assert_eq!(q("SELECT status FROM orchestration_v2_projection_provider_threads WHERE provider_thread_id='pt_only'")?, "idle");
        assert_eq!(q("SELECT status FROM orchestration_v2_projection_provider_sessions WHERE provider_session_id='ps_only'")?, "stopped");
        assert_eq!(q(&format!("SELECT status FROM orchestration_v2_projection_runs WHERE run_id='{reuse_new_run}'"))?, "starting");
        assert_eq!(q(&format!("SELECT status FROM orchestration_v2_projection_runs WHERE run_id='{live_run}'"))?, "starting");
        assert_eq!(q("SELECT status FROM orchestration_v2_projection_provider_threads WHERE thread_id='t_live'")?, "running");
        assert_eq!(q("SELECT status FROM orchestration_v2_projection_provider_sessions WHERE provider_session_id='ps_live'")?, "running");
        let live_outbox: i64 = db.query_row(
            "SELECT COUNT(*) FROM orchestration_v2_effect_outbox WHERE thread_id IN ('t_live','t_reuse') AND status='pending'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(live_outbox, 2);
        Ok(())
    })?;
    kernel.shutdown()?;
    Ok(())
}

#[test]
fn decide_and_commit_notifies_async_observer_on_start_failed_and_skips_replays() -> TestResult {
    let dir = TempDb::new("observer");
    let kernel = Arc::new(SqliteKernel::open(&dir.path())?);
    let base_sink = EventSink::new(Arc::clone(&kernel));
    base_sink.set_instance_drivers(HashMap::from([("codex".into(), "codex")]));
    base_sink.decide_and_commit(create_thread_cmd("c-obs", "t_obs"))?;
    let start = base_sink.decide_and_commit(dispatch_cmd("m-obs", "t_obs", "msg-obs"))?;
    let run_id = start
        .events
        .iter()
        .find(|e| e.event.event_type == "run.created")
        .and_then(|e| e.event.payload["id"].as_str())
        .ok_or("missing started run id")?
        .to_owned();

    let observed: Arc<Mutex<Vec<CommitCommandResult>>> = Arc::new(Mutex::new(Vec::new()));
    let observed_c = Arc::clone(&observed);
    let worker_sink = base_sink
        .clone()
        .with_async_observer(Arc::new(move |commit| {
            observed_c.lock().push(commit.clone());
        }));

    // Base sink (gateway path) has no async_observer, so commands on it never double-fire.
    assert!(observed.lock().is_empty());

    let mut fields = Map::new();
    fields.insert("runId".into(), json!(run_id));
    fields.insert("failure".into(), json!("provider binary exited early"));
    let fail_cmd = CommandEnvelope {
        command_id: format!("start-failed:{run_id}:1"),
        thread_id: "t_obs".into(),
        command: OrchestrationCommand {
            command_type: "provider.start-failed".into(),
            fields: fields.clone(),
        },
        occurred_at: "2026-12-25T10:02:00.000Z".into(),
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    };
    let committed = worker_sink.decide_and_commit(fail_cmd.clone())?;
    assert!(committed.committed);
    assert_eq!(observed.lock().len(), 1);
    let seen_run = observed.lock()[0]
        .events
        .iter()
        .find(|e| e.event.event_type == "run.updated")
        .cloned()
        .ok_or("observer missing run.updated")?;
    assert_eq!(seen_run.event.payload["status"], "failed");
    assert_eq!(seen_run.event.base.driver.as_deref(), Some("codex"));
    assert!(observed.lock()[0].events.iter().any(|e| {
        e.event.event_type == "turn-item.updated" && e.event.payload["type"] == "error"
    }));

    // Replay of the exact same command_id must NOT fire observer again.
    let replayed = worker_sink.decide_and_commit(fail_cmd)?;
    assert!(!replayed.committed);
    assert_eq!(observed.lock().len(), 1);

    // Rejected stale start-failed must NOT fire observer either.
    let stale_cmd = CommandEnvelope {
        command_id: format!("start-failed:{run_id}:2"),
        thread_id: "t_obs".into(),
        command: OrchestrationCommand {
            command_type: "provider.start-failed".into(),
            fields,
        },
        occurred_at: "2026-12-25T10:02:01.000Z".into(),
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    };
    assert!(worker_sink.decide_and_commit(stale_cmd).is_err());
    assert_eq!(observed.lock().len(), 1);
    kernel.shutdown()?;
    Ok(())
}

#[tokio::test]
async fn spawn_deferred_sweep_waits_for_indexes_then_settles_and_notifies() -> TestResult {
    let dir = TempDb::new("bg-sweep");
    {
        let seed = Arc::new(SqliteKernel::open(&dir.path())?);
        let sink = EventSink::new(Arc::clone(&seed));
        sink.decide_and_commit(create_thread_cmd("c-bg", "t_bg"))?;
        sink.decide_and_commit(dispatch_cmd("m-bg", "t_bg", "msg-bg"))?;
        seed.shutdown()?;
    }
    {
        let raw = Connection::open(dir.path())?;
        for idx in RECOVERY_PARTIAL_INDEXES {
            raw.execute_batch(&format!("DROP INDEX IF EXISTS {idx};"))?;
        }
        raw.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
    }
    let policy = DeferredIndexPolicy {
        startup_delay: Duration::from_secs(30),
        write_quiet_delay: Duration::from_secs(5),
        on_step_start: None,
    };
    let kernel = Arc::new(SqliteKernel::open_with_deferred_index_policy(
        &dir.path(),
        TakeoverOptions { large_db_bytes: 1 },
        policy,
    )?);
    let boot = EventSink::prepare_boot_recovery(&kernel)?;
    assert_eq!(boot.mode(), BootRecoveryMode::DeferredWatermark);
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let task = boot.spawn_deferred_sweep(stop_rx);
    assert_eq!(kernel.flush_deferred_indexes()?, RECOVERY_PARTIAL_INDEXES.len());
    tokio::time::timeout(Duration::from_secs(5), boot.wait_for_sweep()).await?;
    assert!(boot.is_completed());
    let _ = stop_tx.send(true);
    task.await?;
    let status: String = kernel.read(|db| {
        Ok(db.query_row("SELECT status FROM orchestration_v2_projection_runs WHERE thread_id='t_bg'", [], |r| r.get(0))?)
    })?;
    assert_eq!(status, "interrupted");
    kernel.shutdown()?;
    Ok(())
}
