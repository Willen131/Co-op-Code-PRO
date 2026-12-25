use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use sysinfo::{
    MINIMUM_CPU_UPDATE_INTERVAL, Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind,
};

pub use crate::engine::TelemetryEngine;
use crate::tree::{
    inaccessible_process_count, matches_external_identity, matches_process_start_time,
    select_tracked_pids,
};
#[cfg(target_os = "linux")]
use crate::tree::parse_proc_stat;
use crate::types::{
    ExternalProcess, IoSemantics, MAX_PROCESS_COMMAND_BYTES, MAX_PROCESS_NAME_BYTES,
    MAX_PROCESS_STATUS_BYTES, PROTOCOL_VERSION, ProcessSample, ProcessTableEntry, ResourceSnapshot,
    truncate_utf8, unix_time_ms,
};

const TWO_STAGE_PROCESS_REFRESH: bool =
    cfg!(any(target_os = "linux", target_os = "macos", target_os = "windows"));

#[derive(Debug, Clone)]
pub(crate) struct CollectorConfig {
    pub(crate) root_pid: u32,
    pub(crate) root_start_time: Option<u64>,
    pub(crate) sample_interval: Option<Duration>,
    pub(crate) external_processes: HashMap<u32, Option<u64>>,
}

pub(crate) struct Collector {
    system: System,
    sequence: u64,
    cpu_baseline_refreshed_at: Option<Instant>,
    #[cfg(windows)]
    last_targeted_pids: HashSet<u32>,
}

impl Collector {
    pub(crate) fn new() -> Self {
        Self {
            system: System::new(),
            sequence: 0,
            cpu_baseline_refreshed_at: None,
            #[cfg(windows)]
            last_targeted_pids: HashSet::new(),
        }
    }

    pub(crate) fn prime_cpu_usage_for(&mut self, root_pid: u32, external_pids: &[u32]) -> Instant {
        #[cfg(windows)]
        if let Some(table) = crate::win_snapshot::win32_process_table() {
            let mut roots = external_pids.iter().copied().collect::<HashSet<_>>();
            if root_pid != u32::MAX {
                roots.insert(root_pid);
            }
            let candidates = crate::win_snapshot::select_candidate_pids_by_ppid(&table, &roots);
            let refresh_pids = candidates
                .union(&self.last_targeted_pids)
                .copied()
                .map(Pid::from_u32)
                .collect::<Vec<_>>();
            if !refresh_pids.is_empty() {
                self.system.refresh_processes_specifics(
                    ProcessesToUpdate::Some(&refresh_pids),
                    true,
                    ProcessRefreshKind::nothing().with_cpu().without_tasks(),
                );
            }
            self.last_targeted_pids = candidates;
            let now = Instant::now();
            self.cpu_baseline_refreshed_at = Some(now);
            return now;
        }
        let _ = (root_pid, external_pids);
        self.system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            process_discovery_refresh_kind(),
        );
        let now = Instant::now();
        self.cpu_baseline_refreshed_at = Some(now);
        now
    }

    pub(crate) fn root_start_time(&self, root_pid: u32) -> Option<u64> {
        self.system
            .process(Pid::from_u32(root_pid))
            .map(sysinfo::Process::start_time)
    }

    pub(crate) fn lookup_root_start_time(&mut self, root_pid: u32) -> Option<u64> {
        if root_pid == u32::MAX {
            return None;
        }
        let pid = Pid::from_u32(root_pid);
        self.system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[pid]),
            true,
            ProcessRefreshKind::nothing().without_tasks(),
        );
        self.root_start_time(root_pid)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn process_table() -> Vec<ProcessTableEntry> {
        use std::io::Read;

        let Ok(entries) = std::fs::read_dir("/proc") else {
            return Vec::new();
        };
        let mut buffer = Vec::with_capacity(512);
        let mut processes = entries
            .filter_map(|entry| {
                let entry = entry.ok()?;
                let pid = entry.file_name().to_str()?.parse::<u32>().ok()?;
                buffer.clear();
                std::fs::File::open(entry.path().join("stat"))
                    .ok()?
                    .read_to_end(&mut buffer)
                    .ok()?;
                let (name, ppid) = parse_proc_stat(&buffer)?;
                Some(ProcessTableEntry { pid, ppid, name })
            })
            .collect::<Vec<_>>();
        processes.sort_by_key(|process| process.pid);
        processes
    }

    #[cfg(not(target_os = "linux"))]
    pub(crate) fn process_table() -> Vec<ProcessTableEntry> {
        #[cfg(windows)]
        if let Some(processes) = crate::win_snapshot::win32_process_table() {
            return processes;
        }
        // A separate System preserves snapshot CPU baselines.
        let mut process_table_system = System::new();
        process_table_system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing().without_tasks(),
        );
        let mut processes = process_table_system
            .processes()
            .iter()
            .filter_map(|(pid, process)| {
                let pid = pid.as_u32();
                // Kernel idle PID 0 would fail the server's positive-PID event schema.
                if pid == 0 {
                    return None;
                }
                Some(ProcessTableEntry {
                    pid,
                    ppid: process.parent().map(Pid::as_u32).unwrap_or(0),
                    name: truncate_utf8(
                        process.name().to_string_lossy().into_owned(),
                        MAX_PROCESS_NAME_BYTES,
                    ),
                })
            })
            .collect::<Vec<_>>();
        processes.sort_by_key(|process| process.pid);
        processes
    }
}

impl Collector {
    pub(crate) fn sample(
        &mut self,
        config: &CollectorConfig,
        request_id: Option<String>,
    ) -> (ResourceSnapshot, Instant) {
        let collection_started = Instant::now();
        #[cfg(windows)]
        if let Some(table) = crate::win_snapshot::win32_process_table() {
            return self.sample_windows_two_stage(config, request_id, collection_started, &table);
        }
        self.system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            process_discovery_refresh_kind(),
        );
        let refreshed_at = Instant::now();
        self.cpu_baseline_refreshed_at = Some(refreshed_at);

        let rows = self
            .system
            .processes()
            .iter()
            .map(|(pid, process)| {
                let pid = pid.as_u32();
                let ppid = process.parent().map(Pid::as_u32).unwrap_or(0);
                (pid, ppid, process.start_time().saturating_mul(1_000))
            })
            .collect::<Vec<_>>();
        let valid_root = self
            .system
            .process(Pid::from_u32(config.root_pid))
            .zip(config.root_start_time)
            .is_some_and(|(process, recorded)| {
                matches_process_start_time(recorded, process.start_time(), 0)
            });
        let external_processes = config
            .external_processes
            .iter()
            .filter_map(|(pid, expected_start_time_ms)| {
                if *pid == config.root_pid && !valid_root {
                    return None;
                }
                let process = self.system.process(Pid::from_u32(*pid))?;
                let actual_start_time_ms = process.start_time().saturating_mul(1_000);
                matches_external_identity(actual_start_time_ms, *expected_start_time_ms).then_some(
                    ExternalProcess {
                        pid: *pid,
                        start_time_ms: Some(actual_start_time_ms),
                    },
                )
            })
            .collect::<Vec<_>>();
        let mut roots = external_processes
            .iter()
            .map(|process| process.pid)
            .collect::<HashSet<_>>();
        if valid_root {
            roots.insert(config.root_pid);
        }
        let tracked = select_tracked_pids(&rows, &roots);
        let tracked_process_count = tracked.len();
        let process_details = self.refresh_details(&tracked);
        let sample_details = process_details
            .as_ref()
            .map_or(&self.system, |(details, _)| details);
        let start_time_offset = process_details
            .as_ref()
            .map_or(Some(0), |(_, offset)| *offset);
        let mut processes = tracked
            .into_iter()
            .filter_map(|pid| {
                self.build_process_sample(pid, sample_details, start_time_offset)
            })
            .collect::<Vec<_>>();
        drop(process_details);
        processes.sort_by_key(|process| process.pid);
        self.sequence = self.sequence.saturating_add(1);

        (
            ResourceSnapshot {
                version: PROTOCOL_VERSION,
                event_type: String::from("snapshot"),
                sequence: self.sequence,
                sampled_at_unix_ms: unix_time_ms(),
                collection_duration_micros: collection_started.elapsed().as_micros() as u64,
                scanned_process_count: self.system.processes().len(),
                retained_process_count: processes.len(),
                inaccessible_process_count: inaccessible_process_count(
                    tracked_process_count,
                    processes.len(),
                ),
                request_id,
                external_processes,
                processes,
            },
            refreshed_at,
        )
    }

    fn refresh_details(&self, tracked: &HashSet<u32>) -> Option<(System, Option<i128>)> {
        if !TWO_STAGE_PROCESS_REFRESH || tracked.is_empty() {
            return None;
        }
        let monitor_pid = Pid::from_u32(std::process::id());
        let mut detail_pids = tracked
            .iter()
            .copied()
            .map(Pid::from_u32)
            .collect::<Vec<_>>();
        if !tracked.contains(&monitor_pid.as_u32()) {
            detail_pids.push(monitor_pid);
        }
        // Detail fields need no baseline; drop command data and OS handles after each sample.
        let mut details = System::new();
        details.refresh_processes_specifics(
            ProcessesToUpdate::Some(&detail_pids),
            true,
            process_refresh_kind().without_cpu(),
        );
        // Monitor PID cannot be replaced during collection, exposing any boot-epoch shift.
        let start_time_offset = self.system.process(monitor_pid).and_then(|process| {
            details.process(monitor_pid).map(|detail| {
                i128::from(detail.start_time()) - i128::from(process.start_time())
            })
        });
        Some((details, start_time_offset))
    }

    #[cfg(windows)]
    fn sample_windows_two_stage(
        &mut self,
        config: &CollectorConfig,
        request_id: Option<String>,
        collection_started: Instant,
        table: &[ProcessTableEntry],
    ) -> (ResourceSnapshot, Instant) {
        let mut candidate_roots = config.external_processes.keys().copied().collect::<HashSet<_>>();
        if config.root_pid != u32::MAX {
            candidate_roots.insert(config.root_pid);
        }
        let candidates = crate::win_snapshot::select_candidate_pids_by_ppid(table, &candidate_roots);
        let refresh_pids = candidates
            .union(&self.last_targeted_pids)
            .copied()
            .map(Pid::from_u32)
            .collect::<Vec<_>>();
        if !refresh_pids.is_empty() {
            self.system.refresh_processes_specifics(
                ProcessesToUpdate::Some(&refresh_pids),
                true,
                process_refresh_kind(),
            );
        }
        let refreshed_at = Instant::now();
        self.cpu_baseline_refreshed_at = Some(refreshed_at);
        self.last_targeted_pids = candidates.clone();

        let rows = candidates
            .iter()
            .filter_map(|&pid| {
                let process = self.system.process(Pid::from_u32(pid))?;
                let ppid = process.parent().map(Pid::as_u32).unwrap_or(0);
                Some((pid, ppid, process.start_time().saturating_mul(1_000)))
            })
            .collect::<Vec<_>>();
        let valid_root = self
            .system
            .process(Pid::from_u32(config.root_pid))
            .zip(config.root_start_time)
            .is_some_and(|(process, recorded)| {
                matches_process_start_time(recorded, process.start_time(), 0)
            });
        let external_processes = config
            .external_processes
            .iter()
            .filter_map(|(pid, expected_start_time_ms)| {
                if *pid == config.root_pid && !valid_root {
                    return None;
                }
                let process = self.system.process(Pid::from_u32(*pid))?;
                let actual_start_time_ms = process.start_time().saturating_mul(1_000);
                matches_external_identity(actual_start_time_ms, *expected_start_time_ms).then_some(
                    ExternalProcess {
                        pid: *pid,
                        start_time_ms: Some(actual_start_time_ms),
                    },
                )
            })
            .collect::<Vec<_>>();
        let mut roots = external_processes
            .iter()
            .map(|process| process.pid)
            .collect::<HashSet<_>>();
        if valid_root {
            roots.insert(config.root_pid);
        }
        let tracked = select_tracked_pids(&rows, &roots);
        let tracked_process_count = tracked.len();
        let mut processes = tracked
            .into_iter()
            .filter_map(|pid| self.build_process_sample(pid, &self.system, Some(0)))
            .collect::<Vec<_>>();
        processes.sort_by_key(|process| process.pid);
        self.sequence = self.sequence.saturating_add(1);

        (
            ResourceSnapshot {
                version: PROTOCOL_VERSION,
                event_type: String::from("snapshot"),
                sequence: self.sequence,
                sampled_at_unix_ms: unix_time_ms(),
                collection_duration_micros: collection_started.elapsed().as_micros() as u64,
                scanned_process_count: table.len(),
                retained_process_count: processes.len(),
                inaccessible_process_count: inaccessible_process_count(
                    tracked_process_count,
                    processes.len(),
                ),
                request_id,
                external_processes,
                processes,
            },
            refreshed_at,
        )
    }
}

impl Collector {
    fn build_process_sample(
        &self,
        pid: u32,
        sample_details: &System,
        start_time_offset: Option<i128>,
    ) -> Option<ProcessSample> {
        let process = self.system.process(Pid::from_u32(pid))?;
        let details = sample_details.process(Pid::from_u32(pid))?;
        if !matches_process_start_time(
            process.start_time(),
            details.start_time(),
            start_time_offset?,
        ) {
            return None;
        }
        let disk_usage = details.disk_usage();
        let command = if details.cmd().is_empty() {
            truncate_utf8(
                process.name().to_string_lossy().into_owned(),
                MAX_PROCESS_COMMAND_BYTES,
            )
        } else {
            join_truncated_command(details.cmd(), MAX_PROCESS_COMMAND_BYTES)
        };

        Some(ProcessSample {
            pid,
            ppid: process.parent().map(Pid::as_u32).unwrap_or(0),
            start_time_ms: process.start_time().saturating_mul(1_000),
            run_time_ms: process.run_time().saturating_mul(1_000),
            name: truncate_utf8(
                process.name().to_string_lossy().into_owned(),
                MAX_PROCESS_NAME_BYTES,
            ),
            command,
            status: truncate_utf8(
                format!("{:?}", process.status()),
                MAX_PROCESS_STATUS_BYTES,
            ),
            cpu_percent: process.cpu_usage(),
            cpu_time_ms: process.accumulated_cpu_time(),
            resident_bytes: details.memory(),
            virtual_bytes: details.virtual_memory(),
            io_read_bytes: disk_usage.total_read_bytes,
            io_write_bytes: disk_usage.total_written_bytes,
            io_semantics: IoSemantics::current(),
        })
    }
}

// Keep CPU baselines separate; metadata refreshes reset Linux process times.
pub(crate) fn process_discovery_refresh_kind() -> ProcessRefreshKind {
    if TWO_STAGE_PROCESS_REFRESH {
        ProcessRefreshKind::nothing().with_cpu().without_tasks()
    } else {
        process_refresh_kind()
    }
}

pub(crate) fn process_refresh_kind() -> ProcessRefreshKind {
    ProcessRefreshKind::nothing()
        .with_memory()
        .with_cpu()
        .with_disk_usage()
        .with_cmd(UpdateKind::OnlyIfNotSet)
        .without_tasks()
}

pub(crate) fn remaining_cpu_measurement_delay(
    baseline_refreshed_at: Option<Instant>,
    now: Instant,
) -> Option<Duration> {
    baseline_refreshed_at
        .and_then(|baseline| MINIMUM_CPU_UPDATE_INTERVAL.checked_sub(now.duration_since(baseline)))
        .filter(|delay| !delay.is_zero())
}

pub(crate) fn sample_now_deadline(
    current: Option<Instant>,
    interval: Option<Duration>,
    now: Instant,
) -> Option<Instant> {
    current.or_else(|| interval.map(|duration| now + duration))
}

fn join_truncated_command(parts: &[std::ffi::OsString], max_bytes: usize) -> String {
    let mut out = String::new();
    for (index, part) in parts.iter().enumerate() {
        if out.len() >= max_bytes {
            break;
        }
        if index > 0 {
            if out.len() + 1 > max_bytes {
                break;
            }
            out.push(' ');
        }
        let text = part.to_string_lossy();
        let remaining = max_bytes.saturating_sub(out.len());
        if text.len() <= remaining {
            out.push_str(&text);
        } else {
            let mut boundary = remaining;
            while !text.is_char_boundary(boundary) {
                boundary = boundary.saturating_sub(1);
            }
            out.push_str(&text[..boundary]);
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_deadlines_and_cpu_measurement_window() {
        let now = Instant::now();
        let deadline = now + Duration::from_secs(1);
        assert_eq!(
            sample_now_deadline(Some(deadline), Some(Duration::from_secs(5)), now),
            Some(deadline)
        );
        assert!(remaining_cpu_measurement_delay(Some(now), now).is_some());
        assert_eq!(
            remaining_cpu_measurement_delay(Some(now), now + Duration::from_secs(1)),
            None
        );
        assert_eq!(remaining_cpu_measurement_delay(None, now), None);
    }

    #[test]
    fn refreshes_commands_only_if_not_set_and_enables_two_stage() {
        let refresh_kind = process_refresh_kind();
        assert_eq!(refresh_kind.cmd(), UpdateKind::OnlyIfNotSet);
        assert!(!refresh_kind.tasks());
        assert!(refresh_kind.cpu());
        assert!(refresh_kind.memory());
        assert!(refresh_kind.disk_usage());
        const { assert!(TWO_STAGE_PROCESS_REFRESH) };
        let discovery = process_discovery_refresh_kind();
        assert_eq!(discovery.cmd(), UpdateKind::Never);
        assert!(!discovery.memory());
        assert!(!discovery.disk_usage());
    }
}


