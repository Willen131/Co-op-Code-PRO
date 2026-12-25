use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u32 = 3;
pub const MIN_SAMPLE_INTERVAL_MS: u64 = 250;
pub const MAX_SAMPLE_INTERVAL_MS: u64 = 60_000;
pub const PROCESS_START_TIME_PRECISION_MS: u64 = 1_000;
pub const MAX_PROCESS_NAME_BYTES: usize = 1_024;
pub const MAX_PROCESS_COMMAND_BYTES: usize = 16 * 1_024;
pub const MAX_PROCESS_STATUS_BYTES: usize = 256;

#[derive(Debug, thiserror::Error)]
pub enum TelemetryError {
    #[error("telemetry sample unavailable: {reason}")]
    SampleUnavailable { reason: String },
    #[error("telemetry engine must be configured before {operation}")]
    NotConfigured { operation: &'static str },
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalProcess {
    pub pid: u32,
    #[serde(default)]
    pub start_time_ms: Option<u64>,
}

impl ExternalProcess {
    pub fn estimated_history_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    pub cumulative_cpu_time: bool,
    pub current_cpu_percent: bool,
    pub resident_memory: bool,
    pub virtual_memory: bool,
    pub io_bytes: bool,
    pub process_start_time: bool,
    pub process_tree: bool,
}

impl Capabilities {
    pub const fn in_process() -> Self {
        Self {
            cumulative_cpu_time: true,
            current_cpu_percent: true,
            resident_memory: true,
            virtual_memory: true,
            io_bytes: true,
            process_start_time: true,
            process_tree: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IoSemantics {
    Storage,
    AllIo,
}

impl IoSemantics {
    pub const fn current() -> Self {
        if cfg!(target_os = "windows") {
            Self::AllIo
        } else {
            Self::Storage
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessSample {
    pub pid: u32,
    pub ppid: u32,
    pub start_time_ms: u64,
    pub run_time_ms: u64,
    pub name: String,
    pub command: String,
    pub status: String,
    pub cpu_percent: f32,
    pub cpu_time_ms: u64,
    pub resident_bytes: u64,
    pub virtual_bytes: u64,
    pub io_read_bytes: u64,
    pub io_write_bytes: u64,
    pub io_semantics: IoSemantics,
}

impl ProcessSample {
    pub fn estimated_history_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(self.name.len())
            .saturating_add(self.command.len())
            .saturating_add(self.status.len())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessTableEntry {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceSnapshot {
    pub version: u32,
    #[serde(rename = "type")]
    pub event_type: String,
    pub sequence: u64,
    pub sampled_at_unix_ms: u64,
    pub collection_duration_micros: u64,
    pub scanned_process_count: usize,
    pub retained_process_count: usize,
    pub inaccessible_process_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    pub external_processes: Vec<ExternalProcess>,
    pub processes: Vec<ProcessSample>,
}

impl ResourceSnapshot {
    pub fn retained_entry_count(&self) -> usize {
        self.processes
            .len()
            .saturating_add(self.external_processes.len())
    }

    pub fn estimated_history_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(
                self.processes
                    .iter()
                    .map(ProcessSample::estimated_history_bytes)
                    .sum::<usize>(),
            )
            .saturating_add(
                self.external_processes
                    .iter()
                    .map(ExternalProcess::estimated_history_bytes)
                    .sum::<usize>(),
            )
    }

    pub fn tree_metrics(&self, root_pid: u32) -> ProcessTreeMetrics {
        let rows = self
            .processes
            .iter()
            .map(|sample| (sample.pid, sample.ppid, sample.start_time_ms))
            .collect::<Vec<_>>();
        let tracked = crate::tree::select_tracked_pids(&rows, &std::collections::HashSet::from([root_pid]));
        let mut metrics = ProcessTreeMetrics {
            root_pid,
            process_count: 0,
            io_semantics: IoSemantics::current(),
            ..ProcessTreeMetrics::default()
        };
        for sample in &self.processes {
            if !tracked.contains(&sample.pid) {
                continue;
            }
            metrics.process_count = metrics.process_count.saturating_add(1);
            metrics.cpu_percent += sample.cpu_percent;
            metrics.cpu_time_ms = metrics.cpu_time_ms.saturating_add(sample.cpu_time_ms);
            metrics.resident_bytes = metrics.resident_bytes.saturating_add(sample.resident_bytes);
            metrics.virtual_bytes = metrics.virtual_bytes.saturating_add(sample.virtual_bytes);
            metrics.io_read_bytes = metrics.io_read_bytes.saturating_add(sample.io_read_bytes);
            metrics.io_write_bytes = metrics.io_write_bytes.saturating_add(sample.io_write_bytes);
        }
        metrics
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessTreeMetrics {
    pub root_pid: u32,
    pub process_count: usize,
    pub cpu_percent: f32,
    pub cpu_time_ms: u64,
    pub resident_bytes: u64,
    pub virtual_bytes: u64,
    pub io_read_bytes: u64,
    pub io_write_bytes: u64,
    pub io_semantics: IoSemantics,
}

impl Default for ProcessTreeMetrics {
    fn default() -> Self {
        Self {
            root_pid: 0,
            process_count: 0,
            cpu_percent: 0.0,
            cpu_time_ms: 0,
            resident_bytes: 0,
            virtual_bytes: 0,
            io_read_bytes: 0,
            io_write_bytes: 0,
            io_semantics: IoSemantics::current(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryChunk {
    pub version: u32,
    #[serde(rename = "type")]
    pub event_type: String,
    pub request_id: String,
    pub done: bool,
    pub snapshots: Vec<ResourceSnapshot>,
}

pub fn truncate_utf8(mut value: String, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value;
    }
    let mut boundary = max_bytes;
    while !value.is_char_boundary(boundary) {
        boundary = boundary.saturating_sub(1);
    }
    value.truncate(boundary);
    value
}

pub fn unix_time_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn clamp_sample_interval(sample_interval_ms: u64) -> Option<Duration> {
    (sample_interval_ms > 0).then(|| {
        Duration::from_millis(
            sample_interval_ms.clamp(MIN_SAMPLE_INTERVAL_MS, MAX_SAMPLE_INTERVAL_MS),
        )
    })
}
