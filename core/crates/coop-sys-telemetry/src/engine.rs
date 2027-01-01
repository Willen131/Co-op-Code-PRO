use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use crate::collector::{Collector, CollectorConfig, remaining_cpu_measurement_delay, sample_now_deadline};
use crate::jank::{JankDetector, JankSample};
use crate::ring::{HistoryRing, HistoryStats};
use crate::types::{
    Capabilities, ExternalProcess, HistoryChunk, ProcessTableEntry, ResourceSnapshot,
    TelemetryError, clamp_sample_interval, unix_time_ms,
};

struct EngineState {
    history: HistoryRing,
    jank: JankDetector,
    config: Option<Arc<CollectorConfig>>,
    next_sample_at: Option<Instant>,
    cpu_baseline_refreshed_at: Option<Instant>,
    streaming_enabled: bool,
    subscribers: usize,
    generation: u64,
}

impl EngineState {
    fn new() -> Self {
        Self {
            history: HistoryRing::new(),
            jank: JankDetector::default(),
            config: None,
            next_sample_at: None,
            cpu_baseline_refreshed_at: None,
            streaming_enabled: false,
            subscribers: 0,
            generation: 0,
        }
    }

    fn is_dormant(&self) -> bool {
        !self.streaming_enabled && self.subscribers == 0
    }

    fn enter_dormant_if_idle(&mut self) {
        if self.is_dormant() {
            self.next_sample_at = None;
            self.cpu_baseline_refreshed_at = None;
            self.generation = self.generation.wrapping_add(1);
        }
    }

    fn arm_next_if_active(&mut self, now: Instant) {
        if !self.is_dormant()
            && self.next_sample_at.is_none()
            && let Some(interval) = self.config.as_ref().and_then(|c| c.sample_interval)
        {
            self.next_sample_at = Some(now + interval);
        }
    }
}

/// RAII subscription guard that activates on-demand telemetry and returns the
/// engine to dormant state automatically when the last subscriber drops.
pub struct SubscriberGuard<'a> {
    engine: &'a TelemetryEngine,
}

impl Drop for SubscriberGuard<'_> {
    fn drop(&mut self) {
        self.engine.release_subscriber();
    }
}

/// Lock discipline: `state` is a metadata-only lock and is never held across
/// `thread::sleep` or OS process scans (`collector`). No method holds both locks.
pub struct TelemetryEngine {
    state: Mutex<EngineState>,
    collector: Mutex<Collector>,
}

impl Default for TelemetryEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl TelemetryEngine {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(EngineState::new()),
            collector: Mutex::new(Collector::new()),
        }
    }

    pub fn capabilities(&self) -> Capabilities {
        Capabilities::in_process()
    }

    pub fn configure(
        &self,
        root_pid: u32,
        sample_interval_ms: u64,
        external_processes: Vec<ExternalProcess>,
    ) -> Option<Duration> {
        let sample_interval = clamp_sample_interval(sample_interval_ms);
        let active = !self.state.lock().is_dormant();
        let external_pids = external_processes
            .iter()
            .map(|process| process.pid)
            .collect::<Vec<_>>();
        let (root_start_time, baseline) = {
            let mut collector = self.collector.lock();
            if active && sample_interval.is_some() {
                let refreshed = collector.prime_cpu_usage_for(root_pid, &external_pids);
                let start = collector.root_start_time(root_pid);
                (start, Some(refreshed))
            } else {
                // Dormant or interval=0 config avoids enumerating the OS process table.
                (collector.lookup_root_start_time(root_pid), None)
            }
        };
        let config = Arc::new(CollectorConfig {
            root_pid,
            root_start_time,
            sample_interval,
            external_processes: external_processes
                .into_iter()
                .map(|process| (process.pid, process.start_time_ms))
                .collect(),
        });
        let mut state = self.state.lock();
        state.generation = state.generation.wrapping_add(1);
        state.config = Some(config);
        state.cpu_baseline_refreshed_at = baseline;
        state.next_sample_at = if state.is_dormant() {
            None
        } else {
            sample_interval.map(|_| Instant::now())
        };
        sample_interval
    }

    pub fn set_external_processes(
        &self,
        processes: Vec<ExternalProcess>,
    ) -> Result<(), TelemetryError> {
        let mut state = self.state.lock();
        let config = state.config.as_mut().ok_or(TelemetryError::NotConfigured {
            operation: "setting external processes",
        })?;
        Arc::make_mut(config).external_processes = processes
            .into_iter()
            .map(|process| (process.pid, process.start_time_ms))
            .collect();
        Ok(())
    }

    pub fn set_sample_interval(
        &self,
        sample_interval_ms: u64,
    ) -> Result<Option<Duration>, TelemetryError> {
        let mut state = self.state.lock();
        let config = state.config.as_mut().ok_or(TelemetryError::NotConfigured {
            operation: "changing the sample interval",
        })?;
        let clamped = clamp_sample_interval(sample_interval_ms);
        Arc::make_mut(config).sample_interval = clamped;
        state.next_sample_at = if state.is_dormant() {
            None
        } else {
            clamped.map(|interval| Instant::now() + interval)
        };
        Ok(clamped)
    }

    pub fn sample_interval(&self) -> Option<Duration> {
        self.state
            .lock()
            .config
            .as_ref()
            .and_then(|config| config.sample_interval)
    }

    pub fn acquire_subscriber(&self) -> usize {
        let mut state = self.state.lock();
        let was_dormant = state.is_dormant();
        state.subscribers = state.subscribers.saturating_add(1);
        if was_dormant
            && state.config.as_ref().and_then(|c| c.sample_interval).is_some()
        {
            state.next_sample_at = Some(Instant::now());
        }
        state.subscribers
    }

    pub fn release_subscriber(&self) -> usize {
        let mut state = self.state.lock();
        state.subscribers = state.subscribers.saturating_sub(1);
        state.enter_dormant_if_idle();
        state.subscribers
    }

    pub fn subscriber_count(&self) -> usize {
        self.state.lock().subscribers
    }

    /// Returns true when at least one subscriber is attached or streaming is active.
    pub fn has_active_subscribers(&self) -> bool {
        !self.state.lock().is_dormant()
    }

    /// Acquires an RAII subscription that automatically releases on drop.
    pub fn subscribe(&self) -> SubscriberGuard<'_> {
        self.acquire_subscriber();
        SubscriberGuard { engine: self }
    }

    pub fn is_dormant(&self) -> bool {
        self.state.lock().is_dormant()
    }

    pub fn next_sample_at(&self) -> Option<Instant> {
        let state = self.state.lock();
        if state.is_dormant() {
            None
        } else {
            state.next_sample_at
        }
    }

    pub fn set_streaming(&self, enabled: bool) {
        let mut state = self.state.lock();
        state.streaming_enabled = enabled;
        if enabled {
            state.arm_next_if_active(Instant::now());
        } else {
            state.enter_dormant_if_idle();
        }
    }

    pub fn is_streaming(&self) -> bool {
        self.state.lock().streaming_enabled
    }

    fn collect_unlocked(
        &self,
        config: &Arc<CollectorConfig>,
        baseline: Option<Instant>,
        request_id: Option<String>,
    ) -> (Arc<ResourceSnapshot>, Instant) {
        if let Some(delay) = remaining_cpu_measurement_delay(baseline, Instant::now()) {
            thread::sleep(delay);
        }
        let mut collector = self.collector.lock();
        let (snapshot, refreshed_at) = collector.sample(config, request_id);
        (Arc::new(snapshot), refreshed_at)
    }

    pub fn sample_now(&self, request_id: Option<String>) -> Result<ResourceSnapshot, TelemetryError> {
        let (config, baseline, generation) = {
            let state = self.state.lock();
            let config = state
                .config
                .clone()
                .ok_or(TelemetryError::NotConfigured {
                    operation: "sampling",
                })?;
            (config, state.cpu_baseline_refreshed_at, state.generation)
        };
        let (shared, refreshed_at) = self.collect_unlocked(&config, baseline, request_id);
        let mut state = self.state.lock();
        state.history.record_arc(Arc::clone(&shared));
        if state.generation == generation {
            state.cpu_baseline_refreshed_at = Some(refreshed_at);
            state.next_sample_at = if state.is_dormant() {
                None
            } else {
                sample_now_deadline(state.next_sample_at, config.sample_interval, refreshed_at)
            };
        }
        Ok((*shared).clone())
    }

    pub fn sample_if_due(&self, now: Instant) -> Result<Option<Arc<ResourceSnapshot>>, TelemetryError> {
        let (config, baseline, generation) = {
            let state = self.state.lock();
            if state.is_dormant() {
                return Ok(None);
            }
            let Some(deadline) = state.next_sample_at else {
                return Ok(None);
            };
            if now < deadline {
                return Ok(None);
            }
            let config = state
                .config
                .clone()
                .ok_or(TelemetryError::NotConfigured {
                    operation: "sampling",
                })?;
            (config, state.cpu_baseline_refreshed_at, state.generation)
        };
        let (shared, refreshed_at) = self.collect_unlocked(&config, baseline, None);
        let mut state = self.state.lock();
        if state.generation != generation || state.is_dormant() {
            return Ok(None);
        }
        state.history.record_arc(Arc::clone(&shared));
        state.cpu_baseline_refreshed_at = Some(refreshed_at);
        state.next_sample_at = config.sample_interval.map(|interval| refreshed_at + interval);
        Ok(Some(shared))
    }

    /// On-demand sample that skips OS process enumeration when no subscriber is active.
    pub fn sample_if_active(
        &self,
        request_id: Option<String>,
    ) -> Result<Option<ResourceSnapshot>, TelemetryError> {
        if !self.has_active_subscribers() {
            return Ok(None);
        }
        self.sample_now(request_id).map(Some)
    }

    /// Returns the OS process table only when at least one subscriber is active.
    pub fn process_table_if_active(&self) -> Option<Vec<ProcessTableEntry>> {
        self.has_active_subscribers()
            .then(Collector::process_table)
    }

    pub fn process_table(&self) -> Vec<ProcessTableEntry> {
        Collector::process_table()
    }

    pub fn read_history(
        &self,
        request_id: &str,
        window_ms: u64,
    ) -> Result<Vec<HistoryChunk>, TelemetryError> {
        let state = self.state.lock();
        if state.config.is_none() {
            return Err(TelemetryError::NotConfigured {
                operation: "reading history",
            });
        }
        Ok(state.history.read_chunks(request_id, window_ms, unix_time_ms()))
    }

    pub fn read_history_shared(
        &self,
        window_ms: u64,
    ) -> Result<Vec<Arc<ResourceSnapshot>>, TelemetryError> {
        let state = self.state.lock();
        if state.config.is_none() {
            return Err(TelemetryError::NotConfigured {
                operation: "reading history",
            });
        }
        Ok(state.history.read_shared(window_ms, unix_time_ms()))
    }

    pub fn read_history_snapshots(
        &self,
        window_ms: u64,
    ) -> Result<Vec<ResourceSnapshot>, TelemetryError> {
        let state = self.state.lock();
        if state.config.is_none() {
            return Err(TelemetryError::NotConfigured {
                operation: "reading history",
            });
        }
        Ok(state.history.read(window_ms, unix_time_ms()))
    }

    pub fn history_stats(&self) -> HistoryStats {
        self.state.lock().history.stats()
    }

    pub fn record_wakeup_drift(&self, expected_ms: u64, actual_ms: u64) -> JankSample {
        self.state.lock().jank.record(expected_ms, actual_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_reused_root_even_when_also_listed_as_external() -> Result<(), TelemetryError> {
        let engine = TelemetryEngine::new();
        let pid = std::process::id();
        engine.configure(pid, 0, vec![ExternalProcess { pid, start_time_ms: None }]);
        {
            let mut state = engine.state.lock();
            let Some(config) = state.config.as_mut() else {
                panic!("telemetry engine config should be initialized after configure()");
            };
            assert!(config.root_start_time.is_some());
            Arc::make_mut(config).root_start_time = Some(u64::MAX);
        }
        let snapshot = engine.sample_now(None)?;
        assert!(snapshot.processes.is_empty());
        assert!(snapshot.external_processes.is_empty());
        Ok(())
    }

    #[test]
    fn dormant_mode_skips_sampling_until_subscriber_attaches() -> Result<(), TelemetryError> {
        let engine = TelemetryEngine::new();
        let pid = std::process::id();
        assert!(engine.is_dormant());
        engine.configure(pid, 250, Vec::new());
        assert!(engine.is_dormant());
        assert!(engine.next_sample_at().is_none());
        assert!(engine.sample_if_due(Instant::now())?.is_none());

        assert_eq!(engine.acquire_subscriber(), 1);
        assert!(!engine.is_dormant());
        assert!(engine.next_sample_at().is_some());
        let snap = engine.sample_if_due(Instant::now() + Duration::from_secs(1))?;
        assert!(snap.is_some());

        assert_eq!(engine.release_subscriber(), 0);
        assert!(engine.is_dormant());
        assert!(!engine.has_active_subscribers());
        assert!(engine.next_sample_at().is_none());
        assert!(engine.sample_if_due(Instant::now() + Duration::from_secs(10))?.is_none());
        Ok(())
    }

    #[test]
    fn on_demand_helpers_skip_os_enumeration_without_subscribers() -> Result<(), TelemetryError> {
        let engine = TelemetryEngine::new();
        let pid = std::process::id();
        engine.configure(pid, 500, Vec::new());
        // Dormant configure does not establish a full-system CPU baseline.
        assert!(engine.state.lock().cpu_baseline_refreshed_at.is_none());
        assert!(!engine.has_active_subscribers());
        assert!(engine.sample_if_active(Some("dormant".into()))?.is_none());
        assert!(engine.process_table_if_active().is_none());

        {
            let _guard = engine.subscribe();
            assert!(engine.has_active_subscribers());
            assert_eq!(engine.subscriber_count(), 1);
            let snap = engine.sample_if_active(Some("active".into()))?;
            assert!(snap.is_some());
            assert!(
                engine
                    .process_table_if_active()
                    .is_some_and(|rows| rows.iter().any(|row| row.pid == pid))
            );
        }
        assert!(!engine.has_active_subscribers());
        assert!(engine.is_dormant());
        assert!(engine.sample_if_active(None)?.is_none());
        Ok(())
    }

    #[test]
    fn candidate_pid_selection_includes_descendants_only() {
        let table = vec![
            ProcessTableEntry { pid: 10, ppid: 1, name: "root".into() },
            ProcessTableEntry { pid: 11, ppid: 10, name: "child".into() },
            ProcessTableEntry { pid: 12, ppid: 11, name: "grandchild".into() },
            ProcessTableEntry { pid: 99, ppid: 1, name: "unrelated".into() },
            ProcessTableEntry { pid: 100, ppid: 99, name: "unrelated-child".into() },
        ];
        let roots = std::collections::HashSet::from([10]);
        let selected = crate::win_snapshot::select_candidate_pids_by_ppid(&table, &roots);
        assert_eq!(selected, std::collections::HashSet::from([10, 11, 12]));
    }
}
