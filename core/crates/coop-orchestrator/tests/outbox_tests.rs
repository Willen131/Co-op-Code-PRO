use std::collections::BTreeSet;

use coop_orchestrator::{
    ALL_OUTBOX_EFFECT_TYPES, ClaimPlanOptions, OutboxEffectType, OutboxRow, OutboxStatus,
    PROCESS_BOUND, REPLAY_SAFE_AFTER_PROCESS_LOSS, SETTLED_EFFECT_RETENTION_MS, check_lease_fence,
    max_running_title_generations, plan_next_claim, plan_prune_settled,
    reconcile_after_process_loss,
};
use coop_primitives::OutboxLane;
use serde_json::json;

fn row(
    rowid: i64,
    id: &str,
    thread: &str,
    effect_type: OutboxEffectType,
    status: OutboxStatus,
    available_at_ms: i64,
) -> OutboxRow {
    OutboxRow {
        rowid,
        effect_id: id.to_owned(),
        thread_id: thread.to_owned(),
        effect_type,
        status,
        available_at_ms,
        created_at_ms: rowid * 10,
        settled_at_ms: None,
        attempt_count: 0,
        lease_owner: None,
        lease_expires_at_ms: None,
        source_run_id: None,
        payload: json!({}),
    }
}

#[test]
fn all_18_effect_types_partition_into_9_replay_safe_and_9_process_bound() -> Result<(), serde_json::Error> {
    assert_eq!(ALL_OUTBOX_EFFECT_TYPES.len(), 18);
    assert_eq!(REPLAY_SAFE_AFTER_PROCESS_LOSS.len(), 9);
    assert_eq!(PROCESS_BOUND.len(), 9);
    assert!(OutboxEffectType::ProviderThreadRollback.is_process_bound());
    let mut seen = BTreeSet::new();
    for eff in ALL_OUTBOX_EFFECT_TYPES {
        assert!(seen.insert(eff.as_str()));
        let encoded = serde_json::to_string(&eff)?;
        assert_eq!(encoded, format!("\"{}\"", eff.as_str()));
        let decoded: OutboxEffectType = serde_json::from_str(&encoded)?;
        assert_eq!(decoded, eff);
        assert_eq!(eff.is_replay_safe_after_process_loss(), REPLAY_SAFE_AFTER_PROCESS_LOSS.contains(&eff));
        assert_eq!(eff.is_process_bound(), PROCESS_BOUND.contains(&eff));
    }
    Ok(())
}

#[test]
fn all_effects_have_the_expected_lane() {
    use OutboxEffectType::*;
    use OutboxLane::{Control, Housekeeping, Primary, TitleGeneration};

    let mut seen = BTreeSet::new();
    for (effect, lane) in [
        (ProviderTurnStart, Primary),
        (ProviderTurnSteer, Primary),
        (ProviderTurnRestart, Primary),
        (ProviderRuntimeContinue, Primary),
        (ProviderSessionApplyModelSelection, Primary),
        (ProviderSessionApplyRuntimePolicy, Primary),
        (ProviderSessionApplyThreadTitle, Primary),
        (ThreadTitleGenerate, TitleGeneration),
        (ProviderTurnInterrupt, Control),
        (RuntimeRequestRespond, Control),
        (ProviderThreadRollback, Control),
        (DelegatedTasksStop, Control),
        (ProviderSessionDetach, Control),
        (CheckpointCapture, Housekeeping),
        (ScheduledTasksCleanup, Housekeeping),
        (TerminalCleanup, Housekeeping),
        (PreviewCleanup, Housekeeping),
        (AttachmentCleanup, Housekeeping),
    ] {
        assert!(seen.insert(effect));
        assert_eq!(effect.lane(), lane, "{effect:?}");
    }
    assert_eq!(seen, BTreeSet::from(ALL_OUTBOX_EFFECT_TYPES));
}

#[test]
fn process_loss_reconciliation_requeues_replay_safe_and_cancels_process_bound() {
    let rows = vec![
        row(1, "e1", "t1", OutboxEffectType::CheckpointCapture, OutboxStatus::Running, 100),
        row(2, "e2", "t1", OutboxEffectType::CheckpointCapture, OutboxStatus::Pending, 100),
        row(3, "e3", "t1", OutboxEffectType::ProviderTurnStart, OutboxStatus::Pending, 100),
        row(4, "e4", "t1", OutboxEffectType::ProviderTurnSteer, OutboxStatus::Running, 100),
        row(5, "e5", "t1", OutboxEffectType::ProviderTurnStart, OutboxStatus::Failed, 100),
    ];
    let plan = reconcile_after_process_loss(&rows, 9_999);
    assert_eq!(plan.requeue_ids, vec!["e1"]);
    assert_eq!(plan.cancel_ids, vec!["e3", "e4"]);
    assert_eq!(plan.requeue_available_at_ms, 9_999);
}

#[test]
fn global_lane_priority_precedes_age_across_threads() {
    use OutboxEffectType::*;
    use OutboxStatus::Pending;

    let rows = [
        row(1, "title", "a", ThreadTitleGenerate, Pending, 10),
        row(2, "cleanup", "b", TerminalCleanup, Pending, 20),
        row(3, "start", "c", ProviderTurnStart, Pending, 30),
        row(4, "interrupt", "d", ProviderTurnInterrupt, Pending, 40),
    ];
    let opts = ClaimPlanOptions { now_ms: 40, ..Default::default() };
    for (index, expected) in rows.iter().enumerate() {
        let next = plan_next_claim(&rows[..=index], &opts);
        assert_eq!(next.map(|c| c.rowid), Some(expected.rowid));
    }
}

#[test]
fn running_and_backed_off_heads_block_only_their_own_thread_and_lane() {
    use OutboxEffectType::*;
    use OutboxStatus::{Pending, Running};

    let opts = ClaimPlanOptions { now_ms: 100, ..Default::default() };
    let lanes = [
        (ProviderThreadRollback, RuntimeRequestRespond),
        (ProviderRuntimeContinue, ProviderTurnStart),
        (CheckpointCapture, AttachmentCleanup),
        (ThreadTitleGenerate, ThreadTitleGenerate),
    ];
    for (head, tail) in lanes {
        for (status, available) in [(Pending, 101), (Running, 0)] {
            let mut rows = [
                row(2, "tail", "a", tail, Pending, 0),
                row(1, "head", "a", head, status, available),
                row(3, "other", "b", tail, Pending, 10),
            ];
            assert!(plan_next_claim(&rows[..2], &opts).is_none());
            assert_eq!(plan_next_claim(&rows, &opts).map(|c| c.rowid), Some(3));
            for (other, _) in lanes {
                if other.lane() != head.lane() {
                    rows[2] = row(3, "other", "a", other, Pending, 10);
                    assert_eq!(plan_next_claim(&rows, &opts).map(|c| c.rowid), Some(3));
                }
            }
        }
    }
}

#[test]
fn title_cap_applies_even_when_no_other_lane_is_ready() {
    let mut opts = ClaimPlanOptions { now_ms: 2_000, concurrency: 4, ..Default::default() };
    assert_eq!(max_running_title_generations(4), 3);
    assert_eq!(max_running_title_generations(1), 0);

    // When 3 title generations are already running at concurrency=4, title lane is capped.
    let capped_rows = [
        row(1, "r1", "tA", OutboxEffectType::ThreadTitleGenerate, OutboxStatus::Running, 0),
        row(2, "r2", "tB", OutboxEffectType::ThreadTitleGenerate, OutboxStatus::Running, 0),
        row(3, "r3", "tC", OutboxEffectType::ThreadTitleGenerate, OutboxStatus::Running, 0),
        row(4, "t-wait", "tD", OutboxEffectType::ThreadTitleGenerate, OutboxStatus::Pending, 10),
    ];
    assert!(plan_next_claim(&capped_rows, &opts).is_none());
    assert!(plan_next_claim(&capped_rows[1..], &opts).is_some());
    opts.concurrency = 1;
    assert!(plan_next_claim(&capped_rows[3..], &opts).is_some());
    opts.max_running_title_generations_override = Some(0);
    assert!(plan_next_claim(&capped_rows[3..], &opts).is_none());
}

#[test]
fn lease_fencing_and_seven_day_prune_preserve_failed_and_active_continuations() {
    let mut r = row(1, "eff-1", "t1", OutboxEffectType::CheckpointCapture, OutboxStatus::Running, 0);
    r.lease_owner = Some(String::from("worker-a"));
    assert!(check_lease_fence(&r, "worker-a").is_ok());
    assert!(check_lease_fence(&r, "worker-b").is_err());

    let now = SETTLED_EFFECT_RETENTION_MS + 10_000;
    let mut old_ok = row(1, "old-ok", "t1", OutboxEffectType::CheckpointCapture, OutboxStatus::Succeeded, 0);
    old_ok.settled_at_ms = Some(1_000);
    let mut old_fail = row(2, "old-fail", "t1", OutboxEffectType::CheckpointCapture, OutboxStatus::Failed, 0);
    old_fail.settled_at_ms = Some(1_000);
    let mut old_cont = row(3, "old-cont", "t1", OutboxEffectType::ProviderRuntimeContinue, OutboxStatus::Succeeded, 0);
    old_cont.settled_at_ms = Some(1_000);
    old_cont.source_run_id = Some(String::from("run-active"));
    let mut recent_cancel = row(4, "recent-cancel", "t1", OutboxEffectType::ProviderTurnStart, OutboxStatus::Cancelled, 0);
    recent_cancel.settled_at_ms = Some(now - 500);

    let active = BTreeSet::from([String::from("run-active")]);
    let pruned = plan_prune_settled(&[old_ok, old_fail, old_cont, recent_cancel], now, &active, 500);
    assert_eq!(pruned, vec!["old-ok"]);
}

#[test]
fn expired_running_lease_does_not_wedge_primary_lane_or_title_cap() {
    let mut expired_primary = row(
        1,
        "stale-primary",
        "t1",
        OutboxEffectType::ProviderRuntimeContinue,
        OutboxStatus::Running,
        0,
    );
    expired_primary.lease_expires_at_ms = Some(1_000);
    let next_primary = row(
        2,
        "fresh-primary",
        "t1",
        OutboxEffectType::ProviderTurnStart,
        OutboxStatus::Pending,
        500,
    );
    let opts = ClaimPlanOptions {
        now_ms: 2_000,
        concurrency: 2,
        ..Default::default()
    };
    let claimed = plan_next_claim(&[expired_primary.clone(), next_primary.clone()], &opts);
    assert_eq!(claimed.as_ref().map(|c| c.effect_id.as_str()), Some("fresh-primary"));

    // Active (non-expired) lease still blocks the lane.
    expired_primary.lease_expires_at_ms = Some(5_000);
    assert!(plan_next_claim(&[expired_primary, next_primary], &opts).is_none());

    // Expired title lease does not consume the TitleGeneration cap (concurrency=2 -> cap=1).
    let mut expired_title = row(
        3,
        "stale-title",
        "tA",
        OutboxEffectType::ThreadTitleGenerate,
        OutboxStatus::Running,
        0,
    );
    expired_title.lease_expires_at_ms = Some(1_000);
    let fresh_title = row(
        4,
        "fresh-title",
        "tB",
        OutboxEffectType::ThreadTitleGenerate,
        OutboxStatus::Pending,
        500,
    );
    let claimed_title = plan_next_claim(&[expired_title, fresh_title], &opts);
    assert_eq!(claimed_title.as_ref().map(|c| c.effect_id.as_str()), Some("fresh-title"));
}
