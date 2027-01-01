use std::{path::PathBuf, sync::Arc, time::Duration};

use coop_context_diet::SubagentReceiptGate;
use coop_orchestrator::{OutboxDecision, OutboxEffectType, OutboxStatus};
use coop_primitives::OutboxLane;
use coop_server_runtime::{
    EffectExecutionContext, EffectHandler, EffectOutcome, EffectWorkerConfig, EffectWorkerPool,
    OutboxStore, RuntimeError, effect_worker::BoxEffectFuture,
};
use coop_sqlite::SqliteKernel;
use tokio::sync::{Notify, Semaphore, watch};
use tokio::time::timeout;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
const LIMIT: Duration = Duration::from_secs(10);

struct Home(PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fixture() -> TestResult<(Home, Arc<OutboxStore>)> {
    let path = std::env::temp_dir().join(format!("lanes-{:032x}", rand::random::<u128>()));
    std::fs::create_dir(&path)?;
    let home = Home(path);
    let db = SqliteKernel::open(&home.0.join("state.sqlite"))?;
    Ok((home, Arc::new(OutboxStore::new(Arc::new(db)))))
}

fn enqueue(
    store: &OutboxStore,
    id: &str,
    thread: &str,
    effect_type: OutboxEffectType,
) -> TestResult {
    store.enqueue(
        id,
        &OutboxDecision {
            effect_id: id.into(),
            thread_id: thread.into(),
            effect_type,
            payload: serde_json::json!({}),
        },
        1,
    )?;
    Ok(())
}

struct Blocked {
    started: Semaphore,
    control: Notify,
    release: watch::Receiver<bool>,
}

impl EffectHandler for Blocked {
    fn execute<'a>(&'a self, ctx: EffectExecutionContext) -> BoxEffectFuture<'a> {
        Box::pin(async move {
            if ctx.effect.effect_type.lane() == OutboxLane::Control {
                self.control.notify_one();
            } else {
                self.started.add_permits(1);
                let _ = self.release.clone().wait_for(|open| *open).await;
            }
            Ok(EffectOutcome::Succeeded)
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn provider_control_bypasses_full_primary_title_and_housekeeping_lanes() -> TestResult {
    use OutboxEffectType::*;
    let (_home, store) = fixture()?;
    let (release, gate) = watch::channel(false);
    let handler = Arc::new(Blocked {
        started: Semaphore::new(0),
        control: Notify::new(),
        release: gate,
    });
    let pool = EffectWorkerPool::for_providers(
        store.clone(),
        Arc::new(SubagentReceiptGate::default()),
        handler.clone(),
        EffectWorkerConfig::default(),
    );
    for (kind, count) in [
        (ProviderTurnStart, 20),
        (ThreadTitleGenerate, 3),
        (CheckpointCapture, 4),
    ] {
        for idx in 0..count {
            enqueue(
                &store,
                &format!("{kind:?}-{idx}"),
                &format!("t-{idx}"),
                kind,
            )?;
        }
    }
    pool.start();
    timeout(LIMIT, handler.started.acquire_many(27))
        .await??
        .forget();
    enqueue(&store, "respond", "t-0", RuntimeRequestRespond)?;
    pool.notify_lane(OutboxLane::Control, usize::MAX);
    timeout(LIMIT, handler.control.notified()).await?;
    assert_eq!(
        store
            .list_rows()?
            .iter()
            .filter(|row| row.status == OutboxStatus::Running
                && row.effect_type.lane() != OutboxLane::Control)
            .count(),
        27
    );
    release.send_replace(true);
    timeout(LIMIT, pool.drain()).await??;
    timeout(LIMIT, pool.shutdown()).await?;
    let rows = store.list_rows()?;
    assert_eq!(rows.len(), 28);
    assert!(
        rows.iter()
            .all(|row| row.status == OutboxStatus::Succeeded && row.attempt_count == 1)
    );
    Ok(())
}

struct Faults;
impl EffectHandler for Faults {
    fn execute<'a>(&'a self, ctx: EffectExecutionContext) -> BoxEffectFuture<'a> {
        Box::pin(async move {
            match ctx.effect.effect_id.as_str() {
                "panic" => panic!("test handler panic"),
                "error" => Err(RuntimeError::Effect {
                    effect: ctx.effect.effect_id,
                    reason: "test error".into(),
                }),
                "cancel" => Ok(EffectOutcome::Cancelled),
                _ => Ok(EffectOutcome::Succeeded),
            }
        })
    }
}

#[tokio::test]
async fn single_slot_recovers_from_handler_panic_error_and_cancellation() -> TestResult {
    let (_home, store) = fixture()?;
    for id in ["panic", "error", "cancel", "last"] {
        enqueue(&store, id, "thread", OutboxEffectType::ProviderTurnStart)?;
    }
    let pool = EffectWorkerPool::new(
        store.clone(),
        Arc::new(SubagentReceiptGate::default()),
        Arc::new(Faults),
        EffectWorkerConfig {
            concurrency: 1,
            ..Default::default()
        },
    );
    pool.start();
    timeout(LIMIT, pool.drain()).await??;
    timeout(LIMIT, pool.shutdown()).await?;
    let rows = store.list_rows()?;
    assert_eq!(
        rows.iter().map(|row| row.status).collect::<Vec<_>>(),
        [
            OutboxStatus::Failed,
            OutboxStatus::Failed,
            OutboxStatus::Cancelled,
            OutboxStatus::Succeeded
        ]
    );
    for row in rows {
        assert_eq!(row.attempt_count, 1);
        assert!(row.lease_owner.is_none());
    }
    Ok(())
}
