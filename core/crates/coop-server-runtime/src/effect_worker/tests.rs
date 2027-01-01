use super::*;
use coop_orchestrator::OutboxStatus;
use coop_sqlite::SqliteKernel;
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::time::timeout;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
const LIMIT: Duration = Duration::from_secs(5);
const TTL: i64 = 3_000;

struct Home(PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fixture(ids: &[&str]) -> TestResult<(Home, OutboxStore)> {
    let path = std::env::temp_dir().join(format!("slots-{:032x}", rand::random::<u128>()));
    std::fs::create_dir(&path)?;
    let home = Home(path);
    let db = SqliteKernel::open(&home.0.join("state.sqlite"))?;
    let store = OutboxStore::with_lease_ttl(Arc::new(db), TTL);
    for id in ids {
        store.enqueue(
            id,
            &OutboxDecision {
                effect_id: (*id).to_owned(),
                thread_id: (*id).to_owned(),
                effect_type: OutboxEffectType::ProviderTurnStart,
                payload: json!({}),
            },
            0,
        )?;
    }
    Ok((home, store))
}

struct Blocked {
    entered: Semaphore,
    release: Semaphore,
}

impl EffectHandler for Blocked {
    fn execute<'a>(&'a self, mut ctx: EffectExecutionContext) -> BoxEffectFuture<'a> {
        Box::pin(async move {
            self.entered.add_permits(1);
            let _ = ctx.cancel_rx.wait_for(|cancelled| *cancelled).await;
            if let Ok(permit) = self.release.acquire().await {
                permit.forget();
            }
            Ok(EffectOutcome::Cancelled)
        })
    }
}

fn assert_clean(pool: &EffectWorkerPool) {
    assert_eq!(pool.shared.in_flight.load(Ordering::Acquire), 0);
    assert!(pool.shared.cancellations.lock().is_empty());
    for lane in &pool.shared.lanes {
        assert_eq!(lane.permits.available_permits(), lane.hard);
    }
}

#[tokio::test]
async fn detached_effect_keeps_lease_and_hard_permit_through_shutdown() -> TestResult {
    let (_home, store) = fixture(&["a", "b", "c"])?;
    let handler = Arc::new(Blocked {
        entered: Semaphore::new(0),
        release: Semaphore::new(0),
    });
    let mut lanes = lanes::fixed(1);
    lanes[0] = Lane::new(OutboxLane::Primary, 1, 2, Duration::from_millis(5));
    let now = Arc::new(AtomicI64::new(0));
    let clock = now.clone();
    let pool = EffectWorkerPool::build(
        Arc::new(store.clone()),
        Arc::new(SubagentReceiptGate::default()),
        handler.clone(),
        EffectWorkerConfig::default(),
        Arc::new(move || clock.load(Ordering::Acquire)),
        lanes,
    );
    pool.start();
    timeout(LIMIT, handler.entered.acquire_many(2))
        .await??
        .forget();
    assert_eq!(
        pool.shared
            .lane(OutboxLane::Primary)
            .permits
            .available_permits(),
        0
    );
    let drain = pool.drain();
    tokio::pin!(drain);
    assert!(
        timeout(Duration::from_millis(40), &mut drain)
            .await
            .is_err()
    );
    let shutdown = pool.shutdown();
    tokio::pin!(shutdown);
    now.store(TTL / 3, Ordering::Release);
    // A full renewal interval passes while both handlers acknowledge cancellation.
    assert!(
        timeout(Duration::from_millis(1500), &mut shutdown)
            .await
            .is_err()
    );
    let rows = store.list_rows()?;
    assert_eq!(rows[0].lease_expires_at_ms, Some(TTL + TTL / 3));
    assert_eq!(rows[1].lease_expires_at_ms, Some(TTL + TTL / 3));
    assert_eq!(rows[2].status, OutboxStatus::Pending);
    handler.release.add_permits(2);
    timeout(LIMIT, shutdown).await?;
    assert!(timeout(LIMIT, drain).await?.is_err());
    let rows = store.list_rows()?;
    assert_eq!(rows[0].status, OutboxStatus::Cancelled);
    assert_eq!(rows[1].status, OutboxStatus::Cancelled);
    assert_eq!(rows[2].attempt_count, 0);
    assert_clean(&pool);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn drain_waits_for_dynamic_admission_and_claims_observe_committed_capacity() -> TestResult {
    let (_home, store) = fixture(&["a", "b"])?;
    let allowed = Arc::new(AtomicBool::new(false));
    let committed = Arc::new(AtomicUsize::new(0));
    let observed = Arc::new(Mutex::new(Vec::new()));
    let store = store.with_admission(
        {
            let allowed = allowed.clone();
            let committed = committed.clone();
            let observed = observed.clone();
            Arc::new(move |_, free| {
                if !allowed.load(Ordering::Acquire) {
                    return false;
                }
                observed
                    .lock()
                    .push((free, committed.load(Ordering::Acquire)));
                true
            })
        },
        {
            let committed = committed.clone();
            Arc::new(move |_| {
                committed.fetch_add(1, Ordering::AcqRel);
            })
        },
    );
    let handler = Arc::new(Blocked {
        entered: Semaphore::new(0),
        release: Semaphore::new(0),
    });
    let pool = EffectWorkerPool::new(
        Arc::new(store),
        Arc::new(SubagentReceiptGate::default()),
        handler.clone(),
        EffectWorkerConfig {
            concurrency: 2,
            ..Default::default()
        },
    );
    pool.start();
    let drain = pool.drain();
    tokio::pin!(drain);
    assert!(
        timeout(Duration::from_millis(100), &mut drain)
            .await
            .is_err()
    );
    assert_eq!(committed.load(Ordering::Acquire), 0);
    allowed.store(true, Ordering::Release);
    pool.notify_lane(OutboxLane::Primary, 2);
    timeout(LIMIT, handler.entered.acquire_many(2))
        .await??
        .forget();
    assert_eq!(committed.load(Ordering::Acquire), 2);
    assert_eq!(*observed.lock(), [(2, 0), (2, 0), (1, 1)]);
    pool.signal_cancellations(&["a".into(), "b".into()]);
    handler.release.add_permits(2);
    timeout(LIMIT, drain).await??;
    timeout(LIMIT, pool.shutdown()).await?;
    assert_clean(&pool);
    Ok(())
}
