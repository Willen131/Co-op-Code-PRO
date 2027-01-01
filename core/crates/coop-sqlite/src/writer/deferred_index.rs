use crate::{SqliteError, SqlitePragmas as Limits};
use parking_lot::Mutex;
use rusqlite::{Connection, InterruptHandle};
use std::collections::VecDeque;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

type Outcome<T> = Result<T, SqliteError>;

pub type IndexStepHook = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Clone)]
pub struct DeferredIndexPolicy {
    pub startup_delay: Duration,
    pub write_quiet_delay: Duration,
    pub on_step_start: Option<IndexStepHook>,
}

impl Default for DeferredIndexPolicy {
    fn default() -> Self {
        Self {
            startup_delay: Duration::from_millis(Limits::DEFERRED_INDEX_STARTUP_QUIET_MS),
            write_quiet_delay: Duration::from_millis(Limits::DEFERRED_INDEX_WRITE_QUIET_MS),
            on_step_start: None,
        }
    }
}

impl DeferredIndexPolicy {
    pub fn interrupt_backoff_delay(&self, interrupt_streak: usize) -> Duration {
        interrupt_backoff_delay(self.write_quiet_delay, interrupt_streak)
    }
}

pub(super) struct InterruptState {
    pub closing: bool,
    pub building_index: bool,
    pub preemptible: bool,
    pub preempted: bool,
    pub handle: InterruptHandle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum IndexStepOutcome {
    Empty,
    Completed,
    Interrupted,
}

pub(super) fn interrupt_backoff_delay(
    write_quiet_delay: Duration,
    interrupt_streak: usize,
) -> Duration {
    let schedule = Limits::DEFERRED_INDEX_INTERRUPT_BACKOFF_MS;
    let step_ms = schedule[interrupt_streak.min(schedule.len() - 1)];
    let default_write_quiet = Duration::from_millis(Limits::DEFERRED_INDEX_WRITE_QUIET_MS);
    if write_quiet_delay == default_write_quiet {
        return Duration::from_millis(step_ms);
    }
    let base_ms = schedule[0].max(1);
    let scaled_nanos = write_quiet_delay
        .as_nanos()
        .saturating_mul(u128::from(step_ms))
        / u128::from(base_ms);
    Duration::from_nanos(u64::try_from(scaled_nanos).unwrap_or(u64::MAX))
}

pub(super) struct DeferredIndexScheduler {
    boot_at: Instant,
    last_write_at: Option<Instant>,
    last_interrupt_at: Option<Instant>,
    interrupt_streak: usize,
    policy: DeferredIndexPolicy,
    failed: bool,
    missing: Option<VecDeque<(String, String)>>,
}

impl DeferredIndexScheduler {
    pub(super) fn new(defer_indexes: bool, policy: DeferredIndexPolicy, boot_at: Instant) -> Self {
        Self {
            boot_at,
            last_write_at: None,
            last_interrupt_at: None,
            interrupt_streak: 0,
            policy,
            failed: false,
            missing: (!defer_indexes).then(VecDeque::new),
        }
    }

    pub(super) fn record_write(&mut self, now: Instant) {
        self.last_write_at = Some(now);
    }

    #[cfg(test)]
    pub(super) fn interrupt_streak(&self) -> usize {
        self.interrupt_streak
    }

    pub(super) fn current_quiet_delay(&self) -> Duration {
        self.policy.interrupt_backoff_delay(self.interrupt_streak)
    }

    pub(super) fn compute_deadline(&self) -> Instant {
        let base = self.boot_at + self.policy.startup_delay;
        let activity = match (self.last_write_at, self.last_interrupt_at) {
            (Some(write_at), Some(interrupt_at)) => Some(write_at.max(interrupt_at)),
            (write_at, interrupt_at) => write_at.or(interrupt_at),
        };
        activity.map_or(base, |t| base.max(t + self.current_quiet_delay()))
    }

    pub(super) fn next_deadline(
        &mut self,
        db: &Connection,
        pending_count: &AtomicUsize,
    ) -> Option<Instant> {
        if self.failed {
            return None;
        }
        let has_missing = match load_missing(db, &mut self.missing, pending_count) {
            Ok(list) => !list.is_empty(),
            Err(err) => {
                tracing::warn!(error = %err, "deferred covering index discovery failed");
                self.failed = true;
                return None;
            }
        };
        has_missing.then(|| self.compute_deadline())
    }

    pub(super) fn step_background(
        &mut self,
        db: &Connection,
        interrupt: &Mutex<InterruptState>,
        pending_count: &AtomicUsize,
    ) -> Outcome<bool> {
        let streak = self.interrupt_streak;
        let rem = load_missing(db, &mut self.missing, pending_count)?;
        let (name, outcome, elapsed, remaining) = build_one_index(
            db,
            rem,
            &self.policy,
            interrupt,
            pending_count,
            true,
            streak,
        )
        .inspect_err(|_| self.failed = true)?;
        let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        match outcome {
            IndexStepOutcome::Empty => Ok(false),
            IndexStepOutcome::Completed => {
                self.interrupt_streak = 0;
                self.last_interrupt_at = None;
                tracing::info!(
                    index = %name,
                    elapsed_ms,
                    remaining,
                    preemptible = true,
                    "completed deferred covering index build"
                );
                Ok(true)
            }
            IndexStepOutcome::Interrupted => {
                self.interrupt_streak = self.interrupt_streak.saturating_add(1);
                self.last_interrupt_at = Some(Instant::now());
                let next_backoff_ms =
                    u64::try_from(self.current_quiet_delay().as_millis()).unwrap_or(u64::MAX);
                tracing::info!(
                    index = %name,
                    elapsed_ms,
                    interrupt_streak = self.interrupt_streak,
                    next_backoff_ms,
                    remaining,
                    "preempted deferred covering index build by OLTP write"
                );
                Ok(false)
            }
        }
    }

    pub(super) fn flush_all(
        &mut self,
        db: &Connection,
        interrupt: &Mutex<InterruptState>,
        pending_count: &AtomicUsize,
    ) -> Outcome<usize> {
        self.failed = false;
        let mut built = 0usize;
        loop {
            let streak = self.interrupt_streak;
            let rem = load_missing(db, &mut self.missing, pending_count)?;
            if rem.is_empty() {
                return Ok(built);
            }
            let (name, outcome, elapsed, remaining) = build_one_index(
                db,
                rem,
                &self.policy,
                interrupt,
                pending_count,
                false,
                streak,
            )?;
            match outcome {
                IndexStepOutcome::Empty => return Ok(built),
                IndexStepOutcome::Completed => {
                    built += 1;
                    self.interrupt_streak = 0;
                    self.last_interrupt_at = None;
                    let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
                    tracing::info!(
                        index = %name,
                        elapsed_ms,
                        remaining,
                        preemptible = false,
                        "completed deferred covering index build"
                    );
                }
                IndexStepOutcome::Interrupted => {}
            }
        }
    }
}

fn load_missing<'a>(
    db: &Connection,
    slot: &'a mut Option<VecDeque<(String, String)>>,
    pending_count: &AtomicUsize,
) -> Outcome<&'a mut VecDeque<(String, String)>> {
    if slot.is_none() {
        let list = crate::migrations::missing_covering_indexes(db)?;
        pending_count.store(list.len(), Ordering::Release);
        *slot = Some(list);
    }
    slot.as_mut().ok_or(SqliteError::ShuttingDown)
}

#[cfg(test)]
impl DeferredIndexScheduler {
    pub(super) fn from_missing(
        missing: VecDeque<(String, String)>,
        policy: DeferredIndexPolicy,
        boot_at: Instant,
    ) -> Self {
        Self {
            boot_at,
            last_write_at: None,
            last_interrupt_at: None,
            interrupt_streak: 0,
            policy,
            failed: false,
            missing: Some(missing),
        }
    }
}

pub(super) fn build_one_index(
    db: &Connection,
    missing: &mut VecDeque<(String, String)>,
    policy: &DeferredIndexPolicy,
    interrupt: &Mutex<InterruptState>,
    pending_count: &AtomicUsize,
    preemptible: bool,
    interrupt_streak: usize,
) -> Outcome<(String, IndexStepOutcome, Duration, usize)> {
    let Some((name, sql)) = missing.front().cloned() else {
        return Ok((String::new(), IndexStepOutcome::Empty, Duration::ZERO, 0));
    };
    {
        let mut state = interrupt.lock();
        if state.closing {
            return Err(SqliteError::ShuttingDown);
        }
        state.building_index = true;
        state.preemptible = preemptible;
        state.preempted = false;
    }
    let started = Instant::now();
    tracing::debug!(
        index = %name,
        preemptible,
        remaining = missing.len(),
        interrupt_streak,
        "starting deferred covering index build"
    );
    if let Some(ref hook) = policy.on_step_start {
        hook(name.as_str());
    }
    let early = {
        let mut state = interrupt.lock();
        if state.closing {
            state.building_index = false;
            state.preemptible = false;
            state.preempted = false;
            Some(Err(SqliteError::ShuttingDown))
        } else if preemptible && state.preempted {
            state.building_index = false;
            state.preemptible = false;
            state.preempted = false;
            Some(Ok(IndexStepOutcome::Interrupted))
        } else {
            None
        }
    };
    if let Some(stop) = early {
        let _ = db.execute_batch("SELECT 1");
        let outcome = stop?;
        return Ok((name, outcome, started.elapsed(), missing.len()));
    }
    let res = db.execute_batch(sql.as_str());
    let closing = {
        let mut state = interrupt.lock();
        state.building_index = false;
        state.preemptible = false;
        state.preempted = false;
        state.closing
    };
    let _ = db.execute_batch("SELECT 1");
    let elapsed = started.elapsed();
    match res {
        Ok(()) => {
            missing.pop_front();
            let remaining = missing.len();
            pending_count.store(remaining, Ordering::Release);
            Ok((name, IndexStepOutcome::Completed, elapsed, remaining))
        }
        Err(err) if err.sqlite_error_code() == Some(rusqlite::ErrorCode::OperationInterrupted) => {
            if closing || !preemptible {
                Err(SqliteError::ShuttingDown)
            } else {
                Ok((name, IndexStepOutcome::Interrupted, elapsed, missing.len()))
            }
        }
        Err(err) => {
            tracing::warn!(index = %name, error = %err, "deferred covering index failed");
            Err(err.into())
        }
    }
}
