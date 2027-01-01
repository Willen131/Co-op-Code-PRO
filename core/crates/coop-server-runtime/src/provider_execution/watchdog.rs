//! One deadline wait per turn. Human interaction suspends only the idle clock.
use super::exec_error::{ExecResult, ProviderExecError, TimeoutKind};
use std::time::Duration;
use tokio::{sync::watch, time::Instant};

const COMPACTION: Duration = Duration::from_secs(300);
const REFRESH: Duration = Duration::from_secs(1);

#[derive(Clone)]
pub(super) struct Watchdog {
    state: watch::Sender<State>,
    idle: Duration,
    maximum: Duration,
}

struct State {
    started: Option<Instant>,
    activity: Instant,
    notified: Instant,
    compact: Option<Instant>,
    pauses: usize,
}

pub(super) struct Pause(watch::Sender<State>);

impl Drop for Pause {
    fn drop(&mut self) {
        self.0.send_if_modified(|state| {
            state.pauses -= 1;
            if state.pauses == 0 {
                state.activity = Instant::now();
                return true;
            }
            false
        });
    }
}

fn configured(name: &str, fallback: u64) -> Duration {
    let seconds = std::env::var(name)
        .ok()
        .and_then(|raw| raw.parse::<u64>().ok())
        .filter(|&n| n > 0 && Instant::now().checked_add(Duration::from_secs(n)).is_some())
        .unwrap_or(fallback);
    Duration::from_secs(seconds)
}

impl Watchdog {
    pub(super) fn new() -> Self {
        Self::with_limits(
            configured("COOP_TURN_IDLE_TIMEOUT_SECS", 30 * 60),
            configured("COOP_TURN_MAX_DURATION_SECS", 6 * 60 * 60),
        )
    }

    fn with_limits(idle: Duration, maximum: Duration) -> Self {
        let now = Instant::now();
        let state = watch::Sender::new(State {
            started: None,
            activity: now,
            notified: now,
            compact: None,
            pauses: 0,
        });
        Self {
            state,
            idle,
            maximum,
        }
    }

    pub(super) fn touch_activity(&self) {
        self.state.send_if_modified(|state| {
            let now = Instant::now();
            // Keep the exact last sample even when coalescing wakeups.
            state.activity = now;
            if state.pauses != 0 || now.duration_since(state.notified) < REFRESH {
                return false;
            }
            state.notified = now;
            true
        });
    }

    pub(super) fn pause(&self) -> Pause {
        self.state.send_if_modified(|state| {
            state.pauses += 1;
            state.pauses == 1
        });
        Pause(self.state.clone())
    }

    pub(super) fn compacting(&self, active: bool) {
        self.state.send_modify(|state| {
            if active {
                state
                    .compact
                    .get_or_insert_with(|| Instant::now() + COMPACTION);
            } else {
                state.compact = None;
            }
        });
    }

    fn deadline(&self, state: &State, maximum: Instant) -> (Instant, TimeoutKind) {
        let mut next = (maximum, TimeoutKind::MaxDuration);
        if let Some(end) = state.compact
            && end < next.0
        {
            next = (end, TimeoutKind::Compaction);
        }
        if state.pauses == 0 && state.activity + self.idle < next.0 {
            next = (state.activity + self.idle, TimeoutKind::Idle);
        }
        next
    }

    pub(super) async fn run(
        &self,
        manual: bool,
        execute: impl Future<Output = ExecResult>,
    ) -> ExecResult {
        let now = Instant::now();
        // Queue residence is free. Recovery keeps the original hard deadline.
        self.state.send_modify(|state| {
            state.started.get_or_insert(now);
            state.activity = now;
            state.compact = manual.then_some(now + COMPACTION);
        });
        let mut changes = self.state.subscribe();
        let maximum = changes.borrow().started.unwrap_or(now) + self.maximum;
        tokio::pin!(execute);
        loop {
            let (end, kind) = self.deadline(&changes.borrow_and_update(), maximum);
            if Instant::now() >= end {
                tracing::warn!(?kind, "provider turn deadline reached");
                return Err(ProviderExecError::Timeout(kind));
            }
            tokio::select! {
                result = &mut execute => return result,
                _ = changes.changed() => {},
                // Recheck coalesced updates before deciding that idle elapsed.
                _ = tokio::time::sleep_until(end) => {},
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::sleep;

    #[tokio::test(start_paused = true)]
    async fn coalesced_activity_renews_to_the_last_delta() {
        let dog = Watchdog::with_limits(Duration::from_secs(2), Duration::from_secs(10));
        let start = Instant::now();
        let result = dog
            .run(false, async {
                for _ in 0..7 {
                    sleep(Duration::from_millis(400)).await;
                    dog.touch_activity();
                }
                std::future::pending().await
            })
            .await;
        assert_eq!(result, Err(ProviderExecError::Timeout(TimeoutKind::Idle)));
        assert_eq!(start.elapsed(), Duration::from_millis(4800));
    }

    #[tokio::test(start_paused = true)]
    async fn nested_guards_resume_on_last_drop_and_cancellation() {
        let dog = Watchdog::with_limits(Duration::from_secs(2), Duration::from_secs(20));
        let start = Instant::now();
        let result = dog
            .run(false, async {
                let outer = dog.pause();
                let inner = dog.pause();
                drop(outer);
                sleep(Duration::from_secs(5)).await;
                drop(inner);
                std::future::pending().await
            })
            .await;
        assert_eq!(result, Err(ProviderExecError::Timeout(TimeoutKind::Idle)));
        assert_eq!(start.elapsed(), Duration::from_secs(7));
        let result = dog
            .run(false, async {
                let _guard = dog.pause();
                std::future::pending().await
            })
            .await;
        assert_eq!(
            result,
            Err(ProviderExecError::Timeout(TimeoutKind::MaxDuration))
        );
        assert_eq!(start.elapsed(), Duration::from_secs(20));
        assert_eq!(dog.state.borrow().pauses, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn compaction_is_independent_of_approval_and_progress() {
        let dog = Watchdog::with_limits(Duration::from_secs(2), Duration::from_secs(600));
        let start = Instant::now();
        let result = dog
            .run(false, async {
                let _guard = dog.pause();
                dog.compacting(true);
                sleep(Duration::from_secs(180)).await;
                dog.touch_activity();
                dog.compacting(true);
                std::future::pending().await
            })
            .await;
        assert_eq!(
            result,
            Err(ProviderExecError::Timeout(TimeoutKind::Compaction))
        );
        assert_eq!(start.elapsed(), COMPACTION);
    }
}
