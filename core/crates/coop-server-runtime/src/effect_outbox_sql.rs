//! @layer L3
//! @purpose SQLite row decoding, header-only claim loading, and idle-zero next-wake computation for OutboxStore
//! @invariants Claim/has_claimable_now/reconcile load headers only (no payload_json, no ORDER BY temp B-tree)
//! @public-surface parse_effect_type, parse_outbox_status

use std::collections::BTreeMap;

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

pub(crate) fn compute_next_wake_at_ms(rows: &[OutboxRow], opts: &ClaimPlanOptions) -> Option<i64> {
    if opts.concurrency == 0 {
        return None;
    }
    let mut busy_expiry: BTreeMap<(&str, OutboxLane), i64> = BTreeMap::new();
    let mut running_title_generations = 0usize;
    let mut min_title_expiry: Option<i64> = None;
    let mut lane_heads: BTreeMap<(&str, OutboxLane), &OutboxRow> = BTreeMap::new();
    let mut min_running_expiry: Option<i64> = None;
    for row in rows {
        let lane = row.effect_type.lane();
        if row.status == OutboxStatus::Running {
            if let Some(exp) = row.lease_expires_at_ms {
                let wake = exp.max(opts.now_ms);
                min_running_expiry = Some(min_running_expiry.map_or(wake, |e| e.min(wake)));
                if exp > opts.now_ms {
                    let key = (row.thread_id.as_str(), lane);
                    busy_expiry
                        .entry(key)
                        .and_modify(|curr| *curr = (*curr).min(exp))
                        .or_insert(exp);
                    if lane == OutboxLane::TitleGeneration {
                        running_title_generations += 1;
                        min_title_expiry = Some(min_title_expiry.map_or(exp, |e| e.min(exp)));
                    }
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
    let title_capped =
        (opts.concurrency > 1 || opts.max_running_title_generations_override.is_some())
            && running_title_generations >= title_cap;
    let mut next_wake: Option<i64> = min_running_expiry;
    for ((thread_id, lane), head) in lane_heads {
        if let Some(&exp) = busy_expiry.get(&(thread_id, lane)) {
            next_wake = Some(next_wake.map_or(exp, |e| e.min(exp)));
            continue;
        }
        if lane == OutboxLane::TitleGeneration && title_capped {
            if let Some(exp) = min_title_expiry {
                next_wake = Some(next_wake.map_or(exp, |e| e.min(exp)));
            }
            continue;
        }
        let wake_at = head.available_at_ms.max(opts.now_ms);
        next_wake = Some(next_wake.map_or(wake_at, |e| e.min(wake_at)));
    }
    next_wake
}

macro_rules! sql_load_outbox_headers {
    ($conn:expr) => {{
        use crate::effect_outbox_store::effect_outbox_sql::{
            parse_effect_type, parse_ms_timestamp, parse_opt_ms_timestamp, parse_outbox_status,
        };
        let mut stmt = $conn.prepare_cached(
            "SELECT rowid, effect_id, thread_id, effect_type, status, \
                    attempt_count, available_at, created_at, completed_at, lease_owner, lease_expires_at \
             FROM orchestration_v2_effect_outbox \
             WHERE status IN ('pending', 'running')",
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
    now_ms: i64,
) -> Vec<OutboxRow> {
    let Some(eligible) = scope else { return rows };
    // Check eligibility only after finding lane heads. Skipping an unsupported head
    // would let a later provider start overtake an unhandled control effect.
    let mut heads = BTreeMap::new();
    let mut scoped_lanes = std::collections::BTreeSet::new();
    for row in &rows {
        let key = (&row.thread_id, row.effect_type.lane());
        if row.status == OutboxStatus::Running {
            let expired = row.lease_expires_at_ms.is_some_and(|exp| exp <= now_ms);
            if !expired {
                heads.insert(key, i64::MIN);
            }
            continue;
        }
        let head = heads.entry(key).or_insert(row.rowid);
        *head = (*head).min(row.rowid);
        if eligible(row) {
            scoped_lanes.insert(key);
        }
    }
    rows.iter()
        .filter(|r| {
            let key = (&r.thread_id, r.effect_type.lane());
            if r.status == OutboxStatus::Running {
                let expired = r.lease_expires_at_ms.is_some_and(|exp| exp <= now_ms);
                return !expired && scoped_lanes.contains(&key);
            }
            heads.get(&key) == Some(&r.rowid)
                && r.status == OutboxStatus::Pending
                && eligible(r)
        })
        .cloned()
        .collect()
}
