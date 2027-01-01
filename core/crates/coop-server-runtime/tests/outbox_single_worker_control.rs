use std::error::Error;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use coop_context_diet::SubagentReceiptGate;
use coop_orchestrator::{OutboxDecision, OutboxEffectType, OutboxRow, OutboxStatus};
use coop_server_runtime::{
    EffectExecutionContext, EffectHandler, EffectOutcome, EffectWorkerConfig, EffectWorkerPool,
    OutboxStore, RuntimeError, effect_worker::BoxEffectFuture,
};
use coop_sqlite::SqliteKernel;
use serde_json::json;
use tokio::sync::{mpsc, watch};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const NOW: i64 = 1_000;
const FUTURE_HOUR_MS: i64 = NOW + 3_600_000;
const TIMEOUT: Duration = Duration::from_secs(5);

struct TempSqliteDir(PathBuf);

impl TempSqliteDir {
    fn new(tag: &str) -> TestResult<Self> {
        let path = std::env::temp_dir().join(format!(
            "coop-rt-{tag}-{}-{:016x}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&path)?;
        Ok(Self(path))
    }

    fn db_path(&self) -> PathBuf {
        self.0.join("statev2.sqlite")
    }
}

impl Drop for TempSqliteDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn open_store(dir: &TempSqliteDir) -> TestResult<Arc<OutboxStore>> {
    let kernel = SqliteKernel::open(&dir.db_path())?;
    Ok(Arc::new(OutboxStore::new(Arc::new(kernel))))
}

fn enqueue(
    store: &OutboxStore,
    effect_id: &str,
    thread_id: &str,
    effect_type: OutboxEffectType,
    available_at_ms: i64,
) -> TestResult {
    store.enqueue(
        effect_id,
        &OutboxDecision {
            effect_id: effect_id.to_owned(),
            thread_id: thread_id.to_owned(),
            effect_type,
            payload: json!({ "effectId": effect_id }),
        },
        available_at_ms,
    )?;
    Ok(())
}

fn find_row<'a>(rows: &'a [OutboxRow], effect_id: &str) -> TestResult<&'a OutboxRow> {
    rows.iter()
        .find(|row| row.effect_id == effect_id)
        .ok_or_else(|| format!("missing outbox row `{effect_id}`").into())
}

async fn recv_within(
    rx: &mut mpsc::UnboundedReceiver<(String, String)>,
    label: &str,
) -> TestResult<(String, String)> {
    tokio::time::timeout(TIMEOUT, rx.recv())
        .await
        .map_err(|_| format!("timed out waiting for {label}"))?
        .ok_or_else(|| format!("channel closed waiting for {label}").into())
}

struct BlockingPrimaryHandler {
    primary_entered_tx: mpsc::UnboundedSender<(String, String)>,
    control_entered_tx: mpsc::UnboundedSender<(String, String)>,
    release_primary_rx: watch::Receiver<bool>,
    primary_cancelled: AtomicBool,
}

impl EffectHandler for BlockingPrimaryHandler {
    fn execute<'a>(&'a self, ctx: EffectExecutionContext) -> BoxEffectFuture<'a> {
        Box::pin(async move {
            let entry = (ctx.effect.effect_id.clone(), ctx.worker_id.clone());
            match ctx.effect.effect_type {
                OutboxEffectType::ProviderTurnInterrupt
                | OutboxEffectType::RuntimeRequestRespond
                | OutboxEffectType::DelegatedTasksStop
                | OutboxEffectType::ProviderSessionDetach
                | OutboxEffectType::ProviderThreadRollback => {
                    let _ = self.control_entered_tx.send(entry);
                    Ok(EffectOutcome::Succeeded)
                }
                _ => {
                    let _ = self.primary_entered_tx.send(entry);
                    let mut release_rx = self.release_primary_rx.clone();
                    let mut cancel_rx = ctx.cancel_rx.clone();
                    tokio::select! {
                        res = release_rx.wait_for(|released| *released) => {
                            if res.is_ok() {
                                Ok(EffectOutcome::Succeeded)
                            } else {
                                Ok(EffectOutcome::Cancelled)
                            }
                        }
                        res = cancel_rx.wait_for(|cancelled| *cancelled) => {
                            if res.is_ok() {
                                self.primary_cancelled.store(true, Ordering::SeqCst);
                            }
                            Ok(EffectOutcome::Cancelled)
                        }
                    }
                }
            }
        })
    }
}

type WorkerHarness = (
    Arc<BlockingPrimaryHandler>,
    mpsc::UnboundedReceiver<(String, String)>,
    mpsc::UnboundedReceiver<(String, String)>,
    watch::Sender<bool>,
);

fn build_harness() -> WorkerHarness {
    let (primary_entered_tx, primary_entered_rx) = mpsc::unbounded_channel();
    let (control_entered_tx, control_entered_rx) = mpsc::unbounded_channel();
    let (release_primary_tx, release_primary_rx) = watch::channel(false);
    let handler = Arc::new(BlockingPrimaryHandler {
        primary_entered_tx,
        control_entered_tx,
        release_primary_rx,
        primary_cancelled: AtomicBool::new(false),
    });
    (
        handler,
        primary_entered_rx,
        control_entered_rx,
        release_primary_tx,
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrency_one_consumes_control_while_primary_is_blocked() -> TestResult {
    let dir = TempSqliteDir::new("single-worker-control")?;
    let store = open_store(&dir)?;
    enqueue(
        &store,
        "primary-1",
        "thr-1",
        OutboxEffectType::ProviderTurnStart,
        NOW,
    )?;

    let (handler, mut primary_rx, mut control_rx, release_primary_tx) = build_harness();
    let pool = EffectWorkerPool::with_clock(
        Arc::clone(&store),
        Arc::new(SubagentReceiptGate::default()),
        handler,
        EffectWorkerConfig {
            concurrency: 1,
            worker_prefix: String::from("w1"),
            ..Default::default()
        },
        Arc::new(|| NOW),
    );
    pool.start();

    let (p1_id, p1_worker) = recv_within(&mut primary_rx, "primary-1").await?;
    assert_eq!(p1_id, "primary-1");
    assert_eq!(p1_worker, "w1-0");

    enqueue(
        &store,
        "primary-2",
        "thr-2",
        OutboxEffectType::ProviderTurnStart,
        NOW,
    )?;
    enqueue(
        &store,
        "ctrl-interrupt",
        "thr-1",
        OutboxEffectType::ProviderTurnInterrupt,
        NOW,
    )?;
    enqueue(
        &store,
        "ctrl-respond",
        "thr-1",
        OutboxEffectType::RuntimeRequestRespond,
        NOW,
    )?;
    pool.notify_available();

    let (c1_id, c1_worker) = recv_within(&mut control_rx, "ctrl-interrupt").await?;
    assert_eq!(c1_id, "ctrl-interrupt");
    assert_eq!(c1_worker, "w1-1");
    let (c2_id, c2_worker) = recv_within(&mut control_rx, "ctrl-respond").await?;
    assert_eq!(c2_id, "ctrl-respond");
    assert_eq!(c2_worker, "w1-1");

    // ctrl-respond shares (thr-1, Control), so its claim proves ctrl-interrupt settled in SQLite.
    assert!(primary_rx.try_recv().is_err());
    let mid_rows = store.list_rows()?;
    assert_eq!(
        find_row(&mid_rows, "primary-1")?.status,
        OutboxStatus::Running
    );
    assert_eq!(
        find_row(&mid_rows, "primary-2")?.status,
        OutboxStatus::Pending
    );
    assert_eq!(
        find_row(&mid_rows, "ctrl-interrupt")?.status,
        OutboxStatus::Succeeded
    );

    let _ = release_primary_tx.send(true);
    let (p2_id, p2_worker) = recv_within(&mut primary_rx, "primary-2").await?;
    assert_eq!(p2_id, "primary-2");
    assert_eq!(p2_worker, "w1-0");

    tokio::time::timeout(TIMEOUT, pool.drain()).await??;
    tokio::time::timeout(TIMEOUT, pool.shutdown()).await?;

    let final_rows = store.list_rows()?;
    assert_eq!(final_rows.len(), 4);
    assert!(
        final_rows
            .iter()
            .all(|row| row.status == OutboxStatus::Succeeded && row.attempt_count == 1)
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrency_one_shutdown_wakes_blocked_primary_control_and_drain() -> TestResult {
    let dir = TempSqliteDir::new("single-worker-shutdown")?;
    let store = open_store(&dir)?;
    enqueue(
        &store,
        "primary-blocked",
        "thr-1",
        OutboxEffectType::ProviderTurnStart,
        NOW,
    )?;

    let (handler, mut primary_rx, mut control_rx, release_primary_tx) = build_harness();
    let pool = EffectWorkerPool::with_clock(
        Arc::clone(&store),
        Arc::new(SubagentReceiptGate::default()),
        handler.clone(),
        EffectWorkerConfig {
            concurrency: 1,
            worker_prefix: String::from("shut"),
            ..Default::default()
        },
        Arc::new(|| NOW),
    );
    pool.start();

    let (p_id, p_worker) = recv_within(&mut primary_rx, "primary-blocked").await?;
    assert_eq!(p_id, "primary-blocked");
    assert_eq!(p_worker, "shut-0");

    enqueue(
        &store,
        "ctrl-ready",
        "thr-1",
        OutboxEffectType::DelegatedTasksStop,
        NOW,
    )?;
    enqueue(
        &store,
        "ctrl-delayed",
        "thr-1",
        OutboxEffectType::RuntimeRequestRespond,
        FUTURE_HOUR_MS,
    )?;
    enqueue(
        &store,
        "primary-queued",
        "thr-2",
        OutboxEffectType::ProviderTurnStart,
        NOW,
    )?;
    pool.notify_available();

    let (c_id, c_worker) = recv_within(&mut control_rx, "ctrl-ready").await?;
    assert_eq!(c_id, "ctrl-ready");
    assert_eq!(c_worker, "shut-1");

    // Shutdown must wake the blocked Primary via cancel_rx, the control worker, and drain().
    let (drain_res, _) = tokio::time::timeout(TIMEOUT, async {
        tokio::join!(pool.drain(), pool.shutdown())
    })
    .await?;
    assert!(matches!(
        drain_res,
        Err(RuntimeError::Effect { ref effect, .. }) if effect == "drain"
    ));
    assert!(handler.primary_cancelled.load(Ordering::SeqCst));
    drop(release_primary_tx);

    let rows = store.list_rows()?;
    assert_eq!(
        find_row(&rows, "primary-blocked")?.status,
        OutboxStatus::Cancelled
    );
    assert_eq!(
        find_row(&rows, "ctrl-ready")?.status,
        OutboxStatus::Succeeded
    );
    assert_eq!(
        find_row(&rows, "ctrl-delayed")?.status,
        OutboxStatus::Pending
    );
    assert_eq!(
        find_row(&rows, "primary-queued")?.status,
        OutboxStatus::Pending
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrency_one_shutdown_wakes_workers_sleeping_on_future_deadlines() -> TestResult {
    let dir = TempSqliteDir::new("single-worker-idle-wake")?;
    let store = open_store(&dir)?;
    enqueue(
        &store,
        "primary-future",
        "thr-1",
        OutboxEffectType::ProviderTurnStart,
        FUTURE_HOUR_MS,
    )?;
    enqueue(
        &store,
        "ctrl-future",
        "thr-1",
        OutboxEffectType::ProviderTurnInterrupt,
        FUTURE_HOUR_MS,
    )?;

    let (handler, mut primary_rx, mut control_rx, release_primary_tx) = build_harness();
    let pool = EffectWorkerPool::with_clock(
        Arc::clone(&store),
        Arc::new(SubagentReceiptGate::default()),
        handler,
        EffectWorkerConfig {
            concurrency: 1,
            worker_prefix: String::from("wake"),
            ..Default::default()
        },
        Arc::new(|| NOW),
    );
    pool.start();
    tokio::time::timeout(TIMEOUT, pool.drain()).await??;
    tokio::time::timeout(TIMEOUT, pool.shutdown()).await?;
    drop(release_primary_tx);

    assert!(primary_rx.try_recv().is_err());
    assert!(control_rx.try_recv().is_err());
    let rows = store.list_rows()?;
    assert_eq!(
        find_row(&rows, "primary-future")?.status,
        OutboxStatus::Pending
    );
    assert_eq!(
        find_row(&rows, "ctrl-future")?.status,
        OutboxStatus::Pending
    );
    Ok(())
}
