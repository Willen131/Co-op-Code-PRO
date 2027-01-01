//! Delegate admission is driven by worker events and the caller's millisecond clock.
use std::collections::HashMap;

use serde_json::Value;

use crate::effect_outbox_store::effect_outbox_sql::parse_timestamp_ms;

const OBSERVATION_MS: i64 = 30_000;
const MAX_RECOVERY_WINDOW: usize = 24;
const BACKOFF_MS: i64 = 2_000;
const IDLE_RESET_MS: i64 = 5 * 60_000;

pub(super) type LaunchKey = (String, String);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DelegateClaimFilter {
    ForegroundOnly,
    SkipBlockedOrStarting,
    SkipBlocked,
}

impl DelegateClaimFilter {
    pub(super) fn for_free(free: usize) -> Self {
        match free {
            0 | 1 => Self::ForegroundOnly,
            2 => Self::SkipBlockedOrStarting,
            _ => Self::SkipBlocked,
        }
    }
}

#[derive(Default)]
pub(super) struct DelegateLaunches {
    pools: HashMap<LaunchKey, Pool>,
}

#[derive(Default)]
struct Pool {
    launches: HashMap<String, Launch>,
    pressure: Pressure,
    blocked_until: i64,
    next_at: i64,
    reduced_at: i64,
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
enum Pressure {
    #[default]
    Healthy,
    Probing,
    Recovering(usize),
}

impl Pressure {
    fn limit(self) -> Option<usize> {
        match self {
            Self::Healthy => None,
            Self::Probing => Some(1),
            Self::Recovering(limit) => Some(limit),
        }
    }

    fn success(&mut self) {
        if let Some(limit) = self.limit() {
            *self = if limit + 1 >= MAX_RECOVERY_WINDOW {
                Self::Healthy
            } else {
                Self::Recovering(limit + 1)
            };
        }
    }
}

enum Launch {
    Starting { at: i64 },
    Running { at: i64, observe_until: i64 },
    // Keep only active run IDs so a late 429 still counts, while success counts once.
    Observed,
}

impl Pool {
    fn recent(&self) -> usize {
        self.launches
            .values()
            .filter(|launch| !matches!(launch, Launch::Observed))
            .count()
    }

    fn limited(&mut self, now: i64, until: i64, recent: usize) {
        let limit = self.pressure.limit();
        if limit.is_none() || now.saturating_sub(self.reduced_at) >= OBSERVATION_MS {
            // Discount the refused launch and leave headroom for a foreground turn.
            let smaller = (limit.unwrap_or(MAX_RECOVERY_WINDOW) - 1).min(recent.saturating_sub(2));
            self.pressure = if smaller <= 1 {
                Pressure::Probing
            } else {
                Pressure::Recovering(smaller)
            };
            self.reduced_at = now;
        }
        self.blocked_until = self.blocked_until.max(until);
        self.next_at = self.next_at.max(self.blocked_until);
    }

    fn expire(&mut self, now: i64) {
        for launch in self.launches.values_mut() {
            if let Launch::Running { at, observe_until } = *launch
                && observe_until <= now
            {
                if at >= self.blocked_until {
                    self.pressure.success();
                }
                *launch = Launch::Observed;
            }
        }
        if self.pressure != Pressure::Healthy
            && now >= self.blocked_until.saturating_add(IDLE_RESET_MS)
            && self.recent() == 0
        {
            self.pressure = Pressure::Healthy;
        }
    }
}

impl DelegateLaunches {
    pub(super) fn allows(&self, key: &LaunchKey, filter: DelegateClaimFilter, now: i64) -> bool {
        if filter == DelegateClaimFilter::ForegroundOnly {
            return false;
        }
        let Some(pool) = self.pools.get(key) else {
            return true;
        };
        if filter == DelegateClaimFilter::SkipBlockedOrStarting
            && pool
                .launches
                .values()
                .any(|launch| matches!(launch, Launch::Starting { .. }))
        {
            return false;
        }
        pool.pressure
            .limit()
            .is_none_or(|limit| now >= pool.next_at && pool.recent() < limit)
    }

    pub(super) fn starting(&mut self, key: &LaunchKey, run: &str, now: i64) {
        let pool = self.pools.entry(key.clone()).or_default();
        if pool.launches.contains_key(run) {
            return;
        }
        pool.launches
            .insert(run.to_owned(), Launch::Starting { at: now });
        if let Some(limit) = pool.pressure.limit() {
            let spacing = (BACKOFF_MS as usize).div_ceil(limit) as i64;
            pool.next_at = pool.blocked_until.max(now.saturating_add(spacing));
        }
    }

    pub(super) fn running(&mut self, key: &LaunchKey, run: &str, now: i64) {
        if let Some(launch) = self
            .pools
            .get_mut(key)
            .and_then(|pool| pool.launches.get_mut(run))
            && let Launch::Starting { at } = *launch
        {
            *launch = Launch::Running {
                at,
                observe_until: now.saturating_add(OBSERVATION_MS),
            };
        }
    }

    pub(super) fn finish(&mut self, key: &LaunchKey, run: &str, failure: Option<&Value>, now: i64) {
        let Some(pool) = self.pools.get_mut(key) else {
            return;
        };
        let Some(launch) = pool.launches.remove(run) else {
            return;
        };
        if let Some(until) = failure.and_then(|failure| pressure_deadline(failure, now)) {
            pool.limited(now, until, pool.recent() + 1);
        } else if failure.is_none()
            && let Launch::Starting { at } | Launch::Running { at, .. } = launch
            && at >= pool.blocked_until
        {
            pool.pressure.success();
        }
        if pool.launches.is_empty() && pool.pressure == Pressure::Healthy {
            self.pools.remove(key);
        }
    }

    pub(super) fn next_deadline(&self, now: i64) -> Option<i64> {
        self.pools
            .values()
            .filter_map(|pool| {
                let observation = pool
                    .launches
                    .values()
                    .filter_map(|launch| match launch {
                        Launch::Running { observe_until, .. } if *observe_until > now => {
                            Some(*observe_until)
                        }
                        _ => None,
                    })
                    .min();
                let opening = pool
                    .pressure
                    .limit()
                    .filter(|limit| pool.next_at > now && pool.recent() < *limit)
                    .map(|_| pool.next_at);
                observation.into_iter().chain(opening).min()
            })
            .min()
    }

    /// Run before selecting work. Idle pools age out lazily without a maintenance timer.
    pub(super) fn expire(&mut self, now: i64) {
        self.pools.retain(|_, pool| {
            pool.expire(now);
            !pool.launches.is_empty() || pool.pressure != Pressure::Healthy
        });
    }
}

fn pressure_signal(raw: &str) -> bool {
    let text = raw.to_ascii_lowercase().replace(['_', '-'], " ");
    text.contains("rate limit")
        || text.contains("usage limit")
        || text.contains("usagelimitexceeded")
        || text.contains("too many requests")
        || text
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| matches!(word, "429" | "529" | "overloaded" | "serveroverloaded"))
}

// CLI drivers can flatten provider errors and HTTP headers into a single message.
fn inline_hint<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let (_, tail) = text.split_once(key)?;
    tail.trim_start_matches([' ', ':', '=', '"', '\''])
        .split([' ', ',', ';', '}', '"', '\'', '\r', '\n'])
        .next()
}

fn pressure_deadline(failure: &Value, now: i64) -> Option<i64> {
    let code = &failure["code"];
    let message = failure.as_str().or_else(|| failure["message"].as_str());
    if !matches!(code.as_i64(), Some(429 | 529))
        && ![code.as_str(), failure["class"].as_str(), message]
            .into_iter()
            .flatten()
            .any(pressure_signal)
    {
        return None;
    }

    // Retry-After uses seconds. Provider adapters can also report an explicit ms delay.
    let text = message.unwrap_or_default().to_ascii_lowercase();
    let retry = [
        ("retry_after", 1000),
        ("retryAfter", 1000),
        ("retry-after", 1000),
        ("retry_after_ms", 1),
        ("retryAfterMs", 1),
    ]
    .into_iter()
    .filter_map(|(key, scale)| {
        let value = &failure[key];
        let delay = value.as_i64().or_else(|| {
            let raw = value
                .as_str()
                .or_else(|| inline_hint(&text, &key.to_ascii_lowercase()))?;
            raw.trim().parse().ok()
        })?;
        now.checked_add(delay.checked_mul(scale)?)
    });
    let reset = ["reset_at", "resetAt"].into_iter().filter_map(|key| {
        let value = &failure[key];
        let at = value.as_i64().or_else(|| {
            parse_timestamp_ms(
                value
                    .as_str()
                    .or_else(|| inline_hint(&text, &key.to_ascii_lowercase()))?,
            )
        })?;
        if (1_000_000_000..10_000_000_000).contains(&at) {
            Some(at * 1000)
        } else {
            Some(at)
        }
    });
    Some(
        retry
            .chain(reset)
            // Stale unit conversions (e.g. nanoseconds as ms) must not permanently
            // wedge a provider or overflow the platform's deadline representation.
            .filter(|at| *at > now && *at <= now.saturating_add(366 * 86_400_000))
            .max()
            .unwrap_or_else(|| now.saturating_add(BACKOFF_MS)),
    )
}

#[cfg(test)]
mod tests;
