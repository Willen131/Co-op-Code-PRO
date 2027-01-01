//! Pure 18-variant effect outbox classification, 4-lane HOL claim planner, fencing, and 7-day pruning
//! Zero I/O; head-of-line backoff blocks later rows in same (thread, lane); failed rows are never pruned

use std::collections::{BTreeMap, BTreeSet};

use coop_primitives::OutboxLane;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::OrchestratorError;

/// Default worker concurrency in `EffectWorker.ts`.
pub const DEFAULT_EFFECT_WORKER_CONCURRENCY: usize = 4;
/// Retention window for settled (`succeeded`/`cancelled`) outbox rows: 7 days in milliseconds.
pub const SETTLED_EFFECT_RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1_000;
/// Maximum rows pruned per hourly cleanup batch.
pub const PRUNE_BATCH_SIZE: usize = 500;

/// Exact 18 `effect_type` values from `EffectOutbox.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum OutboxEffectType {
    // 9 replay-safe after process loss
    #[serde(rename = "provider-runtime.continue")]
    ProviderRuntimeContinue,
    #[serde(rename = "provider-session.detach")]
    ProviderSessionDetach,
    #[serde(rename = "checkpoint.capture")]
    CheckpointCapture,
    #[serde(rename = "scheduled-tasks.cleanup")]
    ScheduledTasksCleanup,
    #[serde(rename = "terminal.cleanup")]
    TerminalCleanup,
    #[serde(rename = "preview.cleanup")]
    PreviewCleanup,
    #[serde(rename = "attachment.cleanup")]
    AttachmentCleanup,
    #[serde(rename = "thread-title.generate")]
    ThreadTitleGenerate,
    #[serde(rename = "delegated-tasks.stop")]
    DelegatedTasksStop,

    // 9 process-bound (cancelled on process loss)
    #[serde(rename = "provider-thread.rollback")]
    ProviderThreadRollback,
    #[serde(rename = "provider-session.apply-model-selection")]
    ProviderSessionApplyModelSelection,
    #[serde(rename = "provider-session.apply-runtime-policy")]
    ProviderSessionApplyRuntimePolicy,
    #[serde(rename = "provider-session.apply-thread-title")]
    ProviderSessionApplyThreadTitle,
    #[serde(rename = "provider-turn.start")]
    ProviderTurnStart,
    #[serde(rename = "provider-turn.interrupt")]
    ProviderTurnInterrupt,
    #[serde(rename = "provider-turn.steer")]
    ProviderTurnSteer,
    #[serde(rename = "provider-turn.restart")]
    ProviderTurnRestart,
    #[serde(rename = "runtime-request.respond")]
    RuntimeRequestRespond,
}

pub const REPLAY_SAFE_AFTER_PROCESS_LOSS: [OutboxEffectType; 9] = [
    OutboxEffectType::ProviderRuntimeContinue,
    OutboxEffectType::ProviderSessionDetach,
    OutboxEffectType::CheckpointCapture,
    OutboxEffectType::ScheduledTasksCleanup,
    OutboxEffectType::TerminalCleanup,
    OutboxEffectType::PreviewCleanup,
    OutboxEffectType::AttachmentCleanup,
    OutboxEffectType::ThreadTitleGenerate,
    OutboxEffectType::DelegatedTasksStop,
];

pub const PROCESS_BOUND: [OutboxEffectType; 9] = [
    OutboxEffectType::ProviderThreadRollback,
    OutboxEffectType::ProviderSessionApplyModelSelection,
    OutboxEffectType::ProviderSessionApplyRuntimePolicy,
    OutboxEffectType::ProviderSessionApplyThreadTitle,
    OutboxEffectType::ProviderTurnStart,
    OutboxEffectType::ProviderTurnInterrupt,
    OutboxEffectType::ProviderTurnSteer,
    OutboxEffectType::ProviderTurnRestart,
    OutboxEffectType::RuntimeRequestRespond,
];

pub const ALL_OUTBOX_EFFECT_TYPES: [OutboxEffectType; 18] = [
    OutboxEffectType::ProviderRuntimeContinue,
    OutboxEffectType::ProviderSessionDetach,
    OutboxEffectType::ProviderThreadRollback,
    OutboxEffectType::CheckpointCapture,
    OutboxEffectType::ScheduledTasksCleanup,
    OutboxEffectType::TerminalCleanup,
    OutboxEffectType::PreviewCleanup,
    OutboxEffectType::AttachmentCleanup,
    OutboxEffectType::ThreadTitleGenerate,
    OutboxEffectType::DelegatedTasksStop,
    OutboxEffectType::ProviderSessionApplyModelSelection,
    OutboxEffectType::ProviderSessionApplyRuntimePolicy,
    OutboxEffectType::ProviderSessionApplyThreadTitle,
    OutboxEffectType::ProviderTurnStart,
    OutboxEffectType::ProviderTurnInterrupt,
    OutboxEffectType::ProviderTurnSteer,
    OutboxEffectType::ProviderTurnRestart,
    OutboxEffectType::RuntimeRequestRespond,
];

impl OutboxEffectType {
    pub const fn is_replay_safe_after_process_loss(self) -> bool {
        matches!(
            self,
            Self::ProviderRuntimeContinue
                | Self::ProviderSessionDetach
                | Self::CheckpointCapture
                | Self::ScheduledTasksCleanup
                | Self::TerminalCleanup
                | Self::PreviewCleanup
                | Self::AttachmentCleanup
                | Self::ThreadTitleGenerate
                | Self::DelegatedTasksStop
        )
    }

    pub const fn is_process_bound(self) -> bool {
        !self.is_replay_safe_after_process_loss()
    }

    pub const fn lane(self) -> OutboxLane {
        match self {
            Self::ProviderRuntimeContinue
            | Self::ProviderSessionApplyModelSelection
            | Self::ProviderSessionApplyRuntimePolicy
            | Self::ProviderSessionApplyThreadTitle
            | Self::ProviderTurnStart
            | Self::ProviderTurnSteer
            | Self::ProviderTurnRestart => OutboxLane::Primary,
            Self::ThreadTitleGenerate => OutboxLane::TitleGeneration,
            Self::ProviderSessionDetach
            | Self::ProviderThreadRollback
            | Self::DelegatedTasksStop
            | Self::ProviderTurnInterrupt
            | Self::RuntimeRequestRespond => OutboxLane::Control,
            Self::CheckpointCapture
            | Self::ScheduledTasksCleanup
            | Self::TerminalCleanup
            | Self::PreviewCleanup
            | Self::AttachmentCleanup => OutboxLane::Housekeeping,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ProviderRuntimeContinue => "provider-runtime.continue",
            Self::ProviderSessionDetach => "provider-session.detach",
            Self::ProviderThreadRollback => "provider-thread.rollback",
            Self::CheckpointCapture => "checkpoint.capture",
            Self::ScheduledTasksCleanup => "scheduled-tasks.cleanup",
            Self::TerminalCleanup => "terminal.cleanup",
            Self::PreviewCleanup => "preview.cleanup",
            Self::AttachmentCleanup => "attachment.cleanup",
            Self::ThreadTitleGenerate => "thread-title.generate",
            Self::DelegatedTasksStop => "delegated-tasks.stop",
            Self::ProviderSessionApplyModelSelection => "provider-session.apply-model-selection",
            Self::ProviderSessionApplyRuntimePolicy => "provider-session.apply-runtime-policy",
            Self::ProviderSessionApplyThreadTitle => "provider-session.apply-thread-title",
            Self::ProviderTurnStart => "provider-turn.start",
            Self::ProviderTurnInterrupt => "provider-turn.interrupt",
            Self::ProviderTurnSteer => "provider-turn.steer",
            Self::ProviderTurnRestart => "provider-turn.restart",
            Self::RuntimeRequestRespond => "runtime-request.respond",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OutboxStatus {
    Pending,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutboxRow {
    pub rowid: i64,
    pub effect_id: String,
    pub thread_id: String,
    pub effect_type: OutboxEffectType,
    pub status: OutboxStatus,
    pub available_at_ms: i64,
    pub created_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_at_ms: Option<i64>,
    pub attempt_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_expires_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_run_id: Option<String>,
    #[serde(default)]
    pub payload: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutboxDecision {
    pub effect_id: String,
    pub thread_id: String,
    pub effect_type: OutboxEffectType,
    pub payload: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProcessLossReconciliationPlan {
    pub requeue_ids: Vec<String>,
    pub cancel_ids: Vec<String>,
    pub requeue_available_at_ms: i64,
}

/// Pure startup reconciliation plan (`EffectOutbox.reconcileAfterProcessLoss`).
pub fn reconcile_after_process_loss(
    rows: &[OutboxRow],
    now_ms: i64,
) -> ProcessLossReconciliationPlan {
    let mut plan = ProcessLossReconciliationPlan {
        requeue_available_at_ms: now_ms,
        ..Default::default()
    };
    for row in rows {
        if row.effect_type.is_replay_safe_after_process_loss() {
            if row.status == OutboxStatus::Running
                || (row.status == OutboxStatus::Pending
                    && row.created_at_ms > now_ms
                    && row.available_at_ms > now_ms)
            {
                plan.requeue_ids.push(row.effect_id.clone());
            }
        } else if matches!(row.status, OutboxStatus::Pending | OutboxStatus::Running) {
            plan.cancel_ids.push(row.effect_id.clone());
        }
    }
    plan
}

/// Runtime expired-lease recovery plan executed prior to `plan_next_claim`:
/// replay-safe expired `Running` rows return to `Pending`; process-bound expired `Running` rows cancel/fail.
pub fn plan_expired_lease_recovery(
    rows: &[OutboxRow],
    now_ms: i64,
) -> ProcessLossReconciliationPlan {
    let mut plan = ProcessLossReconciliationPlan {
        requeue_available_at_ms: now_ms,
        ..Default::default()
    };
    for row in rows {
        // Older workers could requeue a destructive rewind after losing its
        // lease. The live provider admits only attempt zero, so retire it here.
        if row.effect_type == OutboxEffectType::ProviderThreadRollback
            && row.status == OutboxStatus::Pending
            && row.attempt_count != 0
        {
            plan.cancel_ids.push(row.effect_id.clone());
            continue;
        }
        if row.status != OutboxStatus::Running {
            continue;
        }
        if !row.lease_expires_at_ms.is_some_and(|exp| exp <= now_ms) {
            continue;
        }
        if row.effect_type.is_replay_safe_after_process_loss() {
            plan.requeue_ids.push(row.effect_id.clone());
        } else {
            plan.cancel_ids.push(row.effect_id.clone());
        }
    }
    plan
}

/// Maximum concurrent title-generation effects (`concurrency - 1` so Primary work is never starved).
pub const fn max_running_title_generations(concurrency: usize) -> usize {
    concurrency.saturating_sub(1)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimPlanOptions {
    pub now_ms: i64,
    pub concurrency: usize,
    pub exclude_restart_continuations: bool,
    pub max_running_title_generations_override: Option<usize>,
}

impl Default for ClaimPlanOptions {
    fn default() -> Self {
        Self {
            now_ms: 0,
            concurrency: DEFAULT_EFFECT_WORKER_CONCURRENCY,
            exclude_restart_continuations: false,
            max_running_title_generations_override: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimCandidate {
    pub effect_id: String,
    pub thread_id: String,
    pub lane: OutboxLane,
    pub rowid: i64,
    pub next_attempt_count: u32,
}

/// Select the highest-priority ready head across independent per-thread lanes.
pub fn plan_next_claim(rows: &[OutboxRow], opts: &ClaimPlanOptions) -> Option<ClaimCandidate> {
    if opts.concurrency == 0 {
        return None;
    }

    let mut busy_lanes: BTreeSet<(&str, OutboxLane)> = BTreeSet::new();
    let mut running_title_generations = 0usize;
    let mut housekeeping = 0;
    let mut lane_heads: BTreeMap<(&str, OutboxLane), &OutboxRow> = BTreeMap::new();

    for row in rows {
        let lane = row.effect_type.lane();
        if row.status == OutboxStatus::Running {
            let expired = row
                .lease_expires_at_ms
                .is_some_and(|exp| exp <= opts.now_ms);
            if !expired {
                busy_lanes.insert((row.thread_id.as_str(), lane));
                housekeeping += usize::from(lane == OutboxLane::Housekeeping);
                if lane == OutboxLane::TitleGeneration {
                    running_title_generations += 1;
                }
            }
            continue;
        }
        if row.status != OutboxStatus::Pending {
            continue;
        }
        if opts.exclude_restart_continuations
            && row.effect_type == OutboxEffectType::ProviderRuntimeContinue
        {
            continue;
        }
        let key = (row.thread_id.as_str(), lane);
        match lane_heads.get(&key) {
            Some(existing) if existing.rowid <= row.rowid => {}
            _ => {
                lane_heads.insert(key, row);
            }
        }
    }

    let title_cap = opts
        .max_running_title_generations_override
        .unwrap_or_else(|| max_running_title_generations(opts.concurrency));
    let title_lane_capped =
        (opts.concurrency > 1 || opts.max_running_title_generations_override.is_some())
            && running_title_generations >= title_cap;

    // Check availability only after selecting heads so backoff blocks the lane's tail.
    lane_heads
        .into_iter()
        .filter(|(key, head)| {
            head.available_at_ms <= opts.now_ms
                && !busy_lanes.contains(key)
                && !(key.1 == OutboxLane::TitleGeneration && title_lane_capped)
                && !(key.1 == OutboxLane::Housekeeping && housekeeping >= opts.concurrency.max(2) - 1)
        })
        .min_by_key(|((_, lane), head)| {
            (
                lane.claim_priority(),
                head.available_at_ms,
                head.created_at_ms,
                head.effect_id.as_str(),
            )
        })
        .map(|((_, lane), row)| ClaimCandidate {
            effect_id: row.effect_id.clone(),
            thread_id: row.thread_id.clone(),
            lane,
            rowid: row.rowid,
            next_attempt_count: row.attempt_count.saturating_add(1),
        })
}

/// Verifies `(status == Running && lease_owner == worker_id)` before `succeed`/`retry`/`fail`.
pub fn check_lease_fence(row: &OutboxRow, worker_id: &str) -> Result<(), OrchestratorError> {
    check_lease_fence_at(row, worker_id, None, None)
}

/// Strict lease fence verifying owner, optional attempt epoch, and optional non-expired lease deadline.
pub fn check_lease_fence_at(
    row: &OutboxRow,
    worker_id: &str,
    expected_attempt: Option<u32>,
    now_ms: Option<i64>,
) -> Result<(), OrchestratorError> {
    let attempt_mismatch = expected_attempt.is_some_and(|exp| row.attempt_count != exp);
    let lease_expired = match (now_ms, row.lease_expires_at_ms) {
        (Some(now), Some(exp)) => exp <= now,
        _ => false,
    };
    if row.status != OutboxStatus::Running
        || row.lease_owner.as_deref() != Some(worker_id)
        || attempt_mismatch
        || lease_expired
    {
        return Err(OrchestratorError::OutboxFenceViolation {
            effect_id: row.effect_id.clone(),
            expected_owner: worker_id.to_owned(),
            actual_owner: row.lease_owner.clone(),
        });
    }
    Ok(())
}

/// 7-day prune filter: removes settled `succeeded`/`cancelled` rows while retaining
/// `'failed'` rows and active `provider-runtime.continue` source runs.
pub fn plan_prune_settled(
    rows: &[OutboxRow],
    now_ms: i64,
    active_continuation_source_run_ids: &BTreeSet<String>,
    batch_limit: usize,
) -> Vec<String> {
    let cutoff_ms = now_ms.saturating_sub(SETTLED_EFFECT_RETENTION_MS);
    let mut prunable = Vec::new();
    for row in rows {
        if prunable.len() >= batch_limit {
            break;
        }
        if !matches!(row.status, OutboxStatus::Succeeded | OutboxStatus::Cancelled) {
            continue;
        }
        let settled_at = row.settled_at_ms.unwrap_or(row.created_at_ms);
        if settled_at > cutoff_ms {
            continue;
        }
        if row.effect_type == OutboxEffectType::ProviderRuntimeContinue
            && row
                .source_run_id
                .as_deref()
                .is_some_and(|id| active_continuation_source_run_ids.contains(id))
        {
            continue;
        }
        prunable.push(row.effect_id.clone());
    }
    prunable
}
