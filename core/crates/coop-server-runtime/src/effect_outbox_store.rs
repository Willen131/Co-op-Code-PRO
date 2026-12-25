//! @layer L3
//! @purpose SQLite-backed OutboxStore implementing 2-lane HOL claiming, lease_owner fencing, crash recovery, and pruning
//! @invariants Corrupt payload rows fail-open without wedging a lane; succeed/retry/fail/heartbeat fence on (running, lease_owner)
//! @public-surface DEFAULT_LEASE_TTL_MS, OutboxStore, parse_effect_type, parse_outbox_status

#[path = "effect_outbox_sql.rs"]
pub(crate) mod effect_outbox_sql;

use std::collections::BTreeSet;
use std::sync::Arc;

use coop_orchestrator::{
    ClaimPlanOptions, OutboxDecision, OutboxEffectType, OutboxRow, OutboxStatus, PRUNE_BATCH_SIZE,
    ProcessLossReconciliationPlan, SETTLED_EFFECT_RETENTION_MS, plan_expired_lease_recovery,
    plan_next_claim, reconcile_after_process_loss,
};
use coop_sqlite::{SqliteError, SqliteKernel};
use serde_json::Value;

use crate::RuntimeError;
pub use effect_outbox_sql::{parse_effect_type, parse_outbox_status};
use effect_outbox_sql::{
    ClaimScope, compute_next_wake_at_ms, parse_timestamp_ms, scoped_heads, sql_check_lease_fence,
    sql_load_outbox_headers, sql_load_outbox_rows,
};

pub const DEFAULT_LEASE_TTL_MS: i64 = 30_000;

struct SettleReq<'a> {
    effect_id: &'a str,
    worker_id: &'a str,
    expected_attempt: Option<u32>,
    next_status: &'static str,
    now_ms: i64,
    retry_at_ms: Option<i64>,
    last_error: Option<&'a str>,
}

impl<'a> SettleReq<'a> {
    fn new(effect_id: &'a str, worker_id: &'a str, next_status: &'static str, now_ms: i64) -> Self {
        Self {
            effect_id,
            worker_id,
            expected_attempt: None,
            next_status,
            now_ms,
            retry_at_ms: None,
            last_error: None,
        }
    }
    fn attempt(mut self, attempt: u32) -> Self {
        self.expected_attempt = Some(attempt);
        self
    }
    fn retry_at(mut self, retry_at_ms: i64, last_error: &'a str) -> Self {
        self.retry_at_ms = Some(retry_at_ms);
        self.last_error = Some(last_error);
        self
    }
    fn error(mut self, last_error: &'a str) -> Self {
        self.last_error = Some(last_error);
        self
    }
}

#[derive(Clone)]
pub struct OutboxStore {
    kernel: Arc<SqliteKernel>,
    lease_ttl_ms: i64,
    scope: Option<ClaimScope>,
}

impl OutboxStore {
    pub fn new(kernel: Arc<SqliteKernel>) -> Self {
        Self::with_lease_ttl(kernel, DEFAULT_LEASE_TTL_MS)
    }

    pub fn with_lease_ttl(kernel: Arc<SqliteKernel>, lease_ttl_ms: i64) -> Self {
        Self {
            kernel,
            lease_ttl_ms: lease_ttl_ms.max(1),
            scope: None,
        }
    }

    pub(crate) fn scoped(mut self, scope: ClaimScope) -> Self {
        self.scope = Some(scope);
        self
    }

    pub const fn lease_ttl_ms(&self) -> i64 {
        self.lease_ttl_ms
    }

    pub fn enqueue(
        &self,
        command_id: &str,
        decision: &OutboxDecision,
        available_at_ms: i64,
    ) -> Result<(), RuntimeError> {
        let cmd_id = command_id.to_owned();
        let eff = decision.clone();
        let ts = available_at_ms.to_string();
        let payload_json = serde_json::to_string(&eff.payload).map_err(|e| RuntimeError::Effect {
            effect: eff.effect_id.clone(),
            reason: format!("serialize payload: {e}"),
        })?;
        self.kernel
            .submit_write(move |tx| {
                tx.execute(
                    "INSERT INTO orchestration_v2_effect_outbox \
                     (effect_id, command_id, thread_id, effect_type, payload_json, status, \
                      attempt_count, available_at, lease_owner, lease_expires_at, \
                      created_at, updated_at, completed_at, last_error) \
                     VALUES (?1, ?2, ?3, ?4, ?5, 'pending', 0, ?6, NULL, NULL, ?6, ?6, NULL, NULL) \
                     ON CONFLICT(effect_id) DO NOTHING",
                    (
                        eff.effect_id.as_str(),
                        cmd_id.as_str(),
                        eff.thread_id.as_str(),
                        eff.effect_type.as_str(),
                        payload_json.as_str(),
                        ts.as_str(),
                    ),
                )?;
                Ok(())
            })
            .map_err(|e| RuntimeError::Effect {
                effect: decision.effect_id.clone(),
                reason: e.to_string(),
            })
    }

    /// Startup recovery: requeues the 10 replay-safe running effects and cancels the 8 process-bound pending/running effects.
    pub fn reconcile_after_process_loss(
        &self,
        now_ms: i64,
    ) -> Result<ProcessLossReconciliationPlan, RuntimeError> {
        let now_str = now_ms.to_string();
        self.kernel
            .submit_write(move |tx| {
                let parsed = sql_load_outbox_headers!(tx);
                let plan = reconcile_after_process_loss(&parsed, now_ms);
                for id in &plan.requeue_ids {
                    tx.execute(
                        "UPDATE orchestration_v2_effect_outbox \
                         SET status = 'pending', lease_owner = NULL, lease_expires_at = NULL, \
                             available_at = ?1, updated_at = ?1 \
                         WHERE effect_id = ?2 AND status = 'running'",
                        (now_str.as_str(), id.as_str()),
                    )?;
                }
                for id in &plan.cancel_ids {
                    tx.execute(
                        "UPDATE orchestration_v2_effect_outbox \
                         SET status = 'cancelled', lease_owner = NULL, lease_expires_at = NULL, \
                             completed_at = ?1, updated_at = ?1 \
                         WHERE effect_id = ?2 AND status IN ('pending', 'running')",
                        (now_str.as_str(), id.as_str()),
                    )?;
                }
                Ok(plan)
            })
            .map_err(|e| RuntimeError::Effect {
                effect: String::from("reconcile_after_process_loss"),
                reason: e.to_string(),
            })
    }

    /// Claims the next eligible 2-lane HOL effect atomically; fails-open on corrupt `payload_json`.
    pub fn claim_next(
        &self,
        worker_id: &str,
        opts: ClaimPlanOptions,
    ) -> Result<Option<OutboxRow>, RuntimeError> {
        Ok(self.claim_next_with_wake(worker_id, opts)?.0)
    }

    /// Header-only claim returning `(claimed_row, next_wake_at_ms)` in a single transaction.
    /// Fetches `payload_json` by primary key only for the winning candidate.
    pub(crate) fn claim_next_with_wake(
        &self,
        worker_id: &str,
        opts: ClaimPlanOptions,
    ) -> Result<(Option<OutboxRow>, Option<i64>), RuntimeError> {
        let worker = worker_id.to_owned();
        let lease_ttl = self.lease_ttl_ms;
        let scope = self.scope.clone();
        self.kernel
            .submit_write(move |tx| {
                loop {
                    let raw_headers = sql_load_outbox_headers!(tx);
                    let recovery = plan_expired_lease_recovery(&raw_headers, opts.now_ms);
                    if !recovery.requeue_ids.is_empty() || !recovery.cancel_ids.is_empty() {
                        let now_str = opts.now_ms.to_string();
                        for id in &recovery.requeue_ids {
                            tx.execute(
                                "UPDATE orchestration_v2_effect_outbox \
                                 SET status = 'pending', lease_owner = NULL, lease_expires_at = NULL, \
                                     available_at = ?1, updated_at = ?1 \
                                 WHERE effect_id = ?2 AND status = 'running'",
                                (now_str.as_str(), id.as_str()),
                            )?;
                        }
                        for id in &recovery.cancel_ids {
                            tx.execute(
                                "UPDATE orchestration_v2_effect_outbox \
                                 SET status = 'cancelled', lease_owner = NULL, lease_expires_at = NULL, \
                                     completed_at = ?1, updated_at = ?1, last_error = 'outbox lease expired' \
                                 WHERE effect_id = ?2 AND status = 'running'",
                                (now_str.as_str(), id.as_str()),
                            )?;
                        }
                        continue;
                    }
                    let parsed = scoped_heads(raw_headers, &scope, opts.now_ms);
                    let Some(candidate) = plan_next_claim(&parsed, &opts) else {
                        let next_wake = compute_next_wake_at_ms(&parsed, &opts);
                        return Ok((None, next_wake));
                    };
                    let now_str = opts.now_ms.to_string();
                    let raw_json: String = {
                        let mut stmt = tx.prepare_cached(
                            "SELECT payload_json FROM orchestration_v2_effect_outbox WHERE effect_id = ?1",
                        )?;
                        stmt.query_row([candidate.effect_id.as_str()], |r| r.get(0))
                            .unwrap_or_default()
                    };
                    let decoded: Result<Value, _> = serde_json::from_str(&raw_json);
                    let Ok(payload) = decoded else {
                        // Corrupt-row fail-open: never wedge a thread's lane.
                        tx.execute(
                            "UPDATE orchestration_v2_effect_outbox \
                             SET status = 'failed', last_error = 'corrupt payload_json', \
                                 completed_at = ?1, updated_at = ?1 \
                             WHERE effect_id = ?2 AND status = 'pending'",
                            (now_str.as_str(), candidate.effect_id.as_str()),
                        )?;
                        continue;
                    };
                    let lease_exp_ms = opts.now_ms.saturating_add(lease_ttl);
                    let lease_exp = lease_exp_ms.to_string();
                    let updated = tx.execute(
                        "UPDATE orchestration_v2_effect_outbox \
                         SET status = 'running', attempt_count = attempt_count + 1, \
                             lease_owner = ?1, lease_expires_at = ?2, updated_at = ?3 \
                         WHERE effect_id = ?4 AND status = 'pending'",
                        (
                            worker.as_str(),
                            lease_exp.as_str(),
                            now_str.as_str(),
                            candidate.effect_id.as_str(),
                        ),
                    )?;
                    if updated == 0 {
                        continue;
                    }
                    let Some(mut claimed) = parsed
                        .into_iter()
                        .find(|r| r.effect_id == candidate.effect_id)
                    else {
                        return Ok((None, None));
                    };
                    claimed.status = OutboxStatus::Running;
                    claimed.attempt_count = candidate.next_attempt_count;
                    claimed.lease_owner = Some(worker);
                    claimed.lease_expires_at_ms = Some(lease_exp_ms);
                    claimed.source_run_id = payload
                        .get("sourceRunId")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    claimed.payload = payload;
                    return Ok((Some(claimed), None));
                }
            })
            .map_err(|e| RuntimeError::Effect {
                effect: String::from("claim_next"),
                reason: e.to_string(),
            })
    }

    pub fn has_claimable_now(&self, opts: ClaimPlanOptions) -> Result<bool, RuntimeError> {
        let scope = self.scope.clone();
        self.kernel
            .read(move |conn| {
                let raw = sql_load_outbox_headers!(conn);
                let rec = plan_expired_lease_recovery(&raw, opts.now_ms);
                if !rec.requeue_ids.is_empty() || !rec.cancel_ids.is_empty() {
                    return Ok(true);
                }
                let parsed = scoped_heads(raw, &scope, opts.now_ms);
                Ok(plan_next_claim(&parsed, &opts).is_some())
            })
            .map_err(|e| RuntimeError::Effect {
                effect: String::from("has_claimable_now"),
                reason: e.to_string(),
            })
    }

    /// Fenced heartbeat extending `lease_expires_at` only if `(running && lease_owner == worker_id && lease_expires_at > now_ms)`.
    pub fn heartbeat(
        &self,
        effect_id: &str,
        worker_id: &str,
        now_ms: i64,
    ) -> Result<(), RuntimeError> {
        self.heartbeat_fenced(effect_id, worker_id, None, now_ms)
    }

    pub fn heartbeat_fenced(
        &self,
        effect_id: &str,
        worker_id: &str,
        expected_attempt: Option<u32>,
        now_ms: i64,
    ) -> Result<(), RuntimeError> {
        let id = effect_id.to_owned();
        let worker = worker_id.to_owned();
        let now_str = now_ms.to_string();
        let exp_str = now_ms.saturating_add(self.lease_ttl_ms).to_string();
        let changed = self
            .kernel
            .submit_write(move |tx| {
                if !sql_check_lease_fence!(tx, id.as_str(), worker.as_str(), expected_attempt, now_ms)
                {
                    return Ok(0);
                }
                let n = tx.execute(
                    "UPDATE orchestration_v2_effect_outbox \
                     SET lease_expires_at = CASE \
                         WHEN lease_expires_at IS NOT NULL AND CAST(lease_expires_at AS INTEGER) > CAST(?1 AS INTEGER) \
                         THEN lease_expires_at ELSE ?1 END, \
                         updated_at = ?2 \
                     WHERE effect_id = ?3 AND status = 'running' AND lease_owner = ?4",
                    (exp_str.as_str(), now_str.as_str(), id.as_str(), worker.as_str()),
                )?;
                Ok(n)
            })
            .map_err(|e| RuntimeError::Effect {
                effect: effect_id.to_owned(),
                reason: e.to_string(),
            })?;
        if changed == 0 {
            return Err(RuntimeError::OutboxFenceViolation {
                effect_id: effect_id.to_owned(),
                worker_id: worker_id.to_owned(),
            });
        }
        Ok(())
    }

    /// Renews a batch of active leases in one SQLite write tx, returning effect IDs whose fence failed.
    pub fn heartbeat_batch(
        &self,
        leases: &[(String, String, u32)],
        now_ms: i64,
    ) -> Result<Vec<String>, RuntimeError> {
        if leases.is_empty() {
            return Ok(Vec::new());
        }
        let batch = leases.to_vec();
        let now_str = now_ms.to_string();
        let exp_str = now_ms.saturating_add(self.lease_ttl_ms).to_string();
        self.kernel
            .submit_write(move |tx| {
                let mut failed = Vec::new();
                for (id, worker, attempt) in &batch {
                    if !sql_check_lease_fence!(tx, id.as_str(), worker.as_str(), Some(*attempt), now_ms)
                    {
                        failed.push(id.clone());
                        continue;
                    }
                    let n = tx.execute(
                        "UPDATE orchestration_v2_effect_outbox \
                         SET lease_expires_at = CASE \
                             WHEN lease_expires_at IS NOT NULL AND CAST(lease_expires_at AS INTEGER) > CAST(?1 AS INTEGER) \
                             THEN lease_expires_at ELSE ?1 END, \
                             updated_at = ?2 \
                         WHERE effect_id = ?3 AND status = 'running' AND lease_owner = ?4 AND attempt_count = ?5",
                        (exp_str.as_str(), now_str.as_str(), id.as_str(), worker.as_str(), *attempt),
                    )?;
                    if n == 0 {
                        failed.push(id.clone());
                    }
                }
                Ok(failed)
            })
            .map_err(|e| RuntimeError::Effect {
                effect: String::from("heartbeat_batch"),
                reason: e.to_string(),
            })
    }

    pub fn succeed(&self, effect_id: &str, worker_id: &str, now_ms: i64) -> Result<(), RuntimeError> {
        self.settle_fenced(SettleReq::new(effect_id, worker_id, "succeeded", now_ms))
    }

    pub fn succeed_fenced(&self, effect_id: &str, worker_id: &str, attempt: u32, now_ms: i64) -> Result<(), RuntimeError> {
        self.settle_fenced(SettleReq::new(effect_id, worker_id, "succeeded", now_ms).attempt(attempt))
    }

    pub(crate) fn cancel_fenced(&self, effect_id: &str, worker_id: &str, attempt: u32, now_ms: i64) -> Result<(), RuntimeError> {
        self.settle_fenced(SettleReq::new(effect_id, worker_id, "cancelled", now_ms).attempt(attempt))
    }

    pub fn retry(&self, effect_id: &str, worker_id: &str, now_ms: i64, next_available_at_ms: i64, last_error: &str) -> Result<(), RuntimeError> {
        self.settle_fenced(SettleReq::new(effect_id, worker_id, "pending", now_ms).retry_at(next_available_at_ms, last_error))
    }

    pub fn retry_fenced(&self, effect_id: &str, worker_id: &str, attempt: u32, now_ms: i64, next_available_at_ms: i64, last_error: &str) -> Result<(), RuntimeError> {
        self.settle_fenced(SettleReq::new(effect_id, worker_id, "pending", now_ms).attempt(attempt).retry_at(next_available_at_ms, last_error))
    }

    pub fn fail(&self, effect_id: &str, worker_id: &str, now_ms: i64, last_error: &str) -> Result<(), RuntimeError> {
        self.settle_fenced(SettleReq::new(effect_id, worker_id, "failed", now_ms).error(last_error))
    }

    pub fn fail_fenced(&self, effect_id: &str, worker_id: &str, attempt: u32, now_ms: i64, last_error: &str) -> Result<(), RuntimeError> {
        self.settle_fenced(SettleReq::new(effect_id, worker_id, "failed", now_ms).attempt(attempt).error(last_error))
    }

    fn settle_fenced(&self, req: SettleReq<'_>) -> Result<(), RuntimeError> {
        let id = req.effect_id.to_owned();
        let worker = req.worker_id.to_owned();
        let now_str = req.now_ms.to_string();
        let avail_str = req.retry_at_ms.unwrap_or(req.now_ms).to_string();
        let completed = (req.next_status != "pending").then(|| now_str.clone());
        let err_owned = req.last_error.map(str::to_owned);
        let expected_attempt = req.expected_attempt;
        let next_status = req.next_status;
        let now_ms = req.now_ms;
        let changed = self
            .kernel
            .submit_write(move |tx| {
                if !sql_check_lease_fence!(tx, id.as_str(), worker.as_str(), expected_attempt, now_ms)
                {
                    return Ok(0);
                }
                let n = tx.execute(
                    "UPDATE orchestration_v2_effect_outbox \
                     SET status = ?1, lease_owner = NULL, lease_expires_at = NULL, \
                         available_at = CASE WHEN ?1 = 'pending' THEN ?2 ELSE available_at END, \
                         completed_at = ?3, updated_at = ?4, last_error = ?5 \
                     WHERE effect_id = ?6 AND status = 'running' AND lease_owner = ?7",
                    (
                        next_status,
                        avail_str.as_str(),
                        completed.as_deref(),
                        now_str.as_str(),
                        err_owned.as_deref(),
                        id.as_str(),
                        worker.as_str(),
                    ),
                )?;
                Ok(n)
            })
            .map_err(|e| RuntimeError::Effect {
                effect: req.effect_id.to_owned(),
                reason: e.to_string(),
            })?;
        if changed == 0 {
            return Err(RuntimeError::OutboxFenceViolation {
                effect_id: req.effect_id.to_owned(),
                worker_id: req.worker_id.to_owned(),
            });
        }
        Ok(())
    }

    /// Prunes up to `PRUNE_BATCH_SIZE` (500) settled succeeded/cancelled rows older than 7 days,
    /// retaining all failed rows and active restart continuation sources.
    pub fn prune_settled(
        &self,
        now_ms: i64,
        active_continuation_source_run_ids: BTreeSet<String>,
    ) -> Result<usize, RuntimeError> {
        let cutoff_ms = now_ms.saturating_sub(SETTLED_EFFECT_RETENTION_MS);
        self.kernel
            .submit_write(move |tx| {
                let mut prunable = Vec::new();
                let mut stmt = tx.prepare_cached(
                    "SELECT effect_id, effect_type, created_at, completed_at \
                     FROM orchestration_v2_effect_outbox \
                     WHERE status IN ('succeeded', 'cancelled')",
                )?;
                let mut rows = stmt.query([])?;
                while let Some(r) = rows.next()? {
                    if prunable.len() >= PRUNE_BATCH_SIZE {
                        break;
                    }
                    let effect_type_raw: String = r.get(1)?;
                    let Some(effect_type) = parse_effect_type(&effect_type_raw) else {
                        continue;
                    };
                    let created_at: String = r.get(2)?;
                    let completed_at: Option<String> = r.get(3)?;
                    let Some(settled_at) = completed_at
                        .as_deref()
                        .and_then(parse_timestamp_ms)
                        .or_else(|| parse_timestamp_ms(&created_at))
                    else {
                        continue;
                    };
                    if settled_at > cutoff_ms {
                        continue;
                    }
                    let effect_id: String = r.get(0)?;
                    if effect_type == OutboxEffectType::ProviderRuntimeContinue
                        && !active_continuation_source_run_ids.is_empty()
                    {
                        let mut p_stmt = tx.prepare_cached(
                            "SELECT payload_json FROM orchestration_v2_effect_outbox WHERE effect_id = ?1",
                        )?;
                        let raw_json: String = p_stmt
                            .query_row([effect_id.as_str()], |pr| pr.get(0))
                            .unwrap_or_default();
                        let source_run_id = serde_json::from_str::<Value>(&raw_json)
                            .ok()
                            .and_then(|v| v.get("sourceRunId").and_then(Value::as_str).map(str::to_owned));
                        if source_run_id
                            .as_deref()
                            .is_some_and(|id| active_continuation_source_run_ids.contains(id))
                        {
                            continue;
                        }
                    }
                    prunable.push(effect_id);
                }
                drop(rows);
                if prunable.is_empty() {
                    return Ok(0);
                }
                let ids_json = serde_json::to_string(&prunable).map_err(|e| {
                    SqliteError::WriteRejected {
                        reason: format!("serialize prune ids: {e}"),
                    }
                })?;
                let mut del_stmt = tx.prepare_cached(
                    "DELETE FROM orchestration_v2_effect_outbox \
                     WHERE effect_id IN (SELECT value FROM json_each(?1))",
                )?;
                let deleted = del_stmt.execute([ids_json.as_str()])?;
                Ok(deleted)
            })
            .map_err(|e| RuntimeError::Effect {
                effect: String::from("prune_settled"),
                reason: e.to_string(),
            })
    }

    pub fn list_rows(&self) -> Result<Vec<OutboxRow>, RuntimeError> {
        self.kernel
            .read(|conn| {
                let raw_rows = sql_load_outbox_rows!(conn, "");
                Ok(raw_rows
                    .into_iter()
                    .filter_map(|r| r.into_row().ok())
                    .collect())
            })
            .map_err(|e| RuntimeError::Effect {
                effect: String::from("list_rows"),
                reason: e.to_string(),
            })
    }
}
