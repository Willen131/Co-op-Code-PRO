//! @layer L2
//! @purpose 15s outliving subagent watchdog and Antigravity detached child-work convergence (`59b088b1`)
//! @invariants Zero unwrap/expect; only allowlisted active detached states stay `at_work`
//! @public-surface ACP_OUTLIVING_SUBAGENT_POLL_INTERVAL_MS, ACTIVE_DETACHED_SUBAGENT_STATES, DetachedSubagentSettledStatus, AntigravityChildWork, OutlivingSubagentWatchdog, antigravity_exposes_delegate_task, antigravity_session_system_prompt_append

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

pub const ACP_OUTLIVING_SUBAGENT_POLL_INTERVAL_MS: u64 = 15_000;
pub const ANTIGRAVITY_DELEGATE_TASK_TOOL_NAME: &str = "mcp_coop-code_delegate_task";

const ANTIGRAVITY_DELEGATION_ROUTING_INSTRUCTIONS: &str = "<coop_delegation_routing>
When delegating a subtask across models, by preset, or in an isolated worktree, prefer Co-op Code's `mcp_coop-code_delegate_task` tool.
If `mcp_coop-code_delegate_task` returns a parameter or validation error (such as `invalid_request`), fix the arguments according to the error message and retry `mcp_coop-code_delegate_task`.
Never fall back to the built-in `invoke_subagent` tool after `mcp_coop-code_delegate_task` fails.
</coop_delegation_routing>";

pub const ACTIVE_DETACHED_SUBAGENT_STATES: &[&str] = &[
    "SUBAGENT_STATE_ALIVE",
    "SUBAGENT_STATE_RUNNING",
    "SUBAGENT_STATE_WAITING",
    "SUBAGENT_STATE_PENDING",
    "SUBAGENT_STATE_STARTING",
    "SUBAGENT_STATE_IN_PROGRESS",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DetachedSubagentSettledStatus {
    Completed,
    Failed,
    Cancelled,
    Idle,
}

impl DetachedSubagentSettledStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Idle => "idle",
        }
    }
}

pub fn detached_subagent_settled_status(state: Option<&str>) -> Option<DetachedSubagentSettledStatus> {
    let normalized = state?.trim().to_ascii_uppercase();
    match normalized.as_str() {
        "SUBAGENT_STATE_COMPLETED" | "SUBAGENT_STATE_DONE" | "SUBAGENT_STATE_FINISHED" => {
            Some(DetachedSubagentSettledStatus::Completed)
        }
        "SUBAGENT_STATE_FAILED" | "SUBAGENT_STATE_ERROR" => {
            Some(DetachedSubagentSettledStatus::Failed)
        }
        "SUBAGENT_STATE_KILLED"
        | "SUBAGENT_STATE_CANCELLED"
        | "SUBAGENT_STATE_CANCELED"
        | "SUBAGENT_STATE_STOPPED" => Some(DetachedSubagentSettledStatus::Cancelled),
        "SUBAGENT_STATE_IDLE" => Some(DetachedSubagentSettledStatus::Idle),
        _ => None,
    }
}

pub fn is_active_detached_subagent_state(state: Option<&str>) -> bool {
    let Some(raw) = state else {
        return false;
    };
    let normalized = raw.trim().to_ascii_uppercase();
    ACTIVE_DETACHED_SUBAGENT_STATES.contains(&normalized.as_str())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AntigravityMcpSessionContext {
    pub read_only: bool,
    pub mounted_profile_tier: Option<String>,
}

/// Returns `false` when the MCP session is absent, `read_only`, or mounted as `readonly_leaf`.
pub fn antigravity_exposes_delegate_task(mcp_session: Option<&AntigravityMcpSessionContext>) -> bool {
    let Some(session) = mcp_session else {
        return false;
    };
    !session.read_only && session.mounted_profile_tier.as_deref() != Some("readonly_leaf")
}

/// Appends `<coop_delegation_routing>` only when `delegate_task` is actually exposed.
pub fn antigravity_session_system_prompt_append(
    base_instructions: &str,
    delegate_task_exposed: bool,
) -> String {
    if delegate_task_exposed {
        format!("{base_instructions}\n\n{ANTIGRAVITY_DELEGATION_ROUTING_INSTRUCTIONS}")
    } else {
        base_instructions.to_owned()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetachedChildRecord {
    pub child_id: String,
    pub detached_state: Option<String>,
    pub reported_to_parent: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AntigravityChildrenWorkState {
    pub at_work: Vec<String>,
    pub settled_statuses: Vec<(String, DetachedSubagentSettledStatus)>,
}

/// Evaluates detached Antigravity subagent records using the `59b088b1` allowlist convergence rules.
#[derive(Debug, Default)]
pub struct AntigravityChildWork;

impl AntigravityChildWork {
    /// Only allowlisted active states without a parent inbox report stay `at_work`.
    /// Terminal, unknown, or unreadable states converge instead of hanging the parent turn.
    pub fn evaluate_children(records: &[DetachedChildRecord]) -> AntigravityChildrenWorkState {
        let mut at_work = Vec::new();
        let mut settled_statuses = Vec::new();
        for record in records {
            if record.reported_to_parent {
                settled_statuses.push((record.child_id.clone(), DetachedSubagentSettledStatus::Idle));
                continue;
            }
            if let Some(settled) = detached_subagent_settled_status(record.detached_state.as_deref()) {
                settled_statuses.push((record.child_id.clone(), settled));
                continue;
            }
            if is_active_detached_subagent_state(record.detached_state.as_deref()) {
                at_work.push(record.child_id.clone());
            }
        }
        AntigravityChildrenWorkState {
            at_work,
            settled_statuses,
        }
    }

    pub fn infer_child_status(
        detached_state: Option<&str>,
        reported_to_parent: bool,
        subagent_status: Option<&str>,
    ) -> &'static str {
        match detached_subagent_settled_status(detached_state) {
            Some(DetachedSubagentSettledStatus::Completed) => return "completed",
            Some(DetachedSubagentSettledStatus::Failed | DetachedSubagentSettledStatus::Cancelled) => {
                return "interrupted";
            }
            Some(DetachedSubagentSettledStatus::Idle) | None => {}
        }
        if reported_to_parent {
            return "completed";
        }
        match subagent_status.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("completed" | "idle") => "completed",
            Some("failed" | "cancelled" | "canceled" | "interrupted" | "error") => "interrupted",
            Some("running" | "pending" | "waiting") => "running",
            _ if is_active_detached_subagent_state(detached_state) => "running",
            _ => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchdogPollOutcome {
    Done,
    Continue,
    FinalizeSilent { settled_count: usize },
    ScheduleDeferred { reply_open: bool, settled_count: usize },
}

/// Event-driven watchdog for detached subagents that outlive their parent `session/prompt`.
#[derive(Debug)]
pub struct OutlivingSubagentWatchdog {
    poll_interval: Duration,
    max_wait: Option<Duration>,
    tracked: Mutex<HashMap<String, Option<DetachedSubagentSettledStatus>>>,
    notify: Notify,
    stopped: AtomicBool,
}

impl Default for OutlivingSubagentWatchdog {
    fn default() -> Self {
        Self::new(Duration::from_millis(ACP_OUTLIVING_SUBAGENT_POLL_INTERVAL_MS))
    }
}

impl OutlivingSubagentWatchdog {
    pub fn new(poll_interval: Duration) -> Self {
        Self {
            poll_interval,
            max_wait: None,
            tracked: Mutex::new(HashMap::new()),
            notify: Notify::new(),
            stopped: AtomicBool::new(false),
        }
    }

    pub fn poll_interval(&self) -> Duration {
        self.poll_interval
    }

    pub fn with_max_wait(mut self, max_wait: Duration) -> Self {
        self.max_wait = Some(max_wait);
        self
    }

    pub fn track_subagent(&self, subagent_id: impl Into<String>) {
        self.tracked.lock().entry(subagent_id.into()).or_insert(None);
        self.notify.notify_waiters();
    }

    pub fn untrack_subagent(&self, subagent_id: &str) -> bool {
        let removed = self.tracked.lock().remove(subagent_id).is_some();
        if removed {
            self.notify.notify_waiters();
        }
        removed
    }

    pub fn tracked_count(&self) -> usize {
        self.tracked.lock().len()
    }

    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    pub fn update_state(&self, subagent_id: &str, state: Option<&str>) {
        let mut changed = false;
        {
            let mut guard = self.tracked.lock();
            if let Some(slot) = guard.get_mut(subagent_id)
                && slot.is_none()
            {
                let next = detached_subagent_settled_status(state);
                if next.is_some() {
                    *slot = next;
                    changed = true;
                }
            }
        }
        if changed {
            self.notify.notify_waiters();
        }
    }

    pub fn mark_settled(&self, subagent_id: &str, status: DetachedSubagentSettledStatus) {
        self.tracked.lock().insert(subagent_id.to_owned(), Some(status));
        self.notify.notify_waiters();
    }

    pub fn has_blocking_subagents(&self) -> bool {
        self.tracked.lock().values().any(Option::is_none)
    }

    /// Evaluates one watchdog tick. Silent terminal subagents (`settled != Idle`)
    /// finalize directly when `!reply_open`; otherwise deferred finalize is scheduled.
    pub fn poll_once(&self, prompt_settled: bool, reply_open: bool) -> WatchdogPollOutcome {
        if !prompt_settled {
            return WatchdogPollOutcome::Continue;
        }
        let guard = self.tracked.lock();
        if guard.is_empty() {
            return WatchdogPollOutcome::Done;
        }
        if guard.values().any(Option::is_none) {
            return WatchdogPollOutcome::Continue;
        }
        let settled: Vec<DetachedSubagentSettledStatus> =
            guard.values().copied().flatten().collect();
        let silent_terminal = !settled.is_empty()
            && settled.iter().all(|s| *s != DetachedSubagentSettledStatus::Idle);
        if silent_terminal && !reply_open {
            WatchdogPollOutcome::FinalizeSilent {
                settled_count: settled.len(),
            }
        } else {
            WatchdogPollOutcome::ScheduleDeferred {
                reply_open,
                settled_count: settled.len(),
            }
        }
    }
}

impl OutlivingSubagentWatchdog {
    /// Suspends with zero periodic polling until either a state change/registration/stop occurs
    /// (returns `true`) or `next_deadline` expires while tracked items remain (returns `false`).
    /// When no subagents are tracked, ignores deadlines and parks indefinitely on `Notify`.
    pub async fn wait_for_change(&self, next_deadline: Option<tokio::time::Instant>) -> bool {
        let notified = self.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();

        if self.is_stopped() {
            return true;
        }
        let has_tracked = !self.tracked.lock().is_empty();
        if !has_tracked {
            notified.await;
            return true;
        }
        match next_deadline {
            Some(deadline) => {
                if tokio::time::Instant::now() >= deadline {
                    return false;
                }
                tokio::select! {
                    biased;
                    _ = notified => true,
                    _ = tokio::time::sleep_until(deadline) => false,
                }
            }
            None => {
                notified.await;
                true
            }
        }
    }

    /// Waits without polling until all tracked subagents settle, `stop()` is called, or `max_wait` expires.
    pub async fn run_until_settled(&self, reply_open: bool) -> WatchdogPollOutcome {
        let deadline = self
            .max_wait
            .and_then(|wait| tokio::time::Instant::now().checked_add(wait));
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let outcome = self.poll_once(true, reply_open);
            if outcome != WatchdogPollOutcome::Continue || self.is_stopped() {
                return outcome;
            }
            match deadline {
                Some(end) => {
                    if tokio::time::Instant::now() >= end {
                        return outcome;
                    }
                    tokio::select! {
                        biased;
                        _ = notified => continue,
                        _ = tokio::time::sleep_until(end) => {
                            return self.poll_once(true, reply_open);
                        }
                    }
                }
                None => {
                    notified.await;
                }
            }
        }
    }
}
