use super::*;
use crate::ws_rpc_settings::SettingsStore;
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_server_runtime::CommitCommandInput;
use coop_sqlite::SqliteKernel;
use serde_json::Value;
use std::path::PathBuf;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;
const PAST: &str = "2020-01-02T00:00:00Z";
const FUTURE: &str = "2099-01-01T00:00:00Z";
const LATER: &str = "2099-02-01T00:00:00Z";

struct Home(PathBuf);

impl Home {
    fn new() -> TestResult<Self> {
        let path =
            std::env::temp_dir().join(format!("usage-limit-{:032x}", rand::random::<u128>()));
        std::fs::create_dir(&path)?;
        Ok(Self(path))
    }

    fn open(&self, auto: bool, snooze: bool) -> TestResult<Arc<ShellStore>> {
        let kernel = SqliteKernel::open(&self.0.join("test.sqlite"))?;
        let store = Arc::new(ShellStore::new(Arc::new(kernel), self.0.clone()));
        store.allow_unattached_runs();
        let settings = SettingsStore::open(&self.0);
        settings
            .apply_patch(&json!({"autoResumeLimitedThreads":auto,"snoozeLimitedThreads":snooze}))?;
        store
            .settings
            .set(Arc::new(settings))
            .map_err(|_| "settings already installed")?;
        Ok(store)
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// Commit through the same asynchronous observer, projection and receipt path as provider events.
async fn fail(store: &Arc<ShellStore>, tid: &str, reset: &str) -> TestResult {
    store.dispatch_command(
        &json!({"type":"thread.create","threadId":tid,"projectId":"p",
        "title":"Limited","commandId":format!("create-{tid}")}),
    )?;
    store.dispatch_command(&json!({"type":"message.dispatch","threadId":tid,
        "commandId":tid,"messageId":tid,"text":"start","attachments":[],
        "dispatchMode":{"type":"start_immediately"}}))?;
    let mut run = store.thread_projection(tid)?["runs"][0].clone();
    let now = "2020-01-01T00:00:00Z";
    let failure =
        json!({"class":"usage_limit","resetAt":reset,"message":"limited","retryable":true});
    run["status"] = json!("failed");
    run["completedAt"] = json!(now);
    run["failure"] = failure.clone();
    let event = |ty: &str, payload: Value| OrchestrationDomainEvent {
        base: EventBase {
            id: format!("{tid}:{ty}"),
            thread_id: tid.into(),
            run_id: run["id"].as_str().map(str::to_owned),
            node_id: run["rootNodeId"].as_str().map(str::to_owned),
            driver: Some("codex".into()),
            provider_instance_id: Some("codex".into()),
            raw_event_id: None,
            occurred_at: now.into(),
        },
        event_type: ty.into(),
        payload,
    };
    store.worker_sink().commit_command(CommitCommandInput {
        command_id:format!("failed-{tid}"),command_type:"provider.event".into(),
        aggregate_kind:"thread".into(),aggregate_id:tid.into(),occurred_at:now.into(),
        actor_kind:"provider".into(),effects:vec![],cancel_outbox:None,barrier_threads:vec![],
        events:vec![event("run.updated",run.clone()),event("turn-item.updated",json!({
            "id":format!("err-{tid}"),"threadId":tid,"runId":run["id"],"nodeId":run["rootNodeId"],
            "providerThreadId":run["providerThreadId"],"type":"error","status":"failed",
            "ordinal":2,"updatedAt":now,"failure":failure
        }))],
    }).await?;
    Ok(())
}

fn choose(store: &ShellStore, tid: &str, reset: &str, auto: bool) -> TestResult {
    store.dispatch_command(&json!({"type":"thread.metadata.update","threadId":tid,
    "commandId":format!("choice-{tid}-{auto}"),"limitRecovery":{
        "runId":format!("run:{tid}"),"resetAt":reset,"autoResume":auto
    }}))?;
    Ok(())
}

#[tokio::test]
async fn defaults_materialize_and_manual_cancellation_survives_restart() -> TestResult {
    let home = Home::new()?;
    let store = home.open(true, true)?;
    fail(&store, "a", FUTURE).await?;
    assert!(store.reconcile_limits()?.is_some());
    let p = store.thread_projection("a")?;
    assert_eq!(p["thread"]["limitRecovery"]["autoResume"], true);
    assert_eq!(p["thread"]["snoozedUntil"], FUTURE);
    choose(&store, "a", FUTURE, false)?;
    assert_eq!(store.reconcile_limits()?, None);
    drop(store);
    let reopened = home.open(true, true)?;
    assert_eq!(reopened.reconcile_limits()?, None);
    let t = &reopened.thread_projection("a")?["thread"];
    assert_eq!(t["limitRecovery"]["autoResume"], false);
    assert_eq!(t["snoozedUntil"], FUTURE);
    Ok(())
}

#[tokio::test]
async fn snooze_only_never_dispatches_and_opt_out_wins_before_worker_runs() -> TestResult {
    let home = Home::new()?;
    let store = home.open(false, true)?;
    fail(&store, "a", FUTURE).await?;
    assert_eq!(store.reconcile_limits()?, None);
    let t = &store.thread_projection("a")?["thread"];
    assert_eq!(t["snoozedUntil"], FUTURE);
    assert_eq!(t["limitRecovery"]["autoResume"], false);
    store
        .settings
        .get()
        .ok_or("settings")?
        .apply_patch(&json!({"autoResumeLimitedThreads":true}))?;
    fail(&store, "b", PAST).await?;
    choose(&store, "b", PAST, false)?;
    assert_eq!(store.reconcile_limits()?, None);
    assert_eq!(
        store.thread_projection("b")?["runs"]
            .as_array()
            .ok_or("runs")?
            .len(),
        1
    );
    Ok(())
}

#[tokio::test]
async fn earlier_deadline_replaces_later_and_respects_manual_snooze() -> TestResult {
    let home = Home::new()?;
    let store = home.open(true, false)?;
    fail(&store, "late", LATER).await?;
    let late = store.reconcile_limits()?.ok_or("missing later deadline")?;
    fail(&store, "early", FUTURE).await?;
    let early = store
        .reconcile_limits()?
        .ok_or("missing earlier deadline")?;
    assert!(early < late);
    store.dispatch_command(
        &json!({"type":"thread.snooze","threadId":"early","commandId":"nap",
        "snoozedUntil":LATER}),
    )?;
    assert_eq!(store.reconcile_limits()?, Some(late));
    store.dispatch_command(
        &json!({"type":"thread.unsnooze","threadId":"early","commandId":"wake"}),
    )?;
    assert_eq!(store.reconcile_limits()?, Some(early));
    store.dispatch_command(
        &json!({"type":"thread.archive","threadId":"early","commandId":"archive"}),
    )?;
    assert_eq!(store.reconcile_limits()?, Some(late));
    Ok(())
}

#[tokio::test]
async fn overdue_explicit_choices_dispatch_once_after_restart_with_defaults_off() -> TestResult {
    let home = Home::new()?;
    let store = home.open(false, false)?;
    for id in ["a", "b", "c"] {
        fail(&store, id, PAST).await?;
    }
    assert_eq!(store.reconcile_limits()?, None);
    for id in ["a", "b"] {
        choose(&store, id, PAST, true)?;
    }
    drop(store);
    let store = home.open(false, false)?;
    assert_eq!(store.reconcile_limits()?, None);
    assert_eq!(store.reconcile_limits()?, None);
    for id in ["a", "b"] {
        let p = store.thread_projection(id)?;
        let runs = p["runs"].as_array().ok_or("runs")?;
        assert_eq!(runs.len(), 2);
        assert_eq!(
            runs[1]["usageLimitContinuationOfRunId"],
            format!("run:{id}")
        );
        assert_eq!(runs[1]["status"], "starting");
    }
    assert_eq!(
        store.thread_projection("c")?["runs"]
            .as_array()
            .ok_or("runs")?
            .len(),
        1
    );
    Ok(())
}

#[tokio::test]
async fn defaults_recover_only_valid_current_failures_and_use_the_partial_index() -> TestResult {
    let home = Home::new()?;
    let store = home.open(true, true)?;
    fail(&store, "valid", PAST).await?;
    fail(&store, "invalid", "no timestamp").await?;
    fail(&store, "stale", "2019-01-01T00:00:00Z").await?;
    fail(&store, "settled", PAST).await?;
    store.dispatch_command(
        &json!({"type":"thread.settle","threadId":"settled","commandId":"settle"}),
    )?;
    assert_eq!(store.reconcile_limits()?, None);
    let resumed = store.thread_projection("valid")?;
    assert_eq!(
        resumed["runs"][1]["usageLimitContinuationOfRunId"],
        "run:valid"
    );
    assert!(resumed["thread"]["snoozedUntil"].is_null());
    for tid in ["invalid", "stale", "settled"] {
        assert_eq!(
            store.thread_projection(tid)?["runs"]
                .as_array()
                .ok_or("runs")?
                .len(),
            1
        );
    }
    let plan = store.sqlite.read(|db| {
        let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {NEXT}"))?;
        Ok(stmt
            .query_map((0, ""), |r| r.get::<_, String>(3))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .join("\n"))
    })?;
    assert!(plan.contains("turn_items_usage_limit_idx"), "{plan}");
    Ok(())
}

#[tokio::test]
async fn timer_resumes_after_real_reset_without_another_commit() -> TestResult {
    let home = Home::new()?;
    let store = home.open(true, false)?;
    let reset = store.sqlite.read(|db| {
        Ok(db.query_row(
            "SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now','+2 seconds')",
            [],
            |r| r.get::<_, String>(0),
        )?)
    })?;
    fail(&store, "timer", &reset).await?;
    let due = store.reconcile_limits()?.ok_or("missing timer deadline")?;
    let mut events = store.event_sink().subscribe_thread("timer");
    store.start_limit_recovery();
    let created = tokio::time::timeout(Duration::from_secs(10), events.recv()).await??;
    assert!(wall_ms() >= due);
    assert_eq!(
        created.command_id.as_deref(),
        Some(command_id("resume", "run:timer").as_str())
    );
    assert_eq!(
        store.thread_projection("timer")?["runs"][1]["status"],
        "starting"
    );
    Ok(())
}

#[tokio::test]
async fn worker_rechecks_on_wake_and_does_not_duplicate_dispatch() -> TestResult {
    let home = Home::new()?;
    let store = home.open(false, false)?;
    fail(&store, "w", PAST).await?;
    choose(&store, "w", PAST, true)?;
    store.dispatch_command(
        &json!({"type":"thread.snooze","threadId":"w","commandId":"nap",
        "snoozedUntil":FUTURE}),
    )?;
    assert!(store.reconcile_limits()?.is_some());
    store.start_limit_recovery();
    store.start_limit_recovery();
    let mut events = store.event_sink().subscribe_thread("w");
    store.dispatch_command(&json!({"type":"thread.unsnooze","threadId":"w","commandId":"wake"}))?;
    store.wake_limit_recovery();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if events.recv().await?.event.event_type == "run.created" {
                return Ok::<_, tokio::sync::broadcast::error::RecvError>(());
            }
        }
    })
    .await??;
    store.wake_limit_recovery();
    assert_eq!(store.reconcile_limits()?, None);
    assert_eq!(
        store.thread_projection("w")?["runs"]
            .as_array()
            .ok_or("runs")?
            .len(),
        2
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn idle_wait_has_no_timer_and_notifications_are_retained() {
    let wake = Notify::new();
    let mut idle = std::pin::pin!(wait(&wake, None));
    tokio::select! {
        biased;
        _ = &mut idle => panic!("idle worker woke without a notification"),
        _ = tokio::time::advance(Duration::from_secs(86400)) => {}
    }
    wake.notify_one();
    idle.await;
    let start = Instant::now();
    wake.notify_one();
    wait(&wake, Some(wall_ms() + 60000)).await;
    assert_eq!(Instant::now(), start);
    wait(&wake, Some(wall_ms() + 60000)).await;
    assert!(start.elapsed() >= Duration::from_secs(59));
}
