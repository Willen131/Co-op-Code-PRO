use serde::{Deserialize, Serialize};

pub const DEFAULT_JANK_THRESHOLD_MS: u64 = 50;
pub const DEFAULT_STALL_THRESHOLD_MS: u64 = 2_000;
pub const DEFAULT_NOTICEABLE_STALL_MS: u64 = 5_000;
pub const DEFAULT_SLEEP_JUMP_THRESHOLD_MS: u64 = 30_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JankConfig {
    pub jank_threshold_ms: u64,
    pub stall_threshold_ms: u64,
    pub noticeable_stall_ms: u64,
    pub sleep_jump_threshold_ms: u64,
}

impl Default for JankConfig {
    fn default() -> Self {
        Self {
            jank_threshold_ms: DEFAULT_JANK_THRESHOLD_MS,
            stall_threshold_ms: DEFAULT_STALL_THRESHOLD_MS,
            noticeable_stall_ms: DEFAULT_NOTICEABLE_STALL_MS,
            sleep_jump_threshold_ms: DEFAULT_SLEEP_JUMP_THRESHOLD_MS,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JankSample {
    pub expected_ms: u64,
    pub actual_ms: u64,
    pub drift_ms: u64,
    pub is_jank: bool,
    pub is_stall: bool,
    pub is_noticeable_stall: bool,
    pub sleep_resume_filtered: bool,
    pub clock_moved_backward: bool,
}

/// Evaluates scheduler / event-loop wakeup drift from expected vs actual
/// wakeup timestamps in milliseconds, filtering probable OS sleep/resume jumps
/// and backward wall-clock adjustments.
pub fn sample_wakeup_drift(expected_ms: u64, actual_ms: u64) -> JankSample {
    sample_wakeup_drift_with_config(expected_ms, actual_ms, JankConfig::default())
}

pub fn sample_wakeup_drift_with_config(
    expected_ms: u64,
    actual_ms: u64,
    config: JankConfig,
) -> JankSample {
    if actual_ms < expected_ms {
        return JankSample {
            expected_ms,
            actual_ms,
            drift_ms: 0,
            is_jank: false,
            is_stall: false,
            is_noticeable_stall: false,
            sleep_resume_filtered: false,
            clock_moved_backward: true,
        };
    }

    let drift_ms = actual_ms.saturating_sub(expected_ms);
    let sleep_resume_filtered =
        config.sleep_jump_threshold_ms > 0 && drift_ms >= config.sleep_jump_threshold_ms;
    let is_jank = !sleep_resume_filtered && drift_ms >= config.jank_threshold_ms;
    let is_stall = !sleep_resume_filtered && drift_ms >= config.stall_threshold_ms;
    let is_noticeable_stall = !sleep_resume_filtered && drift_ms >= config.noticeable_stall_ms;

    JankSample {
        expected_ms,
        actual_ms,
        drift_ms,
        is_jank,
        is_stall,
        is_noticeable_stall,
        sleep_resume_filtered,
        clock_moved_backward: false,
    }
}

#[derive(Debug, Clone)]
pub struct JankDetector {
    config: JankConfig,
    jank_count: u64,
    stall_count: u64,
    sleep_resume_count: u64,
    max_drift_ms: u64,
    latest_noticeable_stall: Option<JankSample>,
}

impl Default for JankDetector {
    fn default() -> Self {
        Self::new(JankConfig::default())
    }
}

impl JankDetector {
    pub fn new(config: JankConfig) -> Self {
        Self {
            config,
            jank_count: 0,
            stall_count: 0,
            sleep_resume_count: 0,
            max_drift_ms: 0,
            latest_noticeable_stall: None,
        }
    }

    pub fn record(&mut self, expected_ms: u64, actual_ms: u64) -> JankSample {
        let sample = sample_wakeup_drift_with_config(expected_ms, actual_ms, self.config);
        if sample.sleep_resume_filtered {
            self.sleep_resume_count = self.sleep_resume_count.saturating_add(1);
            return sample;
        }
        if sample.is_jank {
            self.jank_count = self.jank_count.saturating_add(1);
        }
        if sample.is_stall {
            self.stall_count = self.stall_count.saturating_add(1);
        }
        if sample.is_noticeable_stall {
            self.latest_noticeable_stall = Some(sample);
        }
        self.max_drift_ms = self.max_drift_ms.max(sample.drift_ms);
        sample
    }
}

impl JankDetector {
    pub fn jank_count(&self) -> u64 {
        self.jank_count
    }

    pub fn stall_count(&self) -> u64 {
        self.stall_count
    }

    pub fn sleep_resume_count(&self) -> u64 {
        self.sleep_resume_count
    }

    pub fn max_drift_ms(&self) -> u64 {
        self.max_drift_ms
    }

    pub fn latest_noticeable_stall(&self) -> Option<JankSample> {
        self.latest_noticeable_stall
    }

    pub fn config(&self) -> JankConfig {
        self.config
    }
}
