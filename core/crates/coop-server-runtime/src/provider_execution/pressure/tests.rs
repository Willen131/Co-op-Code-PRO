use super::DelegateClaimFilter::{ForegroundOnly, SkipBlocked, SkipBlockedOrStarting};
use super::*;
use serde_json::json;

fn key() -> LaunchKey {
    ("custom".into(), "mini".into())
}

fn limited() -> DelegateLaunches {
    let mut launches = DelegateLaunches::default();
    launches.starting(&key(), "refused", 0);
    launches.finish(&key(), "refused", Some(&json!("HTTP 429")), 0);
    launches
}

#[test]
fn reserve_foreground_and_avoid_competing_starts_for_the_same_key() {
    let mut launches = DelegateLaunches::default();
    for free in 0..=1 {
        assert_eq!(DelegateClaimFilter::for_free(free), ForegroundOnly);
    }
    assert_eq!(DelegateClaimFilter::for_free(2), SkipBlockedOrStarting);
    assert_eq!(DelegateClaimFilter::for_free(3), SkipBlocked);
    assert!(!launches.allows(&key(), ForegroundOnly, 0));
    launches.starting(&key(), "a", 1);
    launches.starting(&key(), "b", 2);
    launches.running(&key(), "a", 3);
    assert!(!launches.allows(&key(), SkipBlockedOrStarting, 3));
    assert!(launches.allows(&key(), SkipBlocked, 3));
    assert!(launches.allows(&("custom".into(), "pro".into()), SkipBlockedOrStarting, 3));
    launches.finish(&key(), "b", Some(&json!("cancelled")), 4);
    assert!(launches.allows(&key(), SkipBlockedOrStarting, 4));
    launches.finish(&key(), "a", None, 5);
    assert!(launches.pools.is_empty());
    assert_eq!(launches.next_deadline(5), None);
}

#[test]
fn detect_provider_limit_signals_without_blocking_generic_failures() {
    for failure in [
        json!("HTTP status: 429"),
        json!("rate limit exceeded"),
        json!("529"),
        json!({"code": 429}),
        json!({"code": "rate_limit"}),
        json!({"code": "provider.rate-limit"}),
        json!({"code": "api_error_529"}),
        json!({"code": "serverOverloaded"}),
        json!({"class": "usage_limit"}),
        json!({"message": "API overloaded"}),
    ] {
        assert_eq!(pressure_deadline(&failure, 8), Some(2008), "{failure}");
    }
    for failure in [
        json!("error 1429 or 5290"),
        json!("timeout"),
        json!({"class":"permission_error","code":"401","retry_after": 20}),
        json!(null),
    ] {
        assert_eq!(pressure_deadline(&failure, 8), None, "{failure}");
    }
}

#[test]
fn provider_timing_wins_when_valid_and_uses_the_later_of_both_hints() {
    let now = 1_700_000_000_000;
    for (failure, delay) in [
        (json!("HTTP 429 Retry-After: 12"), 12_000),
        (json!("rate_limit retry_after=6"), 6000),
        (json!("usage_limit reset_at=2023-11-14T22:13:24.250Z"), 4250),
        (json!({"code":529,"message":"retry_after_ms=1250"}), 1250),
        (
            json!({"code": 429, "retry_after": "8", "reset_at": now+100}),
            8000,
        ),
        (
            json!({"code": 429, "retry_after": 1, "reset_at": now+5000}),
            5000,
        ),
        (json!({"code": 429, "retryAfterMs": 250}), 250),
        (json!("HTTP 429 retryAfterMs=1250"), 1250),
        (json!("usage_limit resetAt=1700000003"), 3000),
        (json!({"code": 429, "reset_at": i64::MAX}), BACKOFF_MS),
        (json!({"code": 529, "reset_at": 1_700_000_003}), 3000),
        (
            json!({"class":"usage_limit", "resetAt": "2023-11-14T22:13:24.250Z"}),
            4250,
        ),
        (
            json!({"code":"429", "retry_after": -2, "reset_at": now-1}),
            BACKOFF_MS,
        ),
        (
            json!({"code":"529", "retry_after": i64::MAX, "reset_at":"invalid"}),
            BACKOFF_MS,
        ),
    ] {
        assert_eq!(
            pressure_deadline(&failure, now),
            Some(now + delay),
            "{failure}"
        );
    }
}

#[test]
fn probe_is_isolated_and_each_success_grows_the_window_until_healthy() {
    let mut launches = limited();
    assert_eq!(launches.next_deadline(0), Some(BACKOFF_MS));
    assert!(launches.allows(&("other".into(), "mini".into()), SkipBlocked, 1));
    assert!(launches.allows(&("custom".into(), "pro".into()), SkipBlocked, 1));
    assert_eq!(launches.pools[&key()].pressure, Pressure::Probing);
    let mut now = BACKOFF_MS;
    for limit in 1..MAX_RECOVERY_WINDOW {
        assert!(!launches.allows(&key(), SkipBlocked, now - 1));
        assert!(launches.allows(&key(), SkipBlocked, now));
        let run = limit.to_string();
        launches.starting(&key(), &run, now);
        launches.finish(&key(), &run, None, now);
        launches.finish(&key(), &run, None, now);
        if limit + 1 < MAX_RECOVERY_WINDOW {
            assert_eq!(
                launches.pools[&key()].pressure,
                Pressure::Recovering(limit + 1)
            );
            now += (BACKOFF_MS as usize).div_ceil(limit) as i64;
            assert_eq!(launches.next_deadline(now - 1), Some(now));
        }
    }
    assert!(launches.pools.is_empty());
    assert!(launches.allows(&key(), SkipBlocked, now));
    assert_eq!(launches.next_deadline(now), None);
}

#[test]
fn observation_begins_on_acceptance_and_success_is_counted_only_once() {
    let mut launches = limited();
    launches.starting(&key(), "waiting", 2_000);
    launches.starting(&key(), "waiting", 2_500);
    launches.running(&key(), "waiting", 3_000);
    launches.running(&key(), "waiting", 3_500);
    let due = 3_000 + OBSERVATION_MS;
    assert_eq!(launches.next_deadline(3_500), Some(due));
    launches.expire(due - 1);
    assert!(!launches.allows(&key(), SkipBlocked, due - 1));
    launches.expire(due);
    assert!(launches.allows(&key(), SkipBlocked, due));
    assert_eq!(launches.next_deadline(due), None);
    launches.expire(due + 1);
    launches.finish(&key(), "waiting", None, due + 2);
    assert_eq!(launches.pools[&key()].pressure, Pressure::Recovering(2));
}

#[test]
fn late_refusal_still_blocks_and_duplicate_terminal_does_not_extend_it() {
    let mut launches = DelegateLaunches::default();
    launches.starting(&key(), "a", 0);
    launches.running(&key(), "a", 0);
    launches.expire(OBSERVATION_MS);
    let failure = json!({"code":"overloaded", "retry_after": 9});
    launches.finish(&key(), "a", Some(&failure), OBSERVATION_MS);
    launches.finish(&key(), "a", Some(&failure), OBSERVATION_MS + 1);
    assert_eq!(
        launches.next_deadline(OBSERVATION_MS),
        Some(OBSERVATION_MS + 9_000)
    );
}

#[test]
fn concurrent_refusals_extend_deadline_without_reducing_more_than_once_per_window() {
    let mut launches = DelegateLaunches::default();
    for run in ["a", "b", "c", "d", "e"] {
        launches.starting(&key(), run, 0);
    }
    let failure = json!("429");
    launches.finish(&key(), "a", Some(&failure), 1);
    assert_eq!(launches.pools[&key()].pressure, Pressure::Recovering(3));
    launches.finish(&key(), "b", Some(&json!({"code":429, "retry_after": 4})), 2);
    launches.finish(&key(), "c", Some(&failure), 3);
    launches.finish(&key(), "d", None, 4);
    assert_eq!(launches.pools[&key()].pressure, Pressure::Recovering(3));
    assert_eq!(launches.next_deadline(4), Some(4002));
    assert!(!launches.allows(&key(), SkipBlocked, 4001));
    assert!(launches.allows(&key(), SkipBlocked, 4002));
    launches.finish(&key(), "e", Some(&failure), OBSERVATION_MS + 1);
    assert_eq!(launches.pools[&key()].pressure, Pressure::Probing);
}

#[test]
fn idle_and_expired_keys_do_not_generate_repeated_wakes() {
    let mut launches = limited();
    launches.expire(BACKOFF_MS);
    assert_eq!(launches.next_deadline(BACKOFF_MS), None);
    launches.expire(BACKOFF_MS + IDLE_RESET_MS);
    assert!(launches.pools.is_empty());
    assert_eq!(launches.next_deadline(BACKOFF_MS + IDLE_RESET_MS), None);
}

#[test]
fn wake_for_the_first_opening_and_respect_concurrent_observations() {
    let mut launches = limited();
    let second = ("custom".into(), "other".into());
    launches.starting(&second, "b", 1);
    launches.finish(
        &second,
        "b",
        Some(&json!({"code": 429, "retry_after": 5})),
        2,
    );
    assert_eq!(launches.next_deadline(3), Some(2000));
    launches.starting(&key(), "probe", 2000);
    launches.finish(&key(), "probe", None, 2001);
    launches.starting(&key(), "first", 4000);
    launches.running(&key(), "first", 4001);
    assert!(!launches.allows(&key(), SkipBlocked, 4999));
    assert!(launches.allows(&key(), SkipBlocked, 5000));
    launches.starting(&key(), "second", 5000);
    launches.running(&key(), "second", 5001);
    assert_eq!(launches.next_deadline(5001), Some(5002));
    assert_eq!(launches.next_deadline(5002), Some(34001));
    assert!(!launches.allows(&key(), SkipBlocked, 6000));
    launches.expire(34001);
    assert!(launches.allows(&key(), SkipBlocked, 34001));
    assert_eq!(launches.next_deadline(34001), Some(35001));
}
