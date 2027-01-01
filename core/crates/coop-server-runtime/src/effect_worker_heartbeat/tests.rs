use super::*;
use coop_orchestrator::{ClaimPlanOptions, OutboxDecision, OutboxEffectType};
use coop_sqlite::SqliteKernel;
use serde_json::json;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
const TTL_MS: i64 = 3_000;
const FIRST_DUE: i64 = TTL_MS / 3;

struct Home(std::path::PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fixture() -> TestResult<(Home, Arc<SqliteKernel>, Arc<OutboxStore>)> {
    let home =
        Home(std::env::temp_dir().join(format!("heartbeat-{:032x}", rand::random::<u128>())));
    std::fs::create_dir(&home.0)?;
    let kernel = Arc::new(SqliteKernel::open(&home.0.join("state.sqlite"))?);
    let store = Arc::new(OutboxStore::with_lease_ttl(kernel.clone(), TTL_MS));
    Ok((home, kernel, store))
}

fn claim(store: &OutboxStore, id: &str, now_ms: i64) -> TestResult<OutboxRow> {
    store.enqueue(
        id,
        &OutboxDecision {
            effect_id: id.into(),
            thread_id: id.into(),
            effect_type: OutboxEffectType::ProviderTurnStart,
            payload: json!({}),
        },
        now_ms,
    )?;
    let row = store
        .claim_next(
            "worker",
            ClaimPlanOptions {
                now_ms,
                ..Default::default()
            },
        )?
        .ok_or("effect not claimed")?;
    assert_eq!(row.effect_id, id);
    assert_eq!(row.lease_expires_at_ms, Some(now_ms + TTL_MS));
    Ok(row)
}

fn fail_renewals(kernel: &SqliteKernel) -> TestResult {
    kernel.submit_write(|tx| {
        tx.execute_batch(
            "CREATE TRIGGER reject_renewal BEFORE UPDATE OF lease_expires_at
             ON orchestration_v2_effect_outbox WHEN OLD.status='running'
             BEGIN SELECT RAISE(ABORT,'simulated transient writer error'); END;",
        )?;
        Ok(())
    })?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn idle_pool_waits_for_registration_without_arming_a_periodic_clock() -> TestResult {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_home, kernel, store) = fixture()?;
    let pool = Arc::new(PoolHeartbeater::new());
    let (stop, shutdown) = watch::channel(false);
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&calls);
    let clock = Arc::new(move || {
        observed.fetch_add(1, Ordering::Relaxed);
        0
    });
    let runner = pool.clone().run(store.clone(), clock, shutdown);
    tokio::pin!(runner);
    for active in [false, false, true] {
        if active {
            pool.register(
                &claim(&store, "a", 0)?,
                "worker",
                TTL_MS,
                watch::channel(false).0,
            );
        }
        tokio::select! {
            biased;
            _ = &mut runner => return Err("pool stopped prematurely".into()),
            _ = std::future::ready(()) => {}
        }
        assert_eq!(calls.load(Ordering::Relaxed) > 0, active);
        tokio::time::advance(Duration::from_secs(60)).await;
    }
    stop.send_replace(true);
    runner.await;
    kernel.shutdown()?;
    Ok(())
}

#[tokio::test]
async fn transient_write_error_retries_without_cancelling_then_fences_only_lost_lease() -> TestResult
{
    let (_home, kernel, store) = fixture()?;
    let pool = PoolHeartbeater::new();
    let (a, rx_a) = watch::channel(false);
    let (b, rx_b) = watch::channel(false);
    pool.register(&claim(&store, "a", 0)?, "worker", TTL_MS, a);
    pool.register(&claim(&store, "b", 0)?, "worker", TTL_MS, b);
    fail_renewals(&kernel)?;
    assert_eq!(pool.due(FIRST_DUE, TTL_MS).len(), 2);
    pool.renew_due(&store, &|| FIRST_DUE).await;
    let retry_at = FIRST_DUE + INITIAL_RETRY_MS;
    assert!(pool.due(retry_at - 1, TTL_MS).is_empty());
    assert_eq!(pool.due(retry_at, TTL_MS).len(), 2);
    assert!(!*rx_a.borrow() && !*rx_b.borrow());

    kernel.submit_write(|tx| {
        tx.execute_batch("DROP TRIGGER reject_renewal")?;
        Ok(())
    })?;
    pool.renew_due(&store, &|| retry_at).await;
    let rows = store.list_rows()?;
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert_eq!(row.lease_expires_at_ms, Some(retry_at + TTL_MS));
    }
    kernel.submit_write(|tx| {
        let changed = tx.execute(
            "UPDATE orchestration_v2_effect_outbox SET lease_owner='other' WHERE effect_id='b'",
            [],
        )?;
        assert_eq!(changed, 1);
        Ok(())
    })?;
    pool.renew_due(&store, &|| retry_at + FIRST_DUE).await;
    assert!(!*rx_a.borrow() && *rx_b.borrow());
    assert_eq!(pool.leases.lock().len(), 1);
    kernel.shutdown()?;
    Ok(())
}

#[tokio::test]
async fn repeated_errors_respect_each_deadline_and_never_cancel_a_replacement() -> TestResult {
    let (_home, kernel, store) = fixture()?;
    let pool = PoolHeartbeater::new();
    let (a, rx_a) = watch::channel(false);
    let (b, rx_b) = watch::channel(false);
    pool.register(&claim(&store, "a", 0)?, "worker", TTL_MS, a);
    let mut second = claim(&store, "b", 150)?;
    pool.register(&second, "worker", TTL_MS, b.clone());
    fail_renewals(&kernel)?;
    pool.renew_due(&store, &|| FIRST_DUE).await;
    pool.renew_due(&store, &|| FIRST_DUE + INITIAL_RETRY_MS)
        .await;
    assert_eq!(pool.leases.lock()["a"].retry_ms, 2 * INITIAL_RETRY_MS);
    assert!(!*rx_a.borrow() && !*rx_b.borrow());
    pool.renew_due(&store, &|| TTL_MS).await;
    assert!(*rx_a.borrow() && !*rx_b.borrow());
    let late = pool.due(TTL_MS + 150, TTL_MS);
    assert_eq!(late.len(), 1);
    let (replacement, current) = watch::channel(false);
    second.attempt_count += 1;
    second.lease_expires_at_ms = Some(2 * TTL_MS);
    pool.register(&second, "new-owner", TTL_MS, replacement.clone());
    assert!(*rx_b.borrow());
    pool.unregister("b", &b);
    pool.settle_batch(
        &late,
        TTL_MS + 150,
        TTL_MS,
        Some(HashSet::from(["b".into()])),
    );
    assert!(!*current.borrow());
    assert_eq!(pool.leases.lock()["b"].worker_id, "new-owner");
    pool.unregister("b", &replacement);
    assert!(pool.leases.lock().is_empty());
    kernel.shutdown()?;
    Ok(())
}

#[tokio::test]
async fn sqlite_takeover_cancels_only_the_displaced_attempt_in_either_order() -> TestResult {
    let (_home, kernel, store) = fixture()?;
    store.enqueue(
        "cleanup",
        &OutboxDecision {
            effect_id: "cleanup".into(),
            thread_id: "thread".into(),
            effect_type: OutboxEffectType::AttachmentCleanup,
            payload: json!({}),
        },
        0,
    )?;
    let original = store
        .claim_next("first", ClaimPlanOptions::default())?
        .ok_or("missing initial claim")?;
    let replacement = store
        .claim_next(
            "second",
            ClaimPlanOptions {
                now_ms: TTL_MS,
                ..Default::default()
            },
        )?
        .ok_or("expired replay-safe claim not recovered")?;
    assert_eq!(replacement.effect_id, original.effect_id);
    assert_eq!(replacement.attempt_count, original.attempt_count + 1);

    for late in [false, true] {
        let pool = PoolHeartbeater::new();
        let (old, displaced) = watch::channel(false);
        let (new, current) = watch::channel(false);
        if !late {
            assert!(pool.register(&original, "first", TTL_MS, old.clone()));
            assert!(!*displaced.borrow());
        }
        assert!(pool.register(&replacement, "second", TTL_MS, new.clone()));
        if late {
            assert!(!pool.register(&original, "first", TTL_MS, old.clone()));
        }
        assert!(*displaced.borrow());
        pool.unregister("cleanup", &old);
        let now = TTL_MS + FIRST_DUE;
        assert_eq!(
            pool.due(now, TTL_MS),
            vec![("cleanup".into(), "second".into(), replacement.attempt_count)]
        );
        pool.renew_due(&store, &|| now).await;
        assert!(!*current.borrow());
        assert!(pool.leases.lock()["cleanup"].cancel_tx.same_channel(&new));
        pool.unregister("cleanup", &new);
        assert!(pool.leases.lock().is_empty());
    }
    let rows = store.list_rows()?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].lease_owner.as_deref(), Some("second"));
    assert_eq!(rows[0].lease_expires_at_ms, Some(2 * TTL_MS + FIRST_DUE));
    kernel.shutdown()?;
    Ok(())
}
