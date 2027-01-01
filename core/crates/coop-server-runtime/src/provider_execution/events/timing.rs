//! Charge time only when the next model action confirms an inference window.
//! The first window includes prompt processing and any hidden reasoning.
use super::{Duration, Instant, Turn, Value, json};
use crate::provider_registry::valid_output_sample;
use std::collections::HashSet;

// A long silence without any model signal could be a disconnected transport.
// Discard the rate for the whole turn: its token count cannot be split by gap.
const MAX_MODEL_SILENCE: Duration = Duration::from_secs(90);

#[derive(Default)]
pub(super) struct Timing {
    dispatched: Option<Instant>,
    first: Option<Duration>,
    ready: Option<Instant>,
    segment: Duration,
    output: Duration,
    unreliable: bool,
    tools: HashSet<String>,
    pending_resume: bool,
    approvals: HashSet<String>,
    compaction: Compaction,
    retrying: bool,
    #[cfg(test)]
    clock: Option<Instant>,
}

#[derive(Default, PartialEq)]
enum Compaction {
    #[default]
    Idle,
    Running,
    Finished,
}

enum Pause<'a> {
    Tool(&'a str),
    Approval(&'a str),
    Compaction,
    Retry,
}

impl Timing {
    fn now(&self) -> Instant {
        #[cfg(test)]
        if let Some(now) = self.clock {
            return now;
        }
        Instant::now()
    }

    fn dispatch(&mut self) {
        if self.first.is_none() {
            // A rejected transport can fall back before any model output.
            let now = self.now();
            self.dispatched = Some(now);
            self.ready = (!self.paused()).then_some(now);
        }
    }

    fn paused(&self) -> bool {
        self.compaction == Compaction::Running
            || self.retrying
            || !self.approvals.is_empty()
            || !self.tools.is_empty()
    }

    fn pause(&mut self, reason: Pause<'_>, active: bool) {
        if self.dispatched.is_none() {
            return;
        }
        let paused = self.paused();
        match reason {
            Pause::Compaction if active => self.compaction = Compaction::Running,
            Pause::Compaction => {
                // Some drivers emit only a completion boundary. Ignore repeated
                // boundaries until the next model action or a new compaction.
                if self.compaction == Compaction::Idle {
                    self.missing_execution_start();
                }
                self.compaction = Compaction::Finished;
            }
            Pause::Retry => self.retrying = active,
            Pause::Tool(key) | Pause::Approval(key) => {
                let tools = matches!(reason, Pause::Tool(_));
                let keys = if tools {
                    &mut self.tools
                } else {
                    &mut self.approvals
                };
                if active {
                    if keys.contains(key) {
                        return;
                    }
                    if keys.len() >= super::activities::MAX_ACTIVE_SLOTS
                        || key.is_empty()
                        || key.len() > super::activities::MAX_KEY_BYTES
                    {
                        self.unreliable = true;
                        return;
                    }
                    keys.insert(key.to_owned());
                } else if !keys.remove(key) {
                    return;
                } else if tools {
                    self.pending_resume = false;
                    self.ready = None;
                }
            }
        }
        if active {
            self.end();
            self.pending_resume = false;
            self.ready = None;
        } else if paused && !self.paused() {
            self.ready = Some(self.now());
        }
    }

    pub(super) fn tool_progress(&mut self, key: &str) {
        if self.pending_resume && self.tools.contains(key) {
            self.pending_resume = false;
            self.ready = None;
        }
    }

    pub(super) fn tool_input_frame(&mut self) {
        // Another tool can still be running. Count confirmed parameter deltas
        // without releasing its execution pause.
        self.confirm(false);
    }

    pub(super) fn tool_started(&mut self, key: &str) {
        if self.tools.is_empty() {
            self.action();
        }
        self.pause(Pause::Tool(key), true);
    }

    pub(super) fn missing_execution_start(&mut self) {
        // A result can arrive without an execution marker. Only the last confirmed
        // generation frame and the completion timestamp are reliable.
        if self.dispatched.is_some() {
            self.ready = (!self.paused()).then(|| self.now());
        }
    }

    fn observe(&mut self) {
        if self.compaction != Compaction::Running
            && self.approvals.is_empty()
            && let Some(start) = self.dispatched
            && self.first.is_none()
        {
            self.first = Some(self.now().saturating_duration_since(start));
        }
    }

    fn action(&mut self) {
        self.confirm(true);
    }

    fn confirm(&mut self, resume_tools: bool) {
        if self.dispatched.is_none()
            || self.compaction == Compaction::Running
            || !self.approvals.is_empty()
        {
            return;
        }
        self.compaction = Compaction::Idle;
        self.retrying = false;
        if !self.tools.is_empty() && resume_tools != self.pending_resume {
            // Adjacent output frames confirm generation even if a result never
            // arrives. Keep every execution id so later progress or completion
            // can still cut off this window at the last confirmed frame.
            self.ready = None;
            self.pending_resume = resume_tools;
        }
        self.observe();
        let now = self.now();
        if let Some(start) = self.ready.replace(now) {
            let elapsed = now.saturating_duration_since(start);
            if elapsed > MAX_MODEL_SILENCE {
                self.unreliable = true;
            } else {
                self.segment = self.segment.saturating_add(elapsed);
            }
        }
    }

    pub(super) fn end(&mut self) {
        // Closing a block commits up to the last signal. A later model action
        // may still confirm inference between blocks (e.g. reasoning -> text).
        self.output = self
            .output
            .saturating_add(std::mem::take(&mut self.segment));
    }

    pub(super) fn observed(&self) -> bool {
        self.first.is_some()
    }

    pub(super) fn write(&self, usage: &mut Value, terminal: bool) {
        if let Some(first) = self.first {
            usage["ttftMs"] = json!(first.as_millis());
        }
        // Sparse projection merges preserve old fields. Publishing a provisional
        // denominator would leave a stale rate if a later gap invalidates it.
        if terminal
            && !self.unreliable
            && let Some(tokens) = usage["outputTokens"].as_u64()
            && let Ok(ms) = u64::try_from(self.output.saturating_add(self.segment).as_millis())
            && valid_output_sample(tokens, ms)
        {
            usage["outputDurationMs"] = json!(ms);
        }
    }
}

impl Turn<'_> {
    pub(crate) fn mark_prompt_dispatched(&mut self) {
        if !self.requested_compaction() {
            self.timing.dispatch();
        }
    }

    pub(crate) fn stream_frame(&mut self) {
        self.model_action();
    }

    pub(crate) fn model_action(&mut self) {
        self.timing.action();
    }

    pub(crate) fn observe_output(&mut self) {
        self.timing.observe();
    }

    pub(crate) fn end_output(&mut self) {
        self.timing.end();
    }

    pub(crate) fn tool_started(&mut self, key: &str) {
        self.timing.tool_started(key);
    }

    pub(crate) fn tool_finished(&mut self, key: &str) {
        self.timing.pause(Pause::Tool(key), false);
    }

    pub(crate) fn approval_started(&mut self, key: &str) {
        self.timing.pause(Pause::Approval(key), true);
    }

    pub(crate) fn approval_finished(&mut self, key: &str) {
        self.timing.pause(Pause::Approval(key), false);
    }

    pub(crate) fn compaction_started(&mut self) {
        self.timing.pause(Pause::Compaction, true);
    }

    pub(crate) fn compaction_finished(&mut self) {
        self.timing.pause(Pause::Compaction, false);
    }

    pub(crate) fn retry_started(&mut self) {
        self.timing.pause(Pause::Retry, true);
    }

    pub(crate) fn retry_finished(&mut self) {
        self.timing.pause(Pause::Retry, false);
    }

    #[cfg(test)]
    pub(crate) fn set_timing_now(&mut self, now: Instant) {
        self.timing.clock = Some(now);
    }

    #[cfg(test)]
    pub(crate) fn timing_usage(&self, output_tokens: u64) -> Value {
        let mut usage = json!({"outputTokens":output_tokens});
        self.timing.write(&mut usage, true);
        usage
    }
}

#[cfg(test)]
mod tests;
