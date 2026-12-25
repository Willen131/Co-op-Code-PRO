//! @layer L3
//! @purpose Scheduled task data types, DueHint wakeup coordinator, schedule validation, and SQLite persistence
//! @invariants Interval >= 60s; DueHint uses 10m idle skip hint; all 5 schedule kinds typed
//! @public-surface SCHEDULER_TICK_MS, MISSED_RUN_RECOVERY_WINDOW_MS, IDLE_SKIP_HINT_MS, MIN_INTERVAL_MS, DEFAULT_WEBHOOK_QUEUE_CAP, TaskSchedule, OverlapPolicy, ScheduledTaskSpec, TriggerSource, TriggerDisposition, WebhookIngressRequest, DueHint

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use coop_sqlite::SqliteKernel;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::RuntimeError;
use crate::scheduler_time::{
    LocalOffsetResolver, WebhookAuthMode, compute_next_fixed_time_ms,
};

pub const SCHEDULER_TICK_MS: u64 = 5_000;
pub const MISSED_RUN_RECOVERY_WINDOW_MS: i64 = 10 * 60 * 1_000;
pub const IDLE_SKIP_HINT_MS: i64 = 10 * 60 * 1_000;
pub const MIN_INTERVAL_MS: i64 = 60_000;
pub const DEFAULT_WEBHOOK_QUEUE_CAP: usize = 20;
pub const MAX_WEBHOOK_REPLAY_KEYS: usize = 1_024;

#[derive(Default)]
pub(crate) struct WebhookReplayWindow {
    order: std::collections::VecDeque<String>,
    seen: std::collections::HashSet<String>,
}

impl WebhookReplayWindow {
    pub(crate) fn contains(&self, key: &str) -> bool {
        self.seen.contains(key)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.seen.len()
    }

    pub(crate) fn insert(&mut self, key: String) {
        if self.seen.insert(key.clone()) {
            self.order.push_back(key);
            while self.seen.len() > MAX_WEBHOOK_REPLAY_KEYS {
                if let Some(oldest) = self.order.pop_front() {
                    self.seen.remove(&oldest);
                } else {
                    break;
                }
            }
        }
    }
}

/// All 5 Co-op Code schedule kinds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TaskSchedule {
    Interval {
        interval_ms: i64,
    },
    FixedTime {
        hour: u8,
        minute: u8,
        #[serde(default)]
        weekdays: Vec<u8>,
    },
    Once {
        run_at_ms: i64,
    },
    Webhook {
        auth: WebhookAuthMode,
        #[serde(default = "default_queue_cap")]
        queue_cap: usize,
    },
    LocalEvent {
        event_kind: String,
        debounce_ms: i64,
    },
}

fn default_queue_cap() -> usize {
    DEFAULT_WEBHOOK_QUEUE_CAP
}

/// Single-active-run overlap policy for a scheduled task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlapPolicy {
    #[default]
    Skip,
    Queue,
    CancelPrevious,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledTaskSpec {
    pub task_id: String,
    pub title: String,
    pub prompt: String,
    pub project_id: String,
    pub enabled: bool,
    pub schedule: TaskSchedule,
    #[serde(default)]
    pub overlap_policy: OverlapPolicy,
    #[serde(default = "default_queue_cap")]
    pub max_queue_len: usize,
    pub next_run_at_ms: Option<i64>,
    pub last_run_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TriggerSource {
    Scheduled,
    MissedRunRecovery,
    Webhook {
        delivery_id: String,
        body: String,
    },
    LocalEvent {
        event_kind: String,
        coalesced_count: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerDisposition {
    Started,
    Skipped,
    Queued,
    CancelledPreviousAndStarted,
    RejectedQueueFull,
    RejectedAuth,
    DuplicateReplay,
}

#[derive(Debug, Clone)]
pub struct WebhookIngressRequest {
    pub task_id: String,
    pub delivery_id: String,
    pub authorization_header: Option<String>,
    pub signature_header: Option<String>,
    pub replay_key: Option<String>,
    pub body: Vec<u8>,
}

/// Immediate wakeup hint coordinating the 5s global tick and 10m idle SQL skip hint.
#[derive(Clone, Default)]
pub struct DueHint {
    next_due_ms: Arc<AtomicI64>,
    wake: Arc<Notify>,
}

impl DueHint {
    pub fn new() -> Self {
        Self {
            next_due_ms: Arc::new(AtomicI64::new(i64::MAX)),
            wake: Arc::new(Notify::new()),
        }
    }

    pub fn hint_due_at(&self, due_at_ms: i64) {
        let mut prev = self.next_due_ms.load(Ordering::Acquire);
        while due_at_ms < prev {
            match self.next_due_ms.compare_exchange_weak(
                prev,
                due_at_ms,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    self.wake.notify_waiters();
                    return;
                }
                Err(actual) => prev = actual,
            }
        }
    }

    pub fn wake_now(&self) {
        self.next_due_ms.store(0, Ordering::Release);
        self.wake.notify_waiters();
    }

    pub fn set_next_due_ms(&self, next_due_ms: Option<i64>) {
        let target = next_due_ms.unwrap_or(i64::MAX);
        if self.next_due_ms.swap(target, Ordering::AcqRel) != target {
            self.wake.notify_waiters();
        }
    }

    pub fn clear_idle(&self) {
        self.set_next_due_ms(None);
    }

    pub fn reset_idle(&self, now_ms: i64) {
        self.next_due_ms
            .store(now_ms.saturating_add(IDLE_SKIP_HINT_MS), Ordering::Release);
    }

    pub fn next_due_ms(&self) -> i64 {
        self.next_due_ms.load(Ordering::Acquire)
    }

    /// Blocks purely on `Notify` when idle (`i64::MAX`); otherwise waits up to `tick_interval` or wake.
    pub async fn wait_for_tick_or_wake(&self, tick_interval: Duration) {
        let notified = self.wake.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.next_due_ms.load(Ordering::Acquire) == i64::MAX {
            notified.await;
            return;
        }
        let deadline = tokio::time::Instant::now() + tick_interval;
        tokio::select! {
            biased;
            _ = notified => {}
            _ = tokio::time::sleep_until(deadline) => {}
        }
    }

    /// Sleeps until the exact next due timestamp (zero periodic wakeups when idle).
    pub async fn wait_until_due_or_wake(&self, now_fn: impl Fn() -> i64) {
        let notified = self.wake.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let due = self.next_due_ms.load(Ordering::Acquire);
        if due == i64::MAX {
            notified.await;
            return;
        }
        let now = now_fn();
        if due <= now {
            return;
        }
        let wait_ms = (due.saturating_sub(now) as u64).min(86_400_000);
        let deadline = tokio::time::Instant::now() + Duration::from_millis(wait_ms);
        tokio::select! {
            biased;
            _ = notified => {}
            _ = tokio::time::sleep_until(deadline) => {}
        }
    }
}

pub(crate) fn now_epoch_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub(crate) fn validate_schedule(task_id: &str, schedule: &TaskSchedule) -> Result<(), RuntimeError> {
    match schedule {
        TaskSchedule::Interval { interval_ms } if *interval_ms < MIN_INTERVAL_MS => {
            Err(RuntimeError::ScheduledTask {
                task: task_id.to_owned(),
                reason: format!("interval_ms must be >= {MIN_INTERVAL_MS}"),
            })
        }
        TaskSchedule::FixedTime { hour, minute, .. } if *hour > 23 || *minute > 59 => {
            Err(RuntimeError::ScheduledTask {
                task: task_id.to_owned(),
                reason: format!("invalid fixed_time {hour:02}:{minute:02}"),
            })
        }
        TaskSchedule::LocalEvent { event_kind, .. } if event_kind.trim().is_empty() => {
            Err(RuntimeError::ScheduledTask {
                task: task_id.to_owned(),
                reason: String::from("local_event event_kind must be non-empty"),
            })
        }
        _ => Ok(()),
    }
}

pub(crate) fn compute_next_run_ms(
    schedule: &TaskSchedule,
    now_ms: i64,
    tz: &dyn LocalOffsetResolver,
) -> Result<Option<i64>, RuntimeError> {
    match schedule {
        TaskSchedule::Interval { interval_ms } => Ok(Some(now_ms.saturating_add(*interval_ms))),
        TaskSchedule::FixedTime {
            hour,
            minute,
            weekdays,
        } => Ok(Some(compute_next_fixed_time_ms(
            now_ms, *hour, *minute, weekdays, tz,
        )?)),
        TaskSchedule::Once { run_at_ms } => Ok(Some(*run_at_ms)),
        TaskSchedule::Webhook { .. } | TaskSchedule::LocalEvent { .. } => Ok(None),
    }
}

pub(crate) fn advance_after_due(
    spec: &mut ScheduledTaskSpec,
    now_ms: i64,
    tz: &dyn LocalOffsetResolver,
) -> Result<(), RuntimeError> {
    match &spec.schedule {
        TaskSchedule::Once { .. } => {
            spec.next_run_at_ms = None;
            spec.enabled = false;
        }
        TaskSchedule::Interval { .. } | TaskSchedule::FixedTime { .. } => {
            spec.next_run_at_ms = compute_next_run_ms(&spec.schedule, now_ms, tz)?;
        }
        TaskSchedule::Webhook { .. } | TaskSchedule::LocalEvent { .. } => {
            spec.next_run_at_ms = None;
        }
    }
    Ok(())
}

pub(crate) fn persist_task_row(
    kernel: &SqliteKernel,
    spec: &ScheduledTaskSpec,
    now_ms: i64,
) -> Result<(), RuntimeError> {
    let schedule_json =
        serde_json::to_string(&spec.schedule).map_err(|e| RuntimeError::ScheduledTask {
            task: spec.task_id.clone(),
            reason: format!("serialize schedule: {e}"),
        })?;
    let id = spec.task_id.clone();
    let title = spec.title.clone();
    let prompt = spec.prompt.clone();
    let enabled = i64::from(spec.enabled);
    let project_id = spec.project_id.clone();
    let now_str = now_ms.to_string();
    let next_str = spec.next_run_at_ms.map(|v| v.to_string());
    let local_kind = match &spec.schedule {
        TaskSchedule::LocalEvent { event_kind, .. } => Some(event_kind.clone()),
        _ => None,
    };
    kernel
        .submit_write(move |tx| {
            tx.execute(
                "INSERT INTO scheduled_tasks \
                 (task_id, title, prompt, enabled, schedule_json, project_id, thread_id, \
                  workspace_strategy_json, model_selection_json, runtime_mode, interaction_mode, \
                  created_by, creation_source, created_at, updated_at, next_run_at, last_run_at, \
                  last_run_status, last_run_error, run_count, local_event_kind) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, '{}', '{}', 'full-access', 'default', \
                         'user', 'scheduler', ?7, ?7, ?8, NULL, 'idle', NULL, 0, ?9) \
                 ON CONFLICT(task_id) DO UPDATE SET \
                  title = excluded.title, prompt = excluded.prompt, enabled = excluded.enabled, \
                  schedule_json = excluded.schedule_json, updated_at = excluded.updated_at, \
                  next_run_at = excluded.next_run_at, local_event_kind = excluded.local_event_kind",
                (
                    id.as_str(),
                    title.as_str(),
                    prompt.as_str(),
                    enabled,
                    schedule_json.as_str(),
                    project_id.as_str(),
                    now_str.as_str(),
                    next_str.as_deref(),
                    local_kind.as_deref(),
                ),
            )?;
            Ok(())
        })
        .map_err(|e| RuntimeError::ScheduledTask {
            task: spec.task_id.clone(),
            reason: e.to_string(),
        })
}
