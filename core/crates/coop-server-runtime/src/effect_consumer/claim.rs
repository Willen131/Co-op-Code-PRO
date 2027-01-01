//! SQLite claim transaction and post-commit admission accounting.
use super::*;
use coop_orchestrator::{
    ClaimPlanOptions, OutboxStatus, plan_expired_lease_recovery, plan_next_claim,
};
use coop_primitives::OutboxLane;
use effect_outbox_sql::{compute_next_wake_at_ms, scoped_heads};

#[cfg(test)]
#[path = "claim_tests.rs"]
mod tests;

type AdmissionCheck = Arc<dyn Fn(&OutboxRow, usize) -> bool + Send + Sync>;
type ClaimHook = Arc<dyn Fn(&OutboxRow) + Send + Sync>;

#[derive(Clone)]
pub(super) struct Admission {
    allow: AdmissionCheck,
    claimed: ClaimHook,
}

impl OutboxStore {
    /// Admission is transient. Drain and lease recovery must still see the base scope.
    pub(crate) fn with_admission(mut self, allow: AdmissionCheck, claimed: ClaimHook) -> Self {
        self.admission = Some(Admission { allow, claimed });
        self
    }

    /// Claims the next eligible lane head atomically, marking corrupt payloads failed.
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
        let (row, wake, _) = self.claim_in_lane(worker_id, opts, None)?;
        if let Some(row) = &row {
            self.record_claim(row);
        }
        Ok((row, wake))
    }

    /// A lane's claim lock spans this transaction and its post-commit notification.
    /// The caller holds one hard permit for the candidate throughout.
    pub(crate) fn claim_in_lane(
        &self,
        worker_id: &str,
        opts: ClaimPlanOptions,
        lane: Option<(OutboxLane, Arc<tokio::sync::Semaphore>)>,
    ) -> Result<(Option<OutboxRow>, Option<i64>, bool), RuntimeError> {
        let worker = worker_id.to_owned();
        let lease_ttl = self.lease_ttl_ms;
        let scope = self.scope.clone();
        let selected = lane.as_ref().map(|(kind, _)| *kind);
        let admission = self.admission.as_ref().and_then(|admission| {
            if selected.is_some_and(|l| l != OutboxLane::Primary) {
                return None;
            }
            let allow = admission.allow.clone();
            let now = opts.now_ms;
            let concurrency = opts.concurrency;
            Some(Arc::new(move |row: &OutboxRow| {
                row.effect_type.lane() != OutboxLane::Primary
                    || row.available_at_ms > now
                    || allow(
                        row,
                        lane.as_ref()
                            .map_or(concurrency, |(_, slots)| slots.available_permits() + 1),
                    )
            }) as ClaimScope)
        });
        self.kernel
            .submit_write(move |tx| {
                let mut changed = false;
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
                                     completed_at = ?1, updated_at = ?1, last_error = 'outbox lease lost' \
                                 WHERE effect_id = ?2 AND status IN ('pending','running')",
                                (now_str.as_str(), id.as_str()),
                            )?;
                        }
                        changed = true;
                        continue;
                    }
                    let mut eligible = provider_rows(tx, raw_headers, &scope, &opts)?;
                    if let Some(selected) = selected {
                        eligible.retain(|row| row.effect_type.lane() == selected);
                    }
                    let parsed = scoped_heads(eligible, &admission, &opts);
                    let Some(candidate) = plan_next_claim(&parsed, &opts) else {
                        let next_wake = compute_next_wake_at_ms(&parsed, &opts);
                        return Ok((None, next_wake, changed));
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
                        changed = true;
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
                        changed = true;
                        continue;
                    }
                    let Some(mut claimed) = parsed
                        .into_iter()
                        .find(|r| r.effect_id == candidate.effect_id)
                    else {
                        return Ok((None, None, changed));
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
                    return Ok((Some(claimed), None, changed));
                }
            })
            .map_err(|e| RuntimeError::Effect {
                effect: String::from("claim_next"),
                reason: e.to_string(),
            })
    }

    pub(crate) fn record_claim(&self, row: &OutboxRow) {
        if let Some(admission) = &self.admission
            && row.effect_type.lane() == OutboxLane::Primary
        {
            (admission.claimed)(row);
        }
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
                let parsed = provider_rows(conn, raw, &scope, &opts)?;
                Ok(plan_next_claim(&parsed, &opts).is_some())
            })
            .map_err(|e| RuntimeError::Effect {
                effect: String::from("has_claimable_now"),
                reason: e.to_string(),
            })
    }
}

/// Evaluate workspace dependencies before narrowing to one worker lane. A
/// committed rollback can be waiting for live authorization in the provider.
fn provider_rows(
    conn: &rusqlite::Connection,
    mut rows: Vec<OutboxRow>,
    scope: &Option<ClaimScope>,
    opts: &ClaimPlanOptions,
) -> Result<Vec<OutboxRow>, SqliteError> {
    use OutboxEffectType::*;
    let mut workspace = std::collections::HashMap::new();
    let mut skip_restore = std::collections::HashSet::new();
    for row in &rows {
        let blocks = match row.effect_type {
            CheckpointCapture => ProviderThreadRollback,
            ProviderThreadRollback => {
                // Keep the hot header scan covering. Only an explicit JSON
                // boolean false opts a rollback out of workspace serialization.
                let skip = conn
                    .prepare_cached(
                        "SELECT EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox
                         WHERE effect_id=?1 AND CASE WHEN json_valid(payload_json)
                         THEN json_type(payload_json,'$.restoreFiles') END IS 'false')",
                    )?
                    .query_row([&row.effect_id], |r| r.get::<_, bool>(0))?;
                if skip {
                    skip_restore.insert(row.rowid);
                    continue;
                }
                CheckpointCapture
            }
            _ => continue,
        };
        let order = if row.status == OutboxStatus::Running {
            i64::MIN
        } else {
            row.rowid
        };
        let first = workspace
            .entry((row.thread_id.clone(), blocks))
            .or_insert(order);
        *first = (*first).min(order);
    }
    // Provider steers and approval replies are leased by the live run itself.
    // They have no pool deadline, and must never strand a stop behind them.
    if let Some(accept) = scope {
        rows.retain(|row| match row.status {
            OutboxStatus::Pending => accept(row),
            OutboxStatus::Running => {
                row.lease_expires_at_ms.is_some()
                    || !matches!(row.effect_type, ProviderTurnSteer | RuntimeRequestRespond)
            }
            _ => false,
        });
    }
    let mut barriers = std::collections::HashMap::<String, i64>::new();
    for row in &rows {
        if scope.is_some()
            && matches!(
                row.effect_type.lane(),
                OutboxLane::Control | OutboxLane::Housekeeping
            )
        {
            let first = barriers.entry(row.thread_id.clone()).or_insert(row.rowid);
            *first = (*first).min(row.rowid);
        }
    }
    // Test only lane heads so a blocked rewind cannot be overtaken by its tail.
    let eligible: ClaimScope = Arc::new(move |row| match row.effect_type {
        ProviderThreadRollback if skip_restore.contains(&row.rowid) => true,
        ProviderThreadRollback | CheckpointCapture => workspace
            .get(&(row.thread_id.clone(), row.effect_type))
            .is_none_or(|prior| *prior > row.rowid),
        _ if row.effect_type.lane() == OutboxLane::Primary => barriers
            .get(&row.thread_id)
            .is_none_or(|prior| *prior > row.rowid),
        _ => true,
    });
    Ok(scoped_heads(rows, &Some(eligible), opts))
}
