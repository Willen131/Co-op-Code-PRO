use std::{path::PathBuf, sync::Arc};

use coop_context_diet::SubagentReceiptGate;
use coop_orchestrator::{ClaimPlanOptions, OutboxDecision, OutboxEffectType, OutboxStatus};
use coop_server_runtime::{
    EffectExecutionContext, EffectHandler, EffectOutcome, EffectWorkerConfig, EffectWorkerPool,
    OutboxStore, effect_worker::BoxEffectFuture,
};
use coop_sqlite::SqliteKernel;
use parking_lot::Mutex;
use serde_json::json;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
const NOW: i64 = 1_000;
const RETRY_AT: i64 = 11_000;

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fixture() -> TestResult<(TempDir, OutboxStore)> {
    let path = std::env::temp_dir().join(format!("coop-lanes-{:032x}", rand::random::<u128>()));
    std::fs::create_dir(&path)?;
    let dir = TempDir(path);
    let kernel = SqliteKernel::open(&dir.0.join("statev2.sqlite"))?;
    Ok((dir, OutboxStore::new(Arc::new(kernel))))
}

fn enqueue(
    store: &OutboxStore,
    id: &str,
    thread: &str,
    effect_type: OutboxEffectType,
    available_at: i64,
) -> TestResult {
    store.enqueue(
        id,
        &OutboxDecision {
            effect_id: id.into(),
            thread_id: thread.into(),
            effect_type,
            payload: json!({ "id": id }),
        },
        available_at,
    )?;
    Ok(())
}

fn options(now_ms: i64) -> ClaimPlanOptions {
    ClaimPlanOptions {
        now_ms,
        concurrency: 2,
        ..Default::default()
    }
}

fn claim(store: &OutboxStore, id: &str, now_ms: i64) -> TestResult {
    assert!(store.has_claimable_now(options(now_ms))?);
    let row = store
        .claim_next("owner", options(now_ms))?
        .ok_or("missing claim")?;
    assert_eq!(row.effect_id, id);
    assert_eq!(row.status, OutboxStatus::Running);
    assert_eq!(row.payload["id"], id);
    Ok(())
}

fn assert_blocked(store: &OutboxStore, now_ms: i64) -> TestResult {
    assert!(!store.has_claimable_now(options(now_ms))?);
    assert!(store.claim_next("other", options(now_ms))?.is_none());
    Ok(())
}

#[derive(Default)]
struct Recorder(Mutex<Vec<String>>);

struct Saturated {
    entered: tokio::sync::Semaphore,
    release: tokio::sync::Semaphore,
    interrupted: tokio::sync::Notify,
}

impl EffectHandler for Saturated {
    fn execute<'a>(&'a self, ctx: EffectExecutionContext) -> BoxEffectFuture<'a> {
        Box::pin(async move {
            if ctx.effect.effect_type == OutboxEffectType::ProviderTurnInterrupt {
                self.interrupted.notify_one();
            } else {
                self.entered.add_permits(1);
                if let Ok(permit) = self.release.acquire().await {
                    permit.forget();
                }
            }
            Ok(EffectOutcome::Succeeded)
        })
    }
}

#[tokio::test]
async fn interrupt_runs_while_all_general_workers_are_busy() -> TestResult {
    let (_dir, store) = fixture()?;
    for id in ["thread-a", "thread-b"] {
        enqueue(&store, id, id, OutboxEffectType::ProviderTurnStart, NOW)?;
    }
    let handler = Arc::new(Saturated {
        entered: tokio::sync::Semaphore::new(0),
        release: tokio::sync::Semaphore::new(0),
        interrupted: tokio::sync::Notify::new(),
    });
    let pool = EffectWorkerPool::with_clock(
        Arc::new(store.clone()),
        Arc::new(SubagentReceiptGate::default()),
        handler.clone(),
        EffectWorkerConfig {
            concurrency: 2,
            ..Default::default()
        },
        Arc::new(|| NOW),
    );
    pool.start();
    handler.entered.acquire_many(2).await?.forget();
    enqueue(
        &store,
        "stop",
        "thread-a",
        OutboxEffectType::ProviderTurnInterrupt,
        NOW,
    )?;
    pool.notify_available();
    let interrupted = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        handler.interrupted.notified(),
    )
    .await;
    handler.release.add_permits(2);
    pool.drain().await?;
    pool.shutdown().await;
    interrupted?;
    Ok(())
}

impl EffectHandler for Recorder {
    fn execute<'a>(&'a self, ctx: EffectExecutionContext) -> BoxEffectFuture<'a> {
        Box::pin(async move {
            self.0.lock().push(ctx.effect.effect_id);
            Ok(EffectOutcome::Succeeded)
        })
    }
}

#[tokio::test]
async fn control_executes_while_primary_and_housekeeping_are_running_or_backing_off() -> TestResult
{
    use OutboxEffectType::*;

    for retry in ["start", "capture"] {
        let (_dir, store) = fixture()?;
        enqueue(&store, "start", "t", ProviderTurnStart, 20)?;
        enqueue(&store, "capture", "t", CheckpointCapture, 10)?;
        claim(&store, "start", NOW)?;
        claim(&store, "capture", NOW)?;
        store.retry_fenced(retry, "owner", 1, NOW, RETRY_AT, "backoff")?;
        enqueue(&store, "steer", "t", ProviderTurnSteer, 30)?;
        enqueue(&store, "cleanup", "t", TerminalCleanup, 40)?;
        assert_blocked(&store, NOW)?;
        let blocked = store.list_rows()?;

        // Reverse availability within Control to distinguish row order from age.
        enqueue(&store, "title", "t", ThreadTitleGenerate, 1)?;
        enqueue(&store, "interrupt", "t", ProviderTurnInterrupt, 300)?;
        enqueue(&store, "respond", "t", RuntimeRequestRespond, 200)?;
        enqueue(&store, "stop", "t", DelegatedTasksStop, 100)?;
        let recorder = Arc::new(Recorder::default());
        let pool = EffectWorkerPool::with_clock(
            Arc::new(store.clone()),
            Arc::new(SubagentReceiptGate::default()),
            recorder.clone(),
            EffectWorkerConfig {
                concurrency: 1,
                ..Default::default()
            },
            Arc::new(|| NOW),
        );
        pool.start();
        let drained = pool.drain().await;
        pool.shutdown().await;
        drained?;

        // The extra control consumer runs concurrently with the title worker.
        // Claim priority is checked separately below, before either worker runs.
        let executed = recorder.0.lock().clone();
        assert_eq!(executed.iter().filter(|id| *id == "title").count(), 1);
        assert_eq!(
            executed.iter().map(String::as_str).filter(|id| *id != "title").collect::<Vec<_>>(),
            ["interrupt", "respond", "stop"]
        );
        let rows = store.list_rows()?;
        assert!(rows.starts_with(&blocked));
        assert_eq!(rows.len(), blocked.len() + 4);
        assert!(
            rows[blocked.len()..]
                .iter()
                .all(|row| { row.status == OutboxStatus::Succeeded && row.attempt_count == 1 })
        );
        assert_blocked(&store, RETRY_AT - 1)?;
        claim(&store, retry, RETRY_AT)?;
    }
    Ok(())
}

#[test]
fn ready_heads_follow_lane_priority_and_share_the_title_quota() -> TestResult {
    use OutboxEffectType::*;

    let (_dir, store) = fixture()?;
    enqueue(&store, "title", "t", ThreadTitleGenerate, 10)?;
    enqueue(&store, "other-title", "other", ThreadTitleGenerate, 15)?;
    enqueue(&store, "cleanup", "t", AttachmentCleanup, 20)?;
    enqueue(&store, "start", "t", ProviderTurnStart, 30)?;
    enqueue(&store, "stop", "t", DelegatedTasksStop, 40)?;
    for id in ["stop", "start", "cleanup", "title"] {
        claim(&store, id, NOW)?;
    }
    assert_blocked(&store, NOW)?;
    store.succeed_fenced("title", "owner", 1, NOW)?;
    claim(&store, "other-title", NOW)
}

#[test]
fn control_backoff_and_lease_block_only_the_same_threads_control_tail() -> TestResult {
    use OutboxEffectType::*;

    let (_dir, store) = fixture()?;
    enqueue(&store, "interrupt", "t", ProviderTurnInterrupt, 10)?;
    claim(&store, "interrupt", NOW)?;
    store.retry_fenced("interrupt", "owner", 1, NOW, RETRY_AT, "backoff")?;
    enqueue(&store, "respond", "t", RuntimeRequestRespond, 5)?;
    enqueue(&store, "start", "t", ProviderTurnStart, 10)?;
    enqueue(&store, "stop", "other", DelegatedTasksStop, 20)?;
    claim(&store, "stop", NOW)?;
    claim(&store, "start", NOW)?;
    assert_blocked(&store, RETRY_AT - 1)?;
    claim(&store, "interrupt", RETRY_AT)?;
    assert_blocked(&store, RETRY_AT)?;
    store.succeed_fenced("interrupt", "owner", 2, RETRY_AT)?;
    claim(&store, "respond", RETRY_AT)
}
