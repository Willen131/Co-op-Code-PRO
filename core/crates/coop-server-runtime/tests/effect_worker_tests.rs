use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use coop_context_diet::{
    EvaluateSettlementInput, NetWorkspaceChanges, ScopeStatus, SteerReason, SubagentGateConfig,
    SubagentReceiptGate, VerifyCommandOutput, VerifyStatus,
};
use coop_orchestrator::{
    ClaimPlanOptions, OutboxDecision, OutboxEffectType, OutboxStatus, PROCESS_BOUND,
    REPLAY_SAFE_AFTER_PROCESS_LOSS,
};
use coop_primitives::ThreadId;
use coop_server_runtime::{
    EffectExecutionContext, EffectHandler, EffectOutcome, EffectWorkerConfig, EffectWorkerPool,
    OutboxStore, RuntimeError, SubagentSettlementAction, effect_worker::BoxEffectFuture,
};
use coop_sqlite::SqliteKernel;
use parking_lot::Mutex;
use serde_json::json;
use tokio::sync::watch;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Result<Self, Box<dyn std::error::Error>> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir()
            .join(format!(
                "ew-{tag}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct RecordingHandler {
    executed: Mutex<Vec<String>>,
    title_release: Option<watch::Receiver<bool>>,
    primary_seen: Option<watch::Sender<bool>>,
}

impl EffectHandler for RecordingHandler {
    fn execute<'a>(&'a self, ctx: EffectExecutionContext) -> BoxEffectFuture<'a> {
        Box::pin(async move {
            ctx.heartbeat()?;
            self.executed.lock().push(ctx.effect.effect_id.clone());
            if ctx.effect.effect_type == OutboxEffectType::ThreadTitleGenerate
                && let Some(mut rx) = self.title_release.clone()
            {
                let _ = rx.wait_for(|released| *released).await;
            } else if let Some(seen) = &self.primary_seen {
                let _ = seen.send(true);
            }
            Ok(EffectOutcome::Succeeded)
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn outbox_worker_pool_enforces_title_cap_fencing_and_zero_sleep_drain()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("title-cap")?;
    let kernel = Arc::new(SqliteKernel::open(&dir.0.join("statev2.sqlite"))?);
    let store = Arc::new(OutboxStore::new(Arc::clone(&kernel)));

    // Enqueue 4 title generations (different threads) + 1 primary effect.
    // With concurrency = 4, TitleGeneration is capped at 3 so Primary is NEVER starved!
    for i in 0..4 {
        store.enqueue(
            "cmd-t",
            &OutboxDecision {
                effect_id: format!("title-{i}"),
                thread_id: format!("thr-t-{i}"),
                effect_type: OutboxEffectType::ThreadTitleGenerate,
                payload: json!({ "i": i }),
            },
            100,
        )?;
    }
    store.enqueue(
        "cmd-p",
        &OutboxDecision {
            effect_id: String::from("primary-1"),
            thread_id: String::from("thr-p-1"),
            effect_type: OutboxEffectType::ProviderTurnStart,
            payload: json!({ "turn": 1 }),
        },
        101,
    )?;

    let (title_release_tx, title_release_rx) = watch::channel(false);
    let (primary_seen_tx, mut primary_seen_rx) = watch::channel(false);
    let handler = Arc::new(RecordingHandler {
        executed: Mutex::new(Vec::new()),
        title_release: Some(title_release_rx),
        primary_seen: Some(primary_seen_tx),
    });
    let pool = EffectWorkerPool::with_clock(
        Arc::clone(&store),
        Arc::new(SubagentReceiptGate::default()),
        handler.clone(),
        EffectWorkerConfig::default(),
        Arc::new(|| 1_000),
    );
    pool.start();

    // Primary effect executes immediately even while 3 title workers are blocked.
    primary_seen_rx.wait_for(|seen| *seen).await?;
    assert!(handler.executed.lock().contains(&String::from("primary-1")));
    let _ = title_release_tx.send(true);
    pool.drain().await?;
    pool.shutdown().await;

    let rows = store.list_rows()?;
    assert_eq!(rows.len(), 5);
    assert!(rows.iter().all(|r| r.status == OutboxStatus::Succeeded));
    Ok(())
}

#[tokio::test]
async fn outbox_reconciles_9_replay_safe_vs_9_process_bound_and_fences_leases()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("recover")?;
    let kernel = Arc::new(SqliteKernel::open(&dir.0.join("statev2.sqlite"))?);
    let store = Arc::new(OutboxStore::new(Arc::clone(&kernel)));

    for (idx, eff_type) in REPLAY_SAFE_AFTER_PROCESS_LOSS.iter().enumerate() {
        let id = format!("safe-{idx}");
        store.enqueue(
            "cmd-safe",
            &OutboxDecision {
                effect_id: id.clone(),
                thread_id: format!("thr-s-{idx}"),
                effect_type: *eff_type,
                payload: json!({}),
            },
            100,
        )?;
        let claimed = store.claim_next(
            "dead-worker",
            ClaimPlanOptions {
                now_ms: 100,
                concurrency: 16,
                ..Default::default()
            },
        )?;
        assert!(claimed.is_some());
    }
    for (idx, eff_type) in PROCESS_BOUND.iter().enumerate() {
        store.enqueue(
            "cmd-bound",
            &OutboxDecision {
                effect_id: format!("bound-{idx}"),
                thread_id: format!("thr-b-{idx}"),
                effect_type: *eff_type,
                payload: json!({}),
            },
            100,
        )?;
    }

    let plan = store.reconcile_after_process_loss(5_000)?;
    assert_eq!(plan.requeue_ids.len(), 9);
    assert_eq!(plan.cancel_ids.len(), 9);

    // Lease fence test: wrong worker cannot heartbeat or succeed a running effect.
    let claimed = store
        .claim_next(
            "worker-a",
            ClaimPlanOptions {
                now_ms: 5_000,
                concurrency: 4,
                ..Default::default()
            },
        )?
        .ok_or("expected claimed row")?;
    assert!(matches!(
        store.heartbeat(&claimed.effect_id, "worker-wrong", 5_100),
        Err(RuntimeError::OutboxFenceViolation { .. })
    ));
    assert!(matches!(
        store.succeed(&claimed.effect_id, "worker-wrong", 5_100),
        Err(RuntimeError::OutboxFenceViolation { .. })
    ));
    store.heartbeat(&claimed.effect_id, "worker-a", 5_100)?;
    store.succeed(&claimed.effect_id, "worker-a", 5_200)?;
    Ok(())
}

#[tokio::test]
async fn repeated_unsatisfied_settlements_stop_after_two_queued_steers()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("bounded-steer")?;
    let kernel = Arc::new(SqliteKernel::open(&dir.0.join("test.sqlite"))?);
    let store = Arc::new(OutboxStore::new(kernel));
    let gate = Arc::new(SubagentReceiptGate::default());
    let tid = ThreadId::new("unmet-child")?;
    let input = EvaluateSettlementInput {
        child_thread_id: tid.clone(),
        config: Some(SubagentGateConfig {
            allowed_paths: vec!["src/**".into()],
            verify_command: Some("verify".into()),
            workspace_root: None,
        }),
        net_changes_override: Some(NetWorkspaceChanges {
            all_changed: vec!["other/file.txt".into()],
            ..Default::default()
        }),
        verify_output_override: Some(VerifyCommandOutput {
            exit_code: 1, timed_out: false, duration_ms: 0, raw_output: "check failed".into(),
        }),
        workspace_root: None,
        baseline: None,
    };
    let pool = EffectWorkerPool::new(
        store.clone(), gate.clone(), Arc::new(RecordingHandler {
            executed: Mutex::new(Vec::new()),
            title_release: None,
            primary_seen: None,
        }),
        EffectWorkerConfig { concurrency: 1, ..Default::default() },
    );
    store.enqueue("cmd", &OutboxDecision {
        effect_id: "start".into(),
        thread_id: tid.as_str().into(),
        effect_type: OutboxEffectType::ProviderTurnStart,
        payload: json!({"runId":"child-run"}),
    }, 1)?;
    pool.start();
    let drained = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        for attempt in 0..3 {
            pool.drain().await?;
            assert_eq!(store.list_rows()?.len(), attempt + 1);
            let action = pool.settle_subagent_run(input.clone()).await?;
            assert_eq!(matches!(action, SubagentSettlementAction::Bounced { .. }), attempt < 2);
        }
        pool.drain().await
    }).await;
    pool.shutdown().await;
    drained??;
    let rows = store.list_rows()?;
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|row| row.status == OutboxStatus::Succeeded));
    assert_eq!(rows.iter().filter(|row| row.effect_type == OutboxEffectType::ProviderTurnSteer).count(), 2);
    let receipt = gate.get_verified_receipt(&tid).ok_or("missing receipt")?;
    assert!(receipt.degraded_finalization);
    assert_eq!(receipt.steer_bounces_used, 2);
    assert_eq!(receipt.unmet_requirements.len(), 2);
    Ok(())
}

#[tokio::test]
async fn live_wired_subagent_receipt_gate_bounces_then_finalizes()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("gate")?;
    let kernel = Arc::new(SqliteKernel::open(&dir.0.join("statev2.sqlite"))?);
    let store = Arc::new(OutboxStore::new(Arc::clone(&kernel)));
    let gate = Arc::new(SubagentReceiptGate::default());
    let child_id = ThreadId::new("child-thread-1")?;
    gate.register_gate_config(
        child_id.clone(),
        SubagentGateConfig {
            allowed_paths: vec![String::from("src/**")],
            verify_command: Some(String::from("cargo test")),
            workspace_root: None,
        },
    );

    assert!(gate.registered_scope_settlement(child_id.clone()).is_none());
    let handler = Arc::new(RecordingHandler {
        executed: Mutex::new(Vec::new()),
        title_release: None,
        primary_seen: None,
    });
    let finalized_seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let finalized_copy = Arc::clone(&finalized_seen);
    let pool = EffectWorkerPool::with_clock(
        Arc::clone(&store),
        Arc::clone(&gate),
        handler,
        EffectWorkerConfig::default(),
        Arc::new(|| 10_000),
    );
    pool.set_subagent_finalized_hook(Arc::new(move |tid, receipt| {
        finalized_copy
            .lock()
            .push(format!("{tid}:{}", receipt.receipt_text));
    }));

    // 1st settlement has out-of-scope file -> bounces and enqueues provider-turn.steer!
    let first = pool
        .settle_subagent_run(EvaluateSettlementInput {
            child_thread_id: child_id.clone(),
            workspace_root: None,
            baseline: None,
            config: None,
            net_changes_override: Some(NetWorkspaceChanges {
                modified: vec![String::from("docs/forbidden.md")],
                all_changed: vec![String::from("docs/forbidden.md")],
                ..Default::default()
            }),
            verify_output_override: None,
        })
        .await?;
    assert!(matches!(
        first,
        SubagentSettlementAction::Bounced {
            reason: SteerReason::ScopeViolation,
            ..
        }
    ));
    let outbox = store.list_rows()?;
    assert_eq!(outbox.len(), 1);
    assert_eq!(outbox[0].effect_type, OutboxEffectType::ProviderTurnSteer);
    assert!(outbox[0].payload.get("runId").and_then(|v| v.as_str()).is_some_and(|s| !s.is_empty()));
    assert!(outbox[0].payload.get("messageId").and_then(|v| v.as_str()).is_some_and(|s| !s.is_empty()));
    assert!(outbox[0].payload.get("text").and_then(|v| v.as_str()).is_some_and(|s| s.contains("SCOPE_VIOLATION")));

    // 2nd settlement after reverting out-of-scope edit and passing verify -> Finalized!
    let second = pool
        .settle_subagent_run(EvaluateSettlementInput {
            child_thread_id: child_id.clone(),
            workspace_root: None,
            baseline: None,
            config: None,
            net_changes_override: Some(NetWorkspaceChanges {
                modified: vec![String::from("src/lib.rs")],
                all_changed: vec![String::from("src/lib.rs")],
                insertions: 12,
                deletions: 2,
                ..Default::default()
            }),
            verify_output_override: Some(VerifyCommandOutput {
                exit_code: 0,
                timed_out: false,
                duration_ms: 42,
                raw_output: String::from("ok"),
            }),
        })
        .await?;
    match second {
        SubagentSettlementAction::Finalized { receipt } => {
            assert_eq!(receipt.scope_status, ScopeStatus::Clean);
            assert_eq!(receipt.verify_status, VerifyStatus::Passed);
            assert!(receipt.receipt_text.len() <= 220);
        }
        SubagentSettlementAction::Bounced { .. } => {
            return Err("expected Finalized on clean settlement".into());
        }
    }
    assert_eq!(finalized_seen.lock().len(), 1);
    assert!(gate.get_verified_receipt(&child_id).is_some());
    Ok(())
}

#[tokio::test]
async fn outbox_store_expired_running_lease_unblocks_next_pending_row()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("lease-exp")?;
    let kernel = Arc::new(SqliteKernel::open(&dir.0.join("statev2.sqlite"))?);
    let store = OutboxStore::with_lease_ttl(Arc::clone(&kernel), 500);

    store.enqueue(
        "cmd-1",
        &OutboxDecision {
            effect_id: String::from("eff-stale"),
            thread_id: String::from("thr-1"),
            effect_type: OutboxEffectType::CheckpointCapture,
            payload: json!({}),
        },
        1_000,
    )?;
    store.enqueue(
        "cmd-2",
        &OutboxDecision {
            effect_id: String::from("eff-next"),
            thread_id: String::from("thr-1"),
            effect_type: OutboxEffectType::ProviderTurnStart,
            payload: json!({ "runId": "run-2" }),
        },
        1_010,
    )?;

    let first = store
        .claim_next(
            "dead-worker",
            ClaimPlanOptions {
                now_ms: 1_000,
                concurrency: 4,
                ..Default::default()
            },
        )?
        .ok_or("expected first claim")?;
    assert_eq!(first.effect_id, "eff-stale");
    assert_eq!(first.lease_expires_at_ms, Some(1_500));

    // Primary can proceed while the Housekeeping lease is still live.
    let second = store
        .claim_next(
            "worker-a",
            ClaimPlanOptions {
                now_ms: 1_400,
                concurrency: 4,
                ..Default::default()
            },
        )?
        .ok_or("expected turn to claim independently of the checkpoint")?;
    assert_eq!(second.effect_id, "eff-next");

    // At/after expiry, replay-safe CheckpointCapture is recovered and re-claimed first (preserving HOL).
    let recovered = store
        .claim_next(
            "worker-b",
            ClaimPlanOptions {
                now_ms: 1_500,
                concurrency: 4,
                ..Default::default()
            },
        )?
        .ok_or("expected replay-safe row to be recovered after lease expiry")?;
    assert_eq!(recovered.effect_id, "eff-stale");
    assert_eq!(recovered.attempt_count, 2);
    store.succeed_fenced("eff-stale", "worker-b", 2, 1_550)?;

    // Enqueue a third row behind process-bound eff-next; when eff-next expires, it cancels and unblocks eff-after.
    store.enqueue(
        "cmd-3",
        &OutboxDecision {
            effect_id: String::from("eff-after"),
            thread_id: String::from("thr-1"),
            effect_type: OutboxEffectType::ProviderTurnStart,
            payload: json!({ "runId": "run-3" }),
        },
        1_570,
    )?;
    let third = store
        .claim_next(
            "worker-c",
            ClaimPlanOptions {
                now_ms: 2_100,
                concurrency: 4,
                ..Default::default()
            },
        )?
        .ok_or("expected eff-after once process-bound eff-next expires")?;
    assert_eq!(third.effect_id, "eff-after");
    let rows = store.list_rows()?;
    let expired_turn = rows
        .iter()
        .find(|r| r.effect_id == "eff-next")
        .ok_or("missing eff-next")?;
    assert_eq!(expired_turn.status, OutboxStatus::Cancelled);
    Ok(())
}

#[tokio::test]
async fn outbox_prune_settled_keeps_active_continuations()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("prune-eqp")?;
    let kernel = Arc::new(SqliteKernel::open(&dir.0.join("statev2.sqlite"))?);
    let store = OutboxStore::new(Arc::clone(&kernel));
    let old_ms = 1_000i64;
    let now_ms = old_ms + 8 * 24 * 60 * 60 * 1_000;

    for (id, eff_type, payload, settle_at, fail) in [
        ("old-ok", OutboxEffectType::CheckpointCapture, json!({}), old_ms, false),
        (
            "old-cont-active",
            OutboxEffectType::ProviderRuntimeContinue,
            json!({ "sourceRunId": "run-active" }),
            old_ms,
            false,
        ),
        (
            "old-cont-stale",
            OutboxEffectType::ProviderRuntimeContinue,
            json!({ "sourceRunId": "run-done" }),
            old_ms,
            false,
        ),
        ("recent-ok", OutboxEffectType::CheckpointCapture, json!({}), now_ms - 1_000, false),
        ("old-failed", OutboxEffectType::CheckpointCapture, json!({}), old_ms, true),
    ] {
        store.enqueue(
            "cmd-p",
            &OutboxDecision {
                effect_id: String::from(id),
                thread_id: format!("thr-{id}"),
                effect_type: eff_type,
                payload,
            },
            settle_at,
        )?;
        let claimed = store
            .claim_next(
                "w1",
                ClaimPlanOptions { now_ms: settle_at, concurrency: 8, ..Default::default() },
            )?
            .ok_or("expected claim")?;
        if fail {
            store.fail(&claimed.effect_id, "w1", settle_at, "boom")?;
        } else {
            store.succeed(&claimed.effect_id, "w1", settle_at)?;
        }
    }

    let mut active = std::collections::BTreeSet::new();
    active.insert(String::from("run-active"));
    let pruned = store.prune_settled(now_ms, active)?;
    assert_eq!(pruned, 2);
    let remaining: std::collections::BTreeSet<String> =
        store.list_rows()?.into_iter().map(|r| r.effect_id).collect();
    assert!(remaining.contains("old-cont-active"));
    assert!(remaining.contains("recent-ok"));
    assert!(remaining.contains("old-failed"));
    assert!(!remaining.contains("old-ok"));
    assert!(!remaining.contains("old-cont-stale"));

    Ok(())
}
