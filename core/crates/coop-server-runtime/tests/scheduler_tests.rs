use std::sync::Arc;

use coop_server_runtime::{
    FixedOffsetResolver, FnOffsetResolver, MISSED_RUN_RECOVERY_WINDOW_MS, OverlapPolicy,
    ScheduledTaskEngine, ScheduledTaskRunContext, ScheduledTaskRunner, ScheduledTaskSpec,
    TaskSchedule, TriggerDisposition, TriggerSource, WebhookAuthMode, WebhookIngressRequest,
    compute_hmac_sha256_hex, compute_next_fixed_time_ms, scheduler::BoxRunFuture,
};
use parking_lot::Mutex;
use tokio::sync::watch;

struct MockRunner {
    runs: Mutex<Vec<(String, TriggerSource)>>,
    release: Option<watch::Receiver<bool>>,
    started: Option<watch::Sender<usize>>,
    cancelled_seen: Mutex<Vec<String>>,
}

impl ScheduledTaskRunner for MockRunner {
    fn run<'a>(&'a self, mut ctx: ScheduledTaskRunContext) -> BoxRunFuture<'a> {
        Box::pin(async move {
            let count = {
                let mut runs = self.runs.lock();
                runs.push((ctx.task.task_id.clone(), ctx.source.clone()));
                runs.len()
            };
            if let Some(started) = &self.started {
                let _ = started.send(count);
            }
            if let Some(mut release_rx) = self.release.clone() {
                tokio::select! {
                    _ = release_rx.wait_for(|v| *v) => {}
                    _ = ctx.cancel_rx.changed() => {
                        if ctx.is_cancelled() {
                            self.cancelled_seen.lock().push(ctx.task.task_id.clone());
                        }
                    }
                }
            }
            Ok(())
        })
    }
}

fn task_spec(
    id: &str,
    schedule: TaskSchedule,
    overlap_policy: OverlapPolicy,
    next_run_at_ms: Option<i64>,
) -> ScheduledTaskSpec {
    ScheduledTaskSpec {
        task_id: id.to_owned(),
        title: id.to_owned(),
        prompt: String::from("run"),
        project_id: String::from("proj-1"),
        enabled: true,
        schedule,
        overlap_policy,
        max_queue_len: 4,
        next_run_at_ms,
        last_run_at_ms: None,
    }
}

#[test]
fn fixed_time_handles_dst_spring_forward_gap_and_fall_back_no_double_fire()
-> Result<(), Box<dyn std::error::Error>> {
    // Day 0 = 1970-01-01 (Thursday).
    // Simulate US-like spring-forward at UTC 07:00 on day 0: offset switches -300 (EST) -> -240 (EDT).
    let spring_transition_utc = 7 * 3_600_000;
    let spring_tz = FnOffsetResolver(Arc::new(move |utc_ms| {
        if utc_ms < spring_transition_utc {
            -300
        } else {
            -240
        }
    }));
    // Local 02:30 falls in the non-existent spring-forward gap (02:00 EST -> 03:00 EDT).
    // Must snap cleanly to the exact transition instant (07:00 UTC = 03:00 EDT).
    let next = compute_next_fixed_time_ms(6 * 3_600_000, 2, 30, &[], &spring_tz)?;
    assert_eq!(next, spring_transition_utc);

    // Simulate fall-back at UTC 06:00 on day 0: offset switches -240 (EDT) -> -300 (EST).
    let fall_transition_utc = 6 * 3_600_000;
    let fall_tz = FnOffsetResolver(Arc::new(move |utc_ms| {
        if utc_ms < fall_transition_utc {
            -240
        } else {
            -300
        }
    }));
    // Local 01:30 occurs at 05:30 UTC (EDT) and again at 06:30 UTC (EST).
    // First call picks 05:30 UTC; next call after 05:30 UTC advances to next day (no double-fire!).
    let first = compute_next_fixed_time_ms(4 * 3_600_000, 1, 30, &[], &fall_tz)?;
    assert_eq!(first, 5 * 3_600_000 + 30 * 60_000);
    let second = compute_next_fixed_time_ms(first, 1, 30, &[], &fall_tz)?;
    assert_eq!(second, 86_400_000 + 6 * 3_600_000 + 30 * 60_000);

    // Positive-offset DST zone (UTC+10 -> UTC+11 at 16:00 UTC on day 0 = 02:00 -> 03:00 local day 1).
    let pos_spring_utc = 16 * 3_600_000;
    let pos_spring_tz = FnOffsetResolver(Arc::new(move |utc_ms| {
        if utc_ms < pos_spring_utc {
            600
        } else {
            660
        }
    }));
    let pos_next = compute_next_fixed_time_ms(14 * 3_600_000, 2, 30, &[], &pos_spring_tz)?;
    assert_eq!(pos_next, pos_spring_utc);
    Ok(())
}

#[tokio::test]
async fn scheduler_supports_all_5_kinds_and_10m_missed_run_startup_recovery()
-> Result<(), Box<dyn std::error::Error>> {
    let runner = Arc::new(MockRunner {
        runs: Mutex::new(Vec::new()),
        release: None,
        started: None,
        cancelled_seen: Mutex::new(Vec::new()),
    });
    let engine = ScheduledTaskEngine::new(
        None,
        runner.clone(),
        Arc::new(FixedOffsetResolver { offset_minutes: 0 }),
    );
    let now = 1_000_000_000i64;

    // 1. Interval (< 60s rejected)
    assert!(
        engine
            .upsert_task(
                task_spec(
                    "bad-int",
                    TaskSchedule::Interval { interval_ms: 5_000 },
                    OverlapPolicy::Skip,
                    None
                ),
                now
            )
            .is_err()
    );
    // Missed by 5 min (inside 10m window -> fires on startup recovery).
    engine.upsert_task(
        task_spec(
            "missed-recent",
            TaskSchedule::Interval { interval_ms: 120_000 },
            OverlapPolicy::Skip,
            Some(now - 5 * 60_000),
        ),
        now,
    )?;
    // Missed by 15 min (outside 10m window -> skipped on startup recovery).
    engine.upsert_task(
        task_spec(
            "missed-stale",
            TaskSchedule::FixedTime {
                hour: 12,
                minute: 0,
                weekdays: vec![],
            },
            OverlapPolicy::Skip,
            Some(now - MISSED_RUN_RECOVERY_WINDOW_MS - 60_000),
        ),
        now,
    )?;
    // 2. Once
    engine.upsert_task(
        task_spec(
            "once-1",
            TaskSchedule::Once { run_at_ms: now + 10_000 },
            OverlapPolicy::Skip,
            Some(now + 10_000),
        ),
        now,
    )?;
    // 3. Webhook (HMAC + Bearer)
    engine.upsert_task(
        task_spec(
            "hook-1",
            TaskSchedule::Webhook {
                auth: WebhookAuthMode::Either {
                    token: String::from("tok-123"),
                    secret: String::from("sec-xyz"),
                },
                queue_cap: 20,
            },
            OverlapPolicy::Skip,
            None,
        ),
        now,
    )?;
    // 4. LocalEvent (debounced 5s)
    engine.upsert_task(
        task_spec(
            "ev-1",
            TaskSchedule::LocalEvent {
                event_kind: String::from("git.push"),
                debounce_ms: 5_000,
            },
            OverlapPolicy::Skip,
            None,
        ),
        now,
    )?;

    let report = engine.recover_on_startup(now).await?;
    assert_eq!(report.missed_runs_fired, vec![String::from("missed-recent")]);
    assert_eq!(report.stale_runs_skipped, vec![String::from("missed-stale")]);

    // Webhook HMAC + Bearer + replay dedup.
    let body = b"{\"ref\":\"main\"}";
    let sig = format!("sha256={}", compute_hmac_sha256_hex("sec-xyz", body)?);
    let bad_auth = engine
        .trigger_webhook(
            WebhookIngressRequest {
                task_id: String::from("hook-1"),
                delivery_id: String::from("d0"),
                authorization_header: Some(String::from("Bearer wrong")),
                signature_header: None,
                replay_key: None,
                body: body.to_vec(),
            },
            now,
        )
        .await?;
    assert_eq!(bad_auth, TriggerDisposition::RejectedAuth);

    let ok_hmac = engine
        .trigger_webhook(
            WebhookIngressRequest {
                task_id: String::from("hook-1"),
                delivery_id: String::from("d1"),
                authorization_header: None,
                signature_header: Some(sig),
                replay_key: Some(String::from("rk-1")),
                body: body.to_vec(),
            },
            now,
        )
        .await?;
    assert_eq!(ok_hmac, TriggerDisposition::Started);
    let dup = engine
        .trigger_webhook(
            WebhookIngressRequest {
                task_id: String::from("hook-1"),
                delivery_id: String::from("d2"),
                authorization_header: Some(String::from("Bearer tok-123")),
                signature_header: None,
                replay_key: Some(String::from("rk-1")),
                body: body.to_vec(),
            },
            now,
        )
        .await?;
    assert_eq!(dup, TriggerDisposition::DuplicateReplay);

    // LocalEvent burst collapses into one run 5s after last event + Once fires & auto-disables.
    assert_eq!(engine.emit_local_event("git.push", now + 1_000), 1);
    assert_eq!(engine.emit_local_event("git.push", now + 3_000), 1);
    assert!(engine.tick_once(now + 7_000).await?.is_empty());
    let fired = engine.tick_once(now + 10_000).await?;
    assert_eq!(fired.len(), 2);
    engine.drain_active_runs().await;
    assert!(!engine.get_task("once-1").ok_or("missing once-1")?.enabled);
    Ok(())
}

#[tokio::test]
async fn scheduler_enforces_skip_queue_and_cancel_previous_overlap_policies()
-> Result<(), Box<dyn std::error::Error>> {
    let (release_tx, release_rx) = watch::channel(false);
    let (started_tx, mut started_rx) = watch::channel(0usize);
    let runner = Arc::new(MockRunner {
        runs: Mutex::new(Vec::new()),
        release: Some(release_rx),
        started: Some(started_tx),
        cancelled_seen: Mutex::new(Vec::new()),
    });
    let engine = ScheduledTaskEngine::new(
        None,
        runner.clone(),
        Arc::new(FixedOffsetResolver { offset_minutes: 0 }),
    );
    let now = 5_000_000i64;

    engine.upsert_task(
        task_spec("t-skip", TaskSchedule::Interval { interval_ms: 60_000 }, OverlapPolicy::Skip, None),
        now,
    )?;
    engine.upsert_task(
        task_spec("t-queue", TaskSchedule::Interval { interval_ms: 60_000 }, OverlapPolicy::Queue, None),
        now,
    )?;
    engine.upsert_task(
        task_spec(
            "t-cancel",
            TaskSchedule::Interval { interval_ms: 60_000 },
            OverlapPolicy::CancelPrevious,
            None,
        ),
        now,
    )?;

    // Skip policy drops overlapping trigger while active.
    assert_eq!(
        engine.dispatch_trigger("t-skip", TriggerSource::Scheduled, now).await?,
        TriggerDisposition::Started
    );
    assert_eq!(
        engine.dispatch_trigger("t-skip", TriggerSource::Scheduled, now + 1).await?,
        TriggerDisposition::Skipped
    );

    // Queue policy enqueues overlapping trigger and executes sequentially after active completes.
    assert_eq!(
        engine.dispatch_trigger("t-queue", TriggerSource::Scheduled, now).await?,
        TriggerDisposition::Started
    );
    assert_eq!(
        engine.dispatch_trigger("t-queue", TriggerSource::Scheduled, now + 1).await?,
        TriggerDisposition::Queued
    );

    // CancelPrevious signals previous run's cancel_rx and starts replacement immediately.
    assert_eq!(
        engine.dispatch_trigger("t-cancel", TriggerSource::Scheduled, now).await?,
        TriggerDisposition::Started
    );
    started_rx.wait_for(|&c| c >= 3).await?;
    assert_eq!(
        engine.dispatch_trigger("t-cancel", TriggerSource::Scheduled, now + 1).await?,
        TriggerDisposition::CancelledPreviousAndStarted
    );

    // Release active runs and allow queued follow-up to settle.
    let _ = release_tx.send(true);
    engine.drain_active_runs().await;

    let runs = runner.runs.lock();
    assert_eq!(runs.iter().filter(|(id, _)| id == "t-skip").count(), 1);
    assert_eq!(runs.iter().filter(|(id, _)| id == "t-queue").count(), 2);
    assert_eq!(runs.iter().filter(|(id, _)| id == "t-cancel").count(), 2);
    Ok(())
}

#[tokio::test]
async fn scheduler_blocks_without_ticks_when_idle_and_clears_after_once()
-> Result<(), Box<dyn std::error::Error>> {
    let runner = Arc::new(MockRunner {
        runs: Mutex::new(Vec::new()),
        release: None,
        started: None,
        cancelled_seen: Mutex::new(Vec::new()),
    });
    let engine = ScheduledTaskEngine::new(
        None,
        runner,
        Arc::new(FixedOffsetResolver { offset_minutes: 0 }),
    );
    assert_eq!(engine.due_hint().next_due_ms(), i64::MAX);

    // Idle wait must NOT wake up on a 10ms tick interval.
    let hint = engine.due_hint().clone();
    let tick_res = tokio::time::timeout(
        std::time::Duration::from_millis(40),
        hint.wait_for_tick_or_wake(std::time::Duration::from_millis(10)),
    )
    .await;
    assert!(tick_res.is_err(), "idle scheduler must not wake on periodic tick");

    // Scheduling a task wakes the idle waiter immediately.
    let waiter_hint = engine.due_hint().clone();
    let waiter = tokio::spawn(async move {
        waiter_hint
            .wait_for_tick_or_wake(std::time::Duration::from_secs(60))
            .await;
    });
    tokio::task::yield_now().await;
    engine.upsert_task(
        task_spec("once-idle", TaskSchedule::Once { run_at_ms: 2_000 }, OverlapPolicy::Skip, Some(2_000)),
        1_000,
    )?;
    tokio::time::timeout(std::time::Duration::from_millis(200), waiter).await??;

    // After Once fires and auto-disables, next_due_ms resets cleanly to idle (i64::MAX).
    let fired = engine.tick_once(2_000).await?;
    assert_eq!(fired.len(), 1);
    engine.drain_active_runs().await;
    assert_eq!(engine.due_hint().next_due_ms(), i64::MAX);
    Ok(())
}
