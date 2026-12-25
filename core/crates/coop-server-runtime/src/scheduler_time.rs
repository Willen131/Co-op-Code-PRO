//! @layer L3
//! @purpose DST-safe local wall-clock FixedTime calculator and HMAC-SHA256 / Bearer webhook verifier
//! @invariants Zero external chrono dependency; handles spring-forward gaps & fall-back repeated hours deterministically; constant-time auth compare
//! @public-surface LocalOffsetResolver, FixedOffsetResolver, WebhookAuthMode, verify_webhook_auth, compute_next_fixed_time_ms, unix_ms_to_civil_date

use std::sync::Arc;

use hmac::{Hmac, Mac as _};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::RuntimeError;

type HmacSha256 = Hmac<Sha256>;

pub const MILLIS_PER_MINUTE: i64 = 60_000;
pub const MILLIS_PER_DAY: i64 = 86_400_000;

/// Resolves UTC offset in minutes (east of UTC, e.g. UTC-5 = -300, UTC+8 = +480) for a given UTC epoch ms.
pub trait LocalOffsetResolver: Send + Sync {
    fn utc_offset_minutes_at(&self, utc_ms: i64) -> i32;
}

/// Fixed UTC offset resolver (default UTC = 0, or explicit offset).
#[derive(Debug, Clone, Copy, Default)]
pub struct FixedOffsetResolver {
    pub offset_minutes: i32,
}

impl LocalOffsetResolver for FixedOffsetResolver {
    fn utc_offset_minutes_at(&self, _utc_ms: i64) -> i32 {
        self.offset_minutes
    }
}

/// Closure-backed offset resolver for custom/test DST rules.
pub struct FnOffsetResolver(pub Arc<dyn Fn(i64) -> i32 + Send + Sync>);

impl LocalOffsetResolver for FnOffsetResolver {
    fn utc_offset_minutes_at(&self, utc_ms: i64) -> i32 {
        (self.0)(utc_ms)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CivilDate {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    /// Weekday: 0 = Sunday, 1 = Monday, ..., 6 = Saturday.
    pub weekday: u8,
}

/// Howard Hinnant's civil-from-days algorithm (exact for all proleptic Gregorian dates).
pub fn days_to_civil(days_since_epoch: i64) -> CivilDate {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = (y + i64::from(m <= 2)) as i32;
    // 1970-01-01 was Thursday (4).
    let weekday = ((days_since_epoch + 4).rem_euclid(7)) as u8;
    CivilDate {
        year,
        month: m as u8,
        day: d as u8,
        weekday,
    }
}

pub fn unix_ms_to_local_day_and_minute(utc_ms: i64, offset_minutes: i32) -> (i64, u16) {
    let local_ms = utc_ms.saturating_add(i64::from(offset_minutes) * MILLIS_PER_MINUTE);
    let day = local_ms.div_euclid(MILLIS_PER_DAY);
    let rem_ms = local_ms.rem_euclid(MILLIS_PER_DAY);
    let minute = (rem_ms / MILLIS_PER_MINUTE) as u16;
    (day, minute)
}

/// Computes the next UTC epoch ms strictly greater than `after_utc_ms` for local wall-clock
/// `(hour, minute)` filtered by `weekdays` (empty = every day, 0=Sun..6=Sat), handling both
/// DST spring-forward gaps (snaps to first valid instant after gap) and fall-back overlaps
/// (fires once on the first occurrence without double-firing).
pub fn compute_next_fixed_time_ms(
    after_utc_ms: i64,
    hour: u8,
    minute: u8,
    weekdays: &[u8],
    tz: &dyn LocalOffsetResolver,
) -> Result<i64, RuntimeError> {
    if hour > 23 || minute > 59 {
        return Err(RuntimeError::ScheduledTask {
            task: String::from("fixed_time"),
            reason: format!("invalid wall-clock time {hour:02}:{minute:02}"),
        });
    }
    let target_minute = i64::from(hour) * 60 + i64::from(minute);
    let start_offset = tz.utc_offset_minutes_at(after_utc_ms);
    let (start_day, _) = unix_ms_to_local_day_and_minute(after_utc_ms, start_offset);

    for day_delta in -1..=14 {
        let local_day = start_day + day_delta;
        let civil = days_to_civil(local_day);
        if !weekdays.is_empty() && !weekdays.contains(&civil.weekday) {
            continue;
        }
        let target_local_ms = local_day * MILLIS_PER_DAY + target_minute * MILLIS_PER_MINUTE;
        let candidate = resolve_local_wall_clock_to_utc(target_local_ms, start_offset, tz);
        if candidate > after_utc_ms {
            return Ok(candidate);
        }
    }
    Err(RuntimeError::ScheduledTask {
        task: String::from("fixed_time"),
        reason: String::from("no matching weekday found in search window"),
    })
}

/// Resolves a local wall-clock timestamp (ms since local epoch) to UTC epoch ms:
/// - Normal time: exact unique UTC instant.
/// - Fall-back repeated hour: returns the earlier (first) occurrence.
/// - Spring-forward non-existent gap: returns the exact transition instant immediately after the gap.
fn resolve_local_wall_clock_to_utc(
    target_local_ms: i64,
    initial_offset_minutes: i32,
    tz: &dyn LocalOffsetResolver,
) -> i64 {
    let initial_utc = target_local_ms - i64::from(initial_offset_minutes) * MILLIS_PER_MINUTE;
    let est_off = tz.utc_offset_minutes_at(initial_utc);
    let est_utc = target_local_ms - i64::from(est_off) * MILLIS_PER_MINUTE;
    let off_before = tz.utc_offset_minutes_at(est_utc - 3 * 3_600_000);
    let off_after = tz.utc_offset_minutes_at(est_utc + 3 * 3_600_000);

    // Check candidate using the earlier offset first (picks first occurrence during fall-back).
    let cand1 = target_local_ms - i64::from(off_before) * MILLIS_PER_MINUTE;
    if tz.utc_offset_minutes_at(cand1) == off_before {
        return cand1;
    }
    // Check candidate using the later offset.
    let cand2 = target_local_ms - i64::from(off_after) * MILLIS_PER_MINUTE;
    if tz.utc_offset_minutes_at(cand2) == off_after {
        return cand2;
    }
    // Neither offset round-trips -> target falls inside a spring-forward DST gap!
    // Binary search the exact UTC transition instant in [cand2, cand1] where offset flips.
    let (mut lo, mut hi) = if cand1 < cand2 {
        (cand1, cand2)
    } else {
        (cand2, cand1)
    };
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if tz.utc_offset_minutes_at(mid) == off_before {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

/// Authentication mode for scheduled task webhooks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WebhookAuthMode {
    Bearer { token: String },
    HmacSha256 { secret: String },
    Either { token: String, secret: String },
}

/// Verifies either `Authorization: Bearer <token>` or HMAC-SHA256 signature (`sha256=<hex>` or raw hex)
/// using constant-time byte comparison.
pub fn verify_webhook_auth(
    mode: &WebhookAuthMode,
    authorization_header: Option<&str>,
    signature_header: Option<&str>,
    body: &[u8],
) -> bool {
    match mode {
        WebhookAuthMode::Bearer { token } => verify_bearer(authorization_header, token),
        WebhookAuthMode::HmacSha256 { secret } => verify_hmac_sha256(signature_header, secret, body),
        WebhookAuthMode::Either { token, secret } => {
            verify_bearer(authorization_header, token)
                || verify_hmac_sha256(signature_header, secret, body)
        }
    }
}

pub fn compute_hmac_sha256_hex(secret: &str, body: &[u8]) -> Result<String, RuntimeError> {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).map_err(|_| {
        RuntimeError::ScheduledTask {
            task: String::from("webhook"),
            reason: String::from("invalid HMAC secret key"),
        }
    })?;
    mac.update(body);
    let bytes = mac.finalize().into_bytes();
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

fn verify_bearer(header: Option<&str>, expected_token: &str) -> bool {
    if expected_token.is_empty() {
        return false;
    }
    let Some(raw) = header else {
        return false;
    };
    let Some(provided) = raw
        .strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))
    else {
        return false;
    };
    ct_eq_bytes(provided.trim().as_bytes(), expected_token.as_bytes())
}

fn verify_hmac_sha256(header: Option<&str>, secret: &str, body: &[u8]) -> bool {
    if secret.is_empty() {
        return false;
    }
    let Some(raw) = header else {
        return false;
    };
    let provided = raw
        .trim()
        .strip_prefix("sha256=")
        .or_else(|| raw.trim().strip_prefix("SHA256="))
        .unwrap_or_else(|| raw.trim())
        .to_ascii_lowercase();
    let Ok(expected) = compute_hmac_sha256_hex(secret, body) else {
        return false;
    };
    ct_eq_bytes(provided.as_bytes(), expected.as_bytes())
}

pub(crate) fn ct_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    let max_len = a.len().max(b.len());
    let mut diff = u8::from(a.len() != b.len());
    for i in 0..max_len {
        let ba = a.get(i).copied().unwrap_or(0);
        let bb = b.get(i).copied().unwrap_or(0);
        diff |= ba ^ bb;
    }
    std::hint::black_box(diff) == 0
}
