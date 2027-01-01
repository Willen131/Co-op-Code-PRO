//! End-to-end integration tests for Mod 3.2 (boot watermark + lazy per-thread fence)
//! and Mod 5.1 (EventSink::decide_and_commit async_observer wakeup on report_start_failed).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use coop_server_gateway::ws_rpc_shell_store::ShellStore;
use coop_server_runtime::event_sink::{BootRecoveryMode, EventSink, RECOVERY_PARTIAL_INDEXES};
use coop_sqlite::{DeferredIndexPolicy, SqliteKernel, backup::TakeoverOptions};
use rusqlite::Connection;
use serde_json::json;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct TempHome(PathBuf);

impl TempHome {
    fn new(tag: &str) -> std::io::Result<Self> {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "coop-boot-rec-e2e-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("userdata"))?;
        std::fs::create_dir_all(dir.join("repo"))?;
        Ok(Self(dir))
    }

    fn db_path(&self) -> PathBuf {
        self.0.join("userdata/statev2.sqlite")
    }

    fn repo_path(&self) -> PathBuf {
        self.0.join("repo")
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn report_start_failed_wakes_shell_observer_and_advances_sequence() -> TestResult {
    let home = TempHome::new("start-fail")?;
    let sqlite = Arc::new(SqliteKernel::open(&home.db_path())?);
    let store = Arc::new(ShellStore::new(Arc::clone(&sqlite), home.0.clone()));
    let fake_bin = home.0.join(if cfg!(windows) { "codex.cmd" } else { "codex" });
    let script = if cfg!(windows) {
        "@echo off\r\nexit /b 1\r\n"
    } else {
        "#!/bin/sh\nexit 1\n"
    };
    std::fs::write(&fake_bin, script)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake_bin, std::fs::Permissions::from_mode(0o755))?;
    }
    store.start_providers(Some(fake_bin), None, None, None)?;

    store.mutate_project(&json!({
        "type": "project.create",
        "projectId": "proj:fail",
        "title": "Fail Test",
        "workspaceRoot": home.repo_path().to_string_lossy()
    }))?;
    store.dispatch_command(&json!({
        "type": "thread.create",
        "commandId": "cmd:create:fail",
        "threadId": "thr:fail",
        "projectId": "proj:fail",
        "title": "Start Failure Thread",
        "modelSelection": {"provider": "codex", "model": "gpt-5", "instanceId": "codex"},
        "runtimeMode": "full-access",
        "interactionMode": "default"
    }))?;

    let mut shell_rx = store.subscribe();
    let dispatch = store.dispatch_command(&json!({
        "type": "message.dispatch",
        "commandId": "cmd:msg:fail",
        "threadId": "thr:fail",
        "messageId": "msg:fail",
        "text": "trigger missing binary start failure",
        "attachments": [],
        "modelSelection": {"provider": "codex", "model": "gpt-5", "instanceId": "codex"},
        "dispatchMode": {"type": "start_immediately"}
    }))?;
    let seq_after_dispatch = dispatch["sequence"].as_u64().ok_or("missing dispatch seq")?;

    // Deterministically await subscribeShell broadcast emitted by decide_and_commit's async_observer.
    let mut saw_failed_broadcast = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        let msg = tokio::time::timeout_at(deadline, shell_rx.recv()).await??;
        if msg["kind"] == "thread.updated"
            && msg["thread"]["id"] == "thr:fail"
            && msg["sequence"].as_u64().unwrap_or(0) > seq_after_dispatch
        {
            let proj = store.thread_projection("thr:fail")?;
            if proj["runs"][0]["status"] == "failed" {
                assert!(store.current_sequence() > seq_after_dispatch);
                saw_failed_broadcast = true;
                break;
            }
        }
    }
    store.shutdown_provider().await;
    sqlite.shutdown()?;
    assert!(
        saw_failed_broadcast,
        "report_start_failed did not broadcast thread.updated / advance ShellStore.seq"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn populated_legacy_db_cold_boot_under_200ms_and_lazy_fence_with_shell_store() -> TestResult {
    let home = TempHome::new("legacy-cold")?;
    let db_path = home.db_path();
    {
        let seed = Arc::new(SqliteKernel::open(&db_path)?);
        let store = ShellStore::new(Arc::clone(&seed), home.0.clone());
        store.mutate_project(&json!({
            "type": "project.create",
            "projectId": "proj:cold",
            "title": "Cold",
            "workspaceRoot": home.repo_path().to_string_lossy()
        }))?;
        for tid in ["thr:idle", "thr:reuse"] {
            store.dispatch_command(&json!({
                "type": "thread.create",
                "commandId": format!("create:{tid}"),
                "threadId": tid,
                "projectId": "proj:cold",
                "title": tid,
                "modelSelection": {"provider": "codex", "model": "gpt-5", "instanceId": "codex"},
                "runtimeMode": "full-access",
                "interactionMode": "default"
            }))?;
            store.dispatch_command(&json!({
                "type": "message.dispatch",
                "commandId": format!("msg:{tid}"),
                "threadId": tid,
                "messageId": format!("m:{tid}"),
                "text": "pre-boot orphan",
                "attachments": [],
                "modelSelection": {"provider": "codex", "model": "gpt-5", "instanceId": "codex"},
                "dispatchMode": {"type": "start_immediately"}
            }))?;
        }
        // Simulate an abrupt crash while both runs were still actively running.
        seed.submit_write(|tx| {
            tx.execute_batch(
                "UPDATE orchestration_v2_projection_runs SET status='running', completed_at=NULL, \
                   payload_json=json_set(payload_json,'$.status','running','$.completedAt',NULL) \
                   WHERE thread_id IN ('thr:idle','thr:reuse'); \
                 UPDATE orchestration_v2_projection_run_attempts SET status='running', \
                   payload_json=json_set(payload_json,'$.status','running','$.completedAt',NULL) \
                   WHERE thread_id IN ('thr:idle','thr:reuse');"
            )?;
            Ok(())
        })?;
        seed.submit_write(|tx| {
            tx.execute_batch(
                "WITH RECURSIVE cnt(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM cnt WHERE n < 10000) \
                 INSERT INTO orchestration_v2_projection_turn_items( \
                   turn_item_id, thread_id, run_id, ordinal, type, status, updated_at, payload_json \
                 ) SELECT 'ti_hist_'||n, 'thr:hist_'||(n % 16), 'run_hist_'||n, n, 'assistant_message', \
                          'completed', '2026-12-20T00:00:00Z', '{}' FROM cnt;"
            )?;
            Ok(())
        })?;
        seed.shutdown()?;
    }
    {
        let raw = Connection::open(&db_path)?;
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
    let sqlite = Arc::new(SqliteKernel::open_with_deferred_index_policy(
        &db_path,
        TakeoverOptions { large_db_bytes: 1 },
        policy,
    )?);
    let boot = EventSink::prepare_boot_recovery(&sqlite)?;
    let boot_elapsed = t0.elapsed();
    assert_eq!(boot.mode(), BootRecoveryMode::DeferredWatermark);
    assert!(
        boot_elapsed < Duration::from_millis(200),
        "legacy cold boot took {boot_elapsed:?} (>= 200ms)"
    );

    let store = Arc::new(ShellStore::new(Arc::clone(&sqlite), home.0.clone()));
    // Attach a harmless stdin-waiting codex stub so post-boot runs stay live until shutdown.
    let wait_bin = home.0.join(if cfg!(windows) { "codex.cmd" } else { "codex" });
    let wait_script = if cfg!(windows) {
        "@echo off\r\nmore >nul\r\n"
    } else {
        "#!/bin/sh\ncat >/dev/null\n"
    };
    std::fs::write(&wait_bin, wait_script)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&wait_bin, std::fs::Permissions::from_mode(0o755))?;
    }
    store.start_providers(Some(wait_bin), None, None, None)?;

    // Sending on thr:reuse lazily settles its pre-boot orphan in <50ms and starts a new run cleanly.
    let t_lazy = Instant::now();
    store.dispatch_command(&json!({
        "type": "message.dispatch",
        "commandId": "msg:reuse:post",
        "threadId": "thr:reuse",
        "messageId": "m:reuse:post",
        "text": "post-boot follow-up",
        "attachments": [],
        "modelSelection": {"provider": "codex", "model": "gpt-5", "instanceId": "codex"},
        "dispatchMode": {"type": "start_immediately"}
    }))?;
    assert!(t_lazy.elapsed() < Duration::from_millis(100));

    // Create a brand-new post-boot live thread thr:live.
    store.dispatch_command(&json!({
        "type": "thread.create",
        "commandId": "create:live",
        "threadId": "thr:live",
        "projectId": "proj:cold",
        "title": "Live",
        "modelSelection": {"provider": "codex", "model": "gpt-5", "instanceId": "codex"},
        "runtimeMode": "full-access",
        "interactionMode": "default"
    }))?;
    store.dispatch_command(&json!({
        "type": "message.dispatch",
        "commandId": "msg:live",
        "threadId": "thr:live",
        "messageId": "m:live",
        "text": "post-boot live run",
        "attachments": [],
        "modelSelection": {"provider": "codex", "model": "gpt-5", "instanceId": "codex"},
        "dispatchMode": {"type": "start_immediately"}
    }))?;

    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let sweep_task = boot.spawn_deferred_sweep(stop_rx);
    assert_eq!(sqlite.flush_deferred_indexes()?, RECOVERY_PARTIAL_INDEXES.len());
    tokio::time::timeout(Duration::from_secs(5), boot.wait_for_sweep()).await?;
    let _ = stop_tx.send(true);
    sweep_task.await?;

    assert_eq!(store.thread_projection("thr:idle")?["runs"][0]["status"], "interrupted");
    let reuse_runs = store.thread_projection("thr:reuse")?["runs"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(reuse_runs.len(), 2);
    assert_eq!(reuse_runs[0]["status"], "interrupted");
    assert!(
        matches!(reuse_runs[1]["status"].as_str(), Some("starting" | "running")),
        "expected post-boot thr:reuse run to survive sweep, got {:?}",
        reuse_runs[1]["status"]
    );
    let live_status = store.thread_projection("thr:live")?["runs"][0]["status"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(
        matches!(live_status.as_str(), "starting" | "running"),
        "expected post-boot thr:live run to survive sweep, got {live_status}"
    );

    store.shutdown_provider().await;
    sqlite.shutdown()?;
    Ok(())
}
