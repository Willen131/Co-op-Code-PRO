use super::*;
use coop_orchestrator::OutboxEffectType::*;
use serde_json::json;

#[path = "workspace_tests.rs"]
mod workspace_tests;

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Home(std::path::PathBuf);
impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fixture() -> Result<(Home, OutboxStore), Box<dyn std::error::Error>> {
    let home = Home(std::env::temp_dir().join(format!("claims-{:032x}", rand::random::<u128>())));
    std::fs::create_dir(&home.0)?;
    let db = SqliteKernel::open(&home.0.join("state.sqlite"))?;
    let store = OutboxStore::with_lease_ttl(Arc::new(db), 100).scoped(Arc::new(|r| {
        !matches!(r.effect_type, ProviderTurnSteer | RuntimeRequestRespond)
    }));
    Ok((home, store))
}

fn enqueue(store: &OutboxStore, id: &str, ty: OutboxEffectType, at: i64) -> TestResult {
    store.enqueue(
        id,
        &OutboxDecision {
            effect_id: id.into(),
            thread_id: "thread".into(),
            effect_type: ty,
            payload: json!({}),
        },
        at,
    )?;
    Ok(())
}

#[test]
fn prior_capture_and_control_guard_start_across_lanes() -> TestResult {
    for ty in [
        CheckpointCapture,
        ProviderSessionDetach,
        ProviderThreadRollback,
    ] {
        let (_home, store) = fixture()?;
        enqueue(&store, "prior", ty, 10)?;
        enqueue(&store, "next", ProviderTurnStart, 0)?;
        let opts = ClaimPlanOptions::default();
        assert!(!store.has_claimable_now(opts.clone())?);
        assert_eq!(
            store.claim_next_with_wake("primary", opts.clone())?,
            (None, Some(10))
        );
        let opts = ClaimPlanOptions { now_ms: 10, ..opts };
        assert_eq!(
            store
                .claim_next("other", opts.clone())?
                .ok_or("prior")?
                .effect_id,
            "prior"
        );
        let lane = Some((
            OutboxLane::Primary,
            Arc::new(tokio::sync::Semaphore::new(1)),
        ));
        assert!(
            store
                .claim_in_lane("primary", opts.clone(), lane)?
                .0
                .is_none()
        );
        store.succeed_fenced("prior", "other", 1, 11)?;
        assert_eq!(
            store.claim_next("primary", opts)?.ok_or("next")?.effect_id,
            "next"
        );
    }
    Ok(())
}

#[test]
fn unsupported_pending_and_out_of_band_running_do_not_block_interrupt() -> TestResult {
    for running in [false, true] {
        let (_home, store) = fixture()?;
        enqueue(&store, "approval", RuntimeRequestRespond, 0)?;
        if running {
            store.kernel.submit_write(|tx| {
                tx.execute(
                    "UPDATE orchestration_v2_effect_outbox SET status='running',
                    lease_owner='run:1', attempt_count=1 WHERE effect_id='approval'",
                    [],
                )?;
                Ok(())
            })?;
        }
        enqueue(&store, "stop", ProviderTurnInterrupt, 0)?;
        assert!(store.has_claimable_now(Default::default())?);
        assert_eq!(
            store
                .claim_next("control", Default::default())?
                .ok_or("stop")?
                .effect_id,
            "stop"
        );
        assert_eq!(
            store.list_rows()?[0].lease_owner.as_deref(),
            running.then_some("run:1")
        );
    }
    Ok(())
}

#[test]
fn transient_admission_cannot_skip_a_supported_head() -> TestResult {
    let (_home, store) = fixture()?;
    let store = store.with_admission(
        Arc::new(|row, _| row.effect_id != "first"),
        Arc::new(|_| {}),
    );
    enqueue(&store, "steer", ProviderTurnSteer, 0)?;
    enqueue(&store, "first", ProviderTurnStart, 0)?;
    enqueue(&store, "second", ProviderTurnStart, 0)?;
    assert!(store.has_claimable_now(Default::default())?);
    assert_eq!(
        store.claim_next_with_wake("p", Default::default())?,
        (None, None)
    );
    Ok(())
}

#[test]
fn unregistered_release_respects_replacement_attempt_and_replay_policy() -> TestResult {
    let (_home, store) = fixture()?;
    enqueue(&store, "capture", CheckpointCapture, 0)?;
    enqueue(&store, "start", ProviderTurnStart, 0)?;
    let first = store.claim_next("w", Default::default())?.ok_or("first")?;
    store.release_unregistered(&first, "w", 100)?;
    let opts = ClaimPlanOptions {
        now_ms: 100,
        ..Default::default()
    };
    let second = store.claim_next("w", opts.clone())?.ok_or("second")?;
    assert_eq!(second.attempt_count, 2);
    store.release_unregistered(&first, "w", 101)?;
    store.succeed_fenced("capture", "w", 2, 102)?;
    let start = store.claim_next("w", opts)?.ok_or("start")?;
    store.release_unregistered(&start, "w", 200)?;
    let rows = store.list_rows()?;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].status, OutboxStatus::Cancelled);
    assert!(
        rows.iter()
            .all(|row| row.lease_owner.is_none() && row.lease_expires_at_ms.is_none())
    );
    Ok(())
}

#[test]
fn busy_retries_only_the_settlement_and_rechecks_the_fence() -> TestResult {
    let (_home, store) = fixture()?;
    enqueue(&store, "turn", ProviderTurnStart, 0)?;
    let row = store.claim_next("w", Default::default())?.ok_or("turn")?;
    let mut calls = 0;
    let req = SettleReq::new("turn", "w", "succeeded", 0).attempt(row.attempt_count);
    let changed = retry_busy(|elapsed| {
        calls += 1;
        if calls == 1 {
            return Err(SqliteError::Busy);
        }
        store.try_settle(&req, 99 + elapsed)
    })?;
    assert_eq!((calls, changed), (2, 0));
    assert_eq!(store.list_rows()?[0].status, OutboxStatus::Running);
    let mut calls = 0;
    assert_eq!(
        retry_busy(|_| {
            calls += 1;
            if calls == 1 {
                return Err(SqliteError::Busy);
            }
            store.try_settle(&req, 50)
        })?,
        1
    );
    assert_eq!(store.list_rows()?[0].status, OutboxStatus::Succeeded);
    Ok(())
}

#[tokio::test]
async fn pool_wakes_primary_and_notifies_the_queue_only_after_durable_capture() -> TestResult {
    use crate::effect_worker::{
        BoxEffectFuture, EffectExecutionContext, EffectHandler, EffectOutcome, EffectWorkerConfig,
        EffectWorkerPool,
    };
    use std::sync::atomic::{AtomicBool, Ordering};

    struct Handler(Arc<OutboxStore>);
    impl EffectHandler for Handler {
        fn execute<'a>(&'a self, ctx: EffectExecutionContext) -> BoxEffectFuture<'a> {
            Box::pin(async move {
                if ctx.effect.effect_type == ProviderTurnStart {
                    assert_eq!(self.0.list_rows()?[0].status, OutboxStatus::Succeeded);
                }
                Ok(EffectOutcome::Succeeded)
            })
        }
    }

    let (_home, store) = fixture()?;
    let store = Arc::new(OutboxStore::new(store.kernel.clone()).scoped(Arc::new(|_| true)));
    store.enqueue(
        "capture",
        &OutboxDecision {
            thread_id: "thread".into(),
            effect_id: "capture".into(),
            effect_type: CheckpointCapture,
            payload: json!({"runId":"run:1"}),
        },
        0,
    )?;
    enqueue(&store, "start", ProviderTurnStart, 0)?;
    let observed = Arc::new(AtomicBool::new(false));
    let capture_done = observed.clone();
    let kernel = store.kernel.clone();
    store.checkpoint_settled.get_or_init(|| {
        Box::new(move |tid, run| {
            assert_eq!((tid, run), ("thread", "run:1"));
            let rows = OutboxStore::new(kernel.clone()).list_rows();
            assert!(rows.is_ok_and(|rows| rows[0].status == OutboxStatus::Succeeded));
            capture_done.store(true, Ordering::Release);
        })
    });
    let pool = EffectWorkerPool::new(
        store.clone(),
        Default::default(),
        Arc::new(Handler(store.clone())),
        EffectWorkerConfig {
            concurrency: 1,
            ..Default::default()
        },
    );
    pool.start();
    tokio::time::timeout(std::time::Duration::from_secs(5), pool.drain()).await??;
    pool.shutdown().await;
    assert!(observed.load(Ordering::Acquire));
    assert!(
        store
            .list_rows()?
            .iter()
            .all(|row| row.status == OutboxStatus::Succeeded)
    );
    Ok(())
}
