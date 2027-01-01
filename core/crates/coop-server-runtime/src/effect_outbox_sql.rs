//! SQLite row decoding, header-only claim loading, and idle-zero next-wake computation for OutboxStore
//! Claims load headers and only the restoreFiles flag for workspace ordering.

use std::collections::{HashMap, HashSet};

use coop_orchestrator::{
    ClaimPlanOptions, OutboxEffectType, OutboxRow, OutboxStatus, max_running_title_generations,
};
use coop_primitives::OutboxLane;
use coop_sqlite::SqliteError;
use serde_json::Value;

pub fn parse_effect_type(raw: &str) -> Option<OutboxEffectType> {
    match raw {
        "provider-runtime.continue" => Some(OutboxEffectType::ProviderRuntimeContinue),
        "provider-session.detach" => Some(OutboxEffectType::ProviderSessionDetach),
        "provider-thread.rollback" => Some(OutboxEffectType::ProviderThreadRollback),
        "checkpoint.capture" => Some(OutboxEffectType::CheckpointCapture),
        "scheduled-tasks.cleanup" => Some(OutboxEffectType::ScheduledTasksCleanup),
        "terminal.cleanup" => Some(OutboxEffectType::TerminalCleanup),
        "preview.cleanup" => Some(OutboxEffectType::PreviewCleanup),
        "attachment.cleanup" => Some(OutboxEffectType::AttachmentCleanup),
        "thread-title.generate" => Some(OutboxEffectType::ThreadTitleGenerate),
        "delegated-tasks.stop" => Some(OutboxEffectType::DelegatedTasksStop),
        "provider-session.apply-model-selection" => {
            Some(OutboxEffectType::ProviderSessionApplyModelSelection)
        }
        "provider-session.apply-runtime-policy" => {
            Some(OutboxEffectType::ProviderSessionApplyRuntimePolicy)
        }
        "provider-session.apply-thread-title" => {
            Some(OutboxEffectType::ProviderSessionApplyThreadTitle)
        }
        "provider-turn.start" => Some(OutboxEffectType::ProviderTurnStart),
        "provider-turn.interrupt" => Some(OutboxEffectType::ProviderTurnInterrupt),
        "provider-turn.steer" => Some(OutboxEffectType::ProviderTurnSteer),
        "provider-turn.restart" => Some(OutboxEffectType::ProviderTurnRestart),
        "runtime-request.respond" => Some(OutboxEffectType::RuntimeRequestRespond),
        _ => None,
    }
}

pub fn parse_outbox_status(raw: &str) -> Option<OutboxStatus> {
    match raw {
        "pending" => Some(OutboxStatus::Pending),
        "running" => Some(OutboxStatus::Running),
        "succeeded" => Some(OutboxStatus::Succeeded),
        "failed" => Some(OutboxStatus::Failed),
        "cancelled" => Some(OutboxStatus::Cancelled),
        _ => None,
    }
}

pub(crate) fn parse_iso8601_to_epoch_ms(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.len() < 19 {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes.get(4) != Some(&b'-')
        || bytes.get(7) != Some(&b'-')
        || !matches!(bytes.get(10), Some(b'T' | b't' | b' '))
        || bytes.get(13) != Some(&b':')
        || bytes.get(16) != Some(&b':')
    {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    let hour: i64 = s.get(11..13)?.parse().ok()?;
    let minute: i64 = s.get(14..16)?.parse().ok()?;
    let second: i64 = s.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }
    let mut rest = s.get(19..)?;
    let mut millis: i64 = 0;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits_len = after_dot
            .bytes()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if digits_len == 0 {
            return None;
        }
        let frac = after_dot.get(..digits_len)?;
        let mut padded = [b'0'; 3];
        for (i, b) in frac.bytes().take(3).enumerate() {
            padded[i] = b;
        }
        millis = std::str::from_utf8(&padded).ok()?.parse().ok()?;
        rest = after_dot.get(digits_len..)?;
    }
    let tz_offset_ms: i64 = if rest.is_empty() || rest == "Z" || rest == "z" {
        0
    } else {
        let sign = rest
            .bytes()
            .next()
            .filter(|b| matches!(b, b'+' | b'-'))?;
        let tz = rest.get(1..)?;
        let (hh_str, mm_str) = if let Some((h, m)) = tz.split_once(':') {
            (h, m)
        } else if tz.len() == 4 {
            (tz.get(0..2)?, tz.get(2..4)?)
        } else {
            return None;
        };
        let hh: i64 = hh_str.parse().ok()?;
        let mm: i64 = mm_str.parse().ok()?;
        if hh > 23 || mm > 59 {
            return None;
        }
        let abs = (hh * 3600 + mm * 60) * 1_000;
        if sign == b'+' { abs } else { -abs }
    };
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m_adj = i64::from(month) + if month > 2 { -3 } else { 9 };
    let doy = (153 * m_adj + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days
        .checked_mul(86_400)?
        .checked_add(hour * 3_600 + minute * 60 + second)?;
    secs.checked_mul(1_000)?
        .checked_add(millis)?
        .checked_sub(tz_offset_ms)
}

pub(crate) fn parse_timestamp_ms(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    trimmed
        .parse::<i64>()
        .ok()
        .or_else(|| parse_iso8601_to_epoch_ms(trimmed))
}

pub(crate) fn normalize_outbox_ts_ms(raw: &str) -> String {
    let ms = parse_timestamp_ms(raw).unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    });
    ms.to_string()
}

pub(crate) fn parse_ms_timestamp(raw: &str) -> i64 {
    parse_timestamp_ms(raw).unwrap_or(0)
}

pub(crate) fn parse_opt_ms_timestamp(raw: Option<&str>) -> Option<i64> {
    raw.and_then(parse_timestamp_ms)
}

pub(crate) struct RawOutboxRow {
    pub(crate) rowid: i64,
    pub(crate) effect_id: String,
    pub(crate) thread_id: String,
    pub(crate) effect_type: String,
    pub(crate) payload_json: String,
    pub(crate) status: String,
    pub(crate) attempt_count: u32,
    pub(crate) available_at: String,
    pub(crate) created_at: String,
    pub(crate) completed_at: Option<String>,
    pub(crate) lease_owner: Option<String>,
    pub(crate) lease_expires_at: Option<String>,
}

impl RawOutboxRow {
    pub(crate) fn into_row(self) -> Result<OutboxRow, SqliteError> {
        let effect_type =
            parse_effect_type(&self.effect_type).ok_or_else(|| SqliteError::WriteRejected {
                reason: format!("unknown effect_type `{}`", self.effect_type),
            })?;
        let status =
            parse_outbox_status(&self.status).ok_or_else(|| SqliteError::WriteRejected {
                reason: format!("unknown outbox status `{}`", self.status),
            })?;
        let payload: Value = serde_json::from_str(&self.payload_json).unwrap_or(Value::Null);
        let source_run_id = payload
            .get("sourceRunId")
            .and_then(Value::as_str)
            .map(str::to_owned);
        Ok(OutboxRow {
            rowid: self.rowid,
            effect_id: self.effect_id,
            thread_id: self.thread_id,
            effect_type,
            status,
            available_at_ms: parse_ms_timestamp(&self.available_at),
            created_at_ms: parse_ms_timestamp(&self.created_at),
            settled_at_ms: self.completed_at.as_deref().map(parse_ms_timestamp),
            attempt_count: self.attempt_count,
            lease_owner: self.lease_owner,
            lease_expires_at_ms: parse_opt_ms_timestamp(self.lease_expires_at.as_deref()),
            source_run_id,
            payload,
        })
    }
}

type LaneKey<'a> = (&'a str, OutboxLane);

fn lane_key(row: &OutboxRow) -> LaneKey<'_> {
    (&row.thread_id, row.effect_type.lane())
}

fn pending_lane_heads(
    rows: &[OutboxRow],
    exclude_restart_continuations: bool,
) -> HashMap<LaneKey<'_>, &OutboxRow> {
    let mut heads: HashMap<LaneKey<'_>, &OutboxRow> = HashMap::new();
    for row in rows {
        if row.status != OutboxStatus::Pending {
            continue;
        }
        if exclude_restart_continuations
            && row.effect_type == OutboxEffectType::ProviderRuntimeContinue
        {
            continue;
        }
        let head = heads.entry(lane_key(row)).or_insert(row);
        if row.rowid < head.rowid {
            *head = row;
        }
    }
    heads
}

pub(crate) fn compute_next_wake_at_ms(rows: &[OutboxRow], opts: &ClaimPlanOptions) -> Option<i64> {
    if opts.concurrency == 0 {
        return None;
    }
    let mut busy_lanes = HashSet::new();
    let mut running_title_generations = 0usize;
    let mut housekeeping = 0;
    let mut busy_expiry: Option<i64> = None;
    for row in rows.iter().filter(|row| row.status == OutboxStatus::Running) {
        // Every expiry drives recovery. A missing deadline still occupies the lane.
        if let Some(exp) = row.lease_expires_at_ms {
            if exp <= opts.now_ms {
                return Some(opts.now_ms);
            }
            busy_expiry = Some(busy_expiry.map_or(exp, |earliest| earliest.min(exp)));
        }
        let key = lane_key(row);
        busy_lanes.insert(key);
        housekeeping += usize::from(key.1 == OutboxLane::Housekeeping);
        if key.1 == OutboxLane::TitleGeneration {
            running_title_generations += 1;
        }
    }
    let title_cap = opts
        .max_running_title_generations_override
        .unwrap_or_else(|| max_running_title_generations(opts.concurrency));
    let title_capped =
        (opts.concurrency > 1 || opts.max_running_title_generations_override.is_some())
            && running_title_generations >= title_cap;
    pending_lane_heads(rows, opts.exclude_restart_continuations)
        .into_iter()
        .filter(|(key, _)| {
            !(busy_lanes.contains(key)
                || key.1 == OutboxLane::TitleGeneration && title_capped
                || key.1 == OutboxLane::Housekeeping && housekeeping >= opts.concurrency.max(2) - 1)
        })
        .map(|(_, head)| head.available_at_ms.max(opts.now_ms))
        .chain(busy_expiry)
        .min()
}

pub(super) const CLAIM_HEADERS: &str =
    "SELECT rowid, effect_id, thread_id, effect_type, status, \
            attempt_count, available_at, created_at, completed_at, lease_owner, lease_expires_at \
     FROM orchestration_v2_effect_outbox WHERE status IN ('pending', 'running')";
pub(super) const PRUNE_CANDIDATES: &str =
    "SELECT effect_id, effect_type, created_at, completed_at \
     FROM orchestration_v2_effect_outbox WHERE status IN ('succeeded', 'cancelled')";

macro_rules! sql_load_outbox_headers {
    ($conn:expr) => {{
        use crate::effect_outbox_store::effect_outbox_sql::{
            parse_effect_type, parse_ms_timestamp, parse_opt_ms_timestamp, parse_outbox_status,
        };
        let mut stmt = $conn.prepare_cached(
            crate::effect_outbox_store::effect_outbox_sql::CLAIM_HEADERS,
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, u32>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, Option<String>>(8)?,
                    r.get::<_, Option<String>>(9)?,
                    r.get::<_, Option<String>>(10)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows.into_iter()
            .filter_map(
                |(rowid, effect_id, thread_id, eff_raw, st_raw, attempt_count, available_at, created_at, completed_at, lease_owner, lease_expires_at)| {
                    Some(OutboxRow {
                        rowid,
                        effect_id,
                        thread_id,
                        effect_type: parse_effect_type(&eff_raw)?,
                        status: parse_outbox_status(&st_raw)?,
                        available_at_ms: parse_ms_timestamp(&available_at),
                        created_at_ms: parse_ms_timestamp(&created_at),
                        settled_at_ms: completed_at.as_deref().map(parse_ms_timestamp),
                        attempt_count,
                        lease_owner,
                        lease_expires_at_ms: parse_opt_ms_timestamp(lease_expires_at.as_deref()),
                        source_run_id: None,
                        payload: Value::Null,
                    })
                },
            )
            .collect::<Vec<_>>()
    }};
}

macro_rules! sql_load_outbox_rows {
    ($conn:expr, $where_clause:literal) => {{
        let mut stmt = $conn.prepare_cached(concat!(
            "SELECT rowid, effect_id, thread_id, effect_type, payload_json, status, \
                    attempt_count, available_at, created_at, completed_at, lease_owner, lease_expires_at \
             FROM orchestration_v2_effect_outbox",
            $where_clause,
            " ORDER BY rowid ASC"
        ))?;
        let rows = stmt
            .query_map([], |r| {
                Ok(crate::effect_outbox_store::effect_outbox_sql::RawOutboxRow {
                    rowid: r.get(0)?,
                    effect_id: r.get(1)?,
                    thread_id: r.get(2)?,
                    effect_type: r.get(3)?,
                    payload_json: r.get(4)?,
                    status: r.get(5)?,
                    attempt_count: r.get::<_, u32>(6)?,
                    available_at: r.get(7)?,
                    created_at: r.get(8)?,
                    completed_at: r.get(9)?,
                    lease_owner: r.get(10)?,
                    lease_expires_at: r.get(11)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows
    }};
}

pub(crate) use sql_load_outbox_headers;
pub(crate) use sql_load_outbox_rows;

macro_rules! sql_check_lease_fence {
    ($tx:expr, $effect_id:expr, $worker_id:expr, $expected_attempt:expr, $now_ms:expr) => {{
        use coop_orchestrator::{OutboxRow, check_lease_fence_at};
        use crate::effect_outbox_store::effect_outbox_sql::{
            parse_effect_type, parse_ms_timestamp, parse_opt_ms_timestamp, parse_outbox_status,
        };
        let mut stmt = $tx.prepare_cached(
            "SELECT rowid, thread_id, effect_type, status, attempt_count, \
                    available_at, created_at, completed_at, lease_owner, lease_expires_at \
             FROM orchestration_v2_effect_outbox WHERE effect_id = ?1",
        )?;
        let mut rows = stmt.query([$effect_id])?;
        let ok = if let Some(r) = rows.next()? {
            let eff_raw: String = r.get(2)?;
            let st_raw: String = r.get(3)?;
            if let (Some(effect_type), Some(status)) =
                (parse_effect_type(&eff_raw), parse_outbox_status(&st_raw))
            {
                let avail: String = r.get(5)?;
                let created: String = r.get(6)?;
                let completed: Option<String> = r.get(7)?;
                let lease_owner: Option<String> = r.get(8)?;
                let lease_exp: Option<String> = r.get(9)?;
                let row = OutboxRow {
                    rowid: r.get(0)?,
                    effect_id: $effect_id.to_owned(),
                    thread_id: r.get(1)?,
                    effect_type,
                    status,
                    available_at_ms: parse_ms_timestamp(&avail),
                    created_at_ms: parse_ms_timestamp(&created),
                    settled_at_ms: completed.as_deref().map(parse_ms_timestamp),
                    attempt_count: r.get(4)?,
                    lease_owner,
                    lease_expires_at_ms: parse_opt_ms_timestamp(lease_exp.as_deref()),
                    source_run_id: None,
                    payload: serde_json::Value::Null,
                };
                check_lease_fence_at(&row, $worker_id, $expected_attempt, Some($now_ms)).is_ok()
            } else {
                false
            }
        } else {
            false
        };
        drop(rows);
        ok
    }};
}

pub(crate) use sql_check_lease_fence;

pub(crate) type ClaimScope = std::sync::Arc<dyn Fn(&OutboxRow) -> bool + Send + Sync>;

pub(crate) fn scoped_heads(
    rows: Vec<OutboxRow>,
    scope: &Option<ClaimScope>,
    opts: &ClaimPlanOptions,
) -> Vec<OutboxRow> {
    let Some(eligible) = scope else { return rows };
    // An unsupported head blocks only its own (thread, lane). Check scope once per head.
    let mut heads = pending_lane_heads(&rows, opts.exclude_restart_continuations);
    heads.retain(|_, head| eligible(head));
    rows.iter()
        .filter(|row| {
            let key = lane_key(row);
            if row.status == OutboxStatus::Running {
                // Recovery deadlines and quotas apply even without an eligible successor.
                return row.lease_expires_at_ms.is_none_or(|exp| exp > opts.now_ms);
            }
            heads.get(&key).is_some_and(|head| head.rowid == row.rowid)
        })
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use coop_orchestrator::{OutboxEffectType::*, plan_next_claim};
    use std::sync::Arc;

    #[test]
    fn outbox_queries_avoid_temporary_sorting() -> Result<(), Box<dyn std::error::Error>> {
        let path = std::env::temp_dir().join(format!("outbox-plan-{:032x}", rand::random::<u128>()));
        std::fs::create_dir(&path)?;
        let kernel = coop_sqlite::SqliteKernel::open(&path.join("plan.sqlite"))?;
        for sql in [CLAIM_HEADERS, PRUNE_CANDIDATES] {
            let plan = kernel.read(|conn| {
                let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
                Ok(stmt.query_map([], |row| row.get::<_, String>(3))?
                    .collect::<Result<Vec<_>, _>>()?)
            })?;
            assert!(plan.iter().any(|step| step.contains("orchestration_v2_effect_outbox")), "{sql}: {plan:?}");
            assert!(!plan.iter().any(|step| step.contains("TEMP B-TREE")), "{sql}: {plan:?}");
        }
        drop(kernel);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }

    fn pending(rowid: i64, effect_type: OutboxEffectType, available_at_ms: i64) -> OutboxRow {
        OutboxRow {
            rowid,
            effect_id: rowid.to_string(),
            thread_id: "t".into(),
            effect_type,
            status: OutboxStatus::Pending,
            available_at_ms,
            created_at_ms: 0,
            settled_at_ms: None,
            attempt_count: 0,
            lease_owner: None,
            lease_expires_at_ms: None,
            source_run_id: None,
            payload: Value::Null,
        }
    }

    #[test]
    fn scoped_wake_tracks_only_unblocked_heads_and_lease_recovery() {
        let mut primary = pending(1, ProviderTurnStart, 0);
        primary.status = OutboxStatus::Running;
        primary.lease_expires_at_ms = Some(90);
        let rows = vec![
            pending(6, RuntimeRequestRespond, 0),
            pending(4, TerminalCleanup, 0),
            pending(2, ProviderTurnSteer, 0),
            primary,
            pending(3, CheckpointCapture, 10),
            pending(5, ProviderTurnInterrupt, 30),
        ];
        let scope: ClaimScope = Arc::new(|row| row.effect_type != CheckpointCapture);
        let rows = scoped_heads(rows, &Some(scope), &ClaimPlanOptions::default());
        let mut opts = ClaimPlanOptions::default();
        assert!(plan_next_claim(&rows, &opts).is_none());
        assert_eq!(compute_next_wake_at_ms(&rows, &opts), Some(30));
        opts.now_ms = 30;
        assert_eq!(plan_next_claim(&rows, &opts).map(|c| c.rowid), Some(5));
        let remaining = rows.into_iter().filter(|r| r.rowid != 5).collect::<Vec<_>>();
        assert_eq!(compute_next_wake_at_ms(&remaining, &opts), Some(90));
    }

    #[test]
    fn scoped_title_quota_counts_other_threads_even_without_a_lease_deadline() {
        let opts = ClaimPlanOptions {
            concurrency: 2,
            ..Default::default()
        };
        let scope: ClaimScope = Arc::new(|row| row.thread_id == "t");
        for expiry in [Some(70), None] {
            let mut running = pending(1, ThreadTitleGenerate, 0);
            running.thread_id = "other".into();
            running.status = OutboxStatus::Running;
            running.lease_expires_at_ms = expiry;
            let rows = scoped_heads(
                vec![running, pending(2, ThreadTitleGenerate, 0)],
                &Some(scope.clone()),
                &opts,
            );
            assert!(plan_next_claim(&rows, &opts).is_none());
            assert_eq!(compute_next_wake_at_ms(&rows, &opts), expiry);
        }
    }

    #[test]
    fn scoped_restart_filter_preserves_expiry_even_without_successors() {
        let opts = ClaimPlanOptions { exclude_restart_continuations: true, ..Default::default() };
        let scope: ClaimScope = Arc::new(|_| true);
        let mut leased = pending(1, CheckpointCapture, 0);
        leased.status = OutboxStatus::Running;
        leased.lease_expires_at_ms = Some(50);
        let rows = scoped_heads(
            vec![leased, pending(2, ProviderRuntimeContinue, 0), pending(3, ProviderTurnStart, 60)],
            &Some(scope), &opts,
        );
        assert!(rows.iter().any(|row| row.rowid == 3));
        assert_eq!(compute_next_wake_at_ms(&rows, &opts), Some(50));
    }

    #[test]
    fn undated_lease_blocks_only_its_own_lane_without_immediate_retries() {
        let mut running = pending(1, CheckpointCapture, 0);
        running.status = OutboxStatus::Running;
        let rows = [
            running,
            pending(2, TerminalCleanup, 0),
            pending(3, ProviderRuntimeContinue, 0),
            pending(4, ProviderTurnStart, 40),
        ];
        let opts = ClaimPlanOptions {
            exclude_restart_continuations: true,
            ..Default::default()
        };
        assert!(plan_next_claim(&rows, &opts).is_none());
        assert_eq!(compute_next_wake_at_ms(&rows, &opts), Some(40));
    }
}
