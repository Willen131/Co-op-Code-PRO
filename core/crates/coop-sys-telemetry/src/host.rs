//! Sample host CPU and memory on demand with a shared short-lived cache.
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::Serialize;
use sysinfo::{MINIMUM_CPU_UPDATE_INTERVAL, MemoryRefreshKind, System};

use crate::types::unix_time_ms;

const CACHE_TTL: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostResourcesSnapshot {
    pub sampled_at: u64,
    pub cpu_utilization: Option<f32>,
    pub cpu_count: usize,
    pub available_memory_bytes: u64,
    pub total_memory_bytes: u64,
}

/// Blocks for one CPU measurement interval on a cache miss.
pub fn host_resources() -> HostResourcesSnapshot {
    static CACHE: Mutex<Option<(Instant, HostResourcesSnapshot)>> = Mutex::new(None);

    // Hold the lock through both CPU readings so concurrent callers share one sample.
    let mut cache = CACHE.lock();
    if let Some((at, snapshot)) = *cache
        && at.elapsed() < CACHE_TTL
    {
        return snapshot;
    }

    let mut system = System::new();
    system.refresh_cpu_usage();
    let previous_count = system.cpus().len();
    std::thread::sleep(MINIMUM_CPU_UPDATE_INTERVAL.max(Duration::from_millis(200)));
    system.refresh_cpu_usage();
    system.refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram());

    let cpu_count = system.cpus().len();
    let total_memory_bytes = system.total_memory();
    let snapshot = HostResourcesSnapshot {
        sampled_at: unix_time_ms(),
        cpu_utilization: cpu_ratio(previous_count, cpu_count, system.global_cpu_usage()),
        cpu_count,
        available_memory_bytes: system.available_memory().min(total_memory_bytes),
        total_memory_bytes,
    };
    *cache = Some((Instant::now(), snapshot));
    snapshot
}

fn cpu_ratio(previous_count: usize, count: usize, percent: f32) -> Option<f32> {
    (count > 0 && previous_count == count && percent.is_finite())
        .then(|| (percent / 100.0).clamp(0.0, 1.0))
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;

    #[test]
    fn concurrent_requests_share_a_host_snapshot() -> Result<(), serde_json::Error> {
        let start = Barrier::new(2);
        let (first, second) = std::thread::scope(|scope| {
            let read = || {
                start.wait();
                crate::host_resources()
            };
            let other = scope.spawn(read);
            (
                read(),
                other
                    .join()
                    .unwrap_or_else(|err| std::panic::resume_unwind(err)),
            )
        });
        let snapshot = serde_json::to_value(first)?;
        assert_eq!(snapshot, serde_json::to_value(second)?);
        assert_eq!(snapshot, serde_json::to_value(crate::host_resources())?);
        assert!(snapshot["sampledAt"].as_u64().is_some_and(|ms| ms > 0));
        assert!(snapshot["cpuCount"].as_u64().is_some_and(|n| n > 0));
        assert!(
            snapshot["cpuUtilization"]
                .as_f64()
                .is_some_and(|n| (0.0..=1.0).contains(&n))
        );
        let total = snapshot["totalMemoryBytes"].as_u64().unwrap_or_default();
        assert!(total > 0);
        assert!(
            snapshot["availableMemoryBytes"]
                .as_u64()
                .is_some_and(|n| n <= total)
        );
        Ok(())
    }

    #[test]
    fn cpu_percentage_is_normalized_only_for_valid_samples() {
        assert_eq!(super::cpu_ratio(4, 4, 25.0), Some(0.25));
        assert_eq!(super::cpu_ratio(4, 4, 101.0), Some(1.0));
        assert_eq!(super::cpu_ratio(4, 4, -1.0), Some(0.0));
        assert_eq!(super::cpu_ratio(4, 4, f32::NAN), None);
        assert_eq!(super::cpu_ratio(0, 0, 0.0), None);
        assert_eq!(super::cpu_ratio(4, 3, 25.0), None);
    }
}
