use std::collections::HashSet;
use std::time::Duration;

use coop_sys_telemetry::tree::parse_proc_stat;
use coop_sys_telemetry::{
    DEFAULT_JANK_THRESHOLD_MS, DEFAULT_NOTICEABLE_STALL_MS, DEFAULT_SLEEP_JUMP_THRESHOLD_MS,
    DEFAULT_STALL_THRESHOLD_MS, ExternalProcess, HISTORY_CHUNK_SNAPSHOTS, HISTORY_RETENTION_MS,
    HistoryLimits, HistoryRing, IoSemantics, JankDetector, MAX_HISTORY_BYTES,
    MAX_HISTORY_ENTRIES, MAX_HISTORY_SNAPSHOTS, MAX_PROCESS_NAME_BYTES, PROTOCOL_VERSION,
    ProcessSample, ResourceSnapshot, TelemetryEngine, TelemetryError, clamp_sample_interval,
    inaccessible_process_count, matches_external_identity, matches_process_start_time,
    paginate_history_chunks, sample_wakeup_drift, select_tracked_pids,
    select_tracked_pids_by_identity, truncate_utf8,
};

fn sample_snapshot(sequence: u64, sampled_at_unix_ms: u64) -> ResourceSnapshot {
    ResourceSnapshot {
        version: PROTOCOL_VERSION,
        event_type: String::from("snapshot"),
        sequence,
        sampled_at_unix_ms,
        collection_duration_micros: 1,
        scanned_process_count: 0,
        retained_process_count: 0,
        inaccessible_process_count: 0,
        request_id: Some(String::from("req-1")),
        external_processes: Vec::new(),
        processes: Vec::new(),
    }
}

#[test]
fn selects_roots_and_rejects_pid_reuse_by_start_time() {
    let rows = vec![
        (10, 1, 1_000),
        (11, 10, 1_100),
        (12, 11, 1_200),
        (20, 1, 5_000),
        (21, 20, 4_000),
        (22, 20, 5_100),
        (23, 21, 5_200),
    ];
    assert_eq!(
        select_tracked_pids(&rows, &HashSet::from([10, 20])),
        HashSet::from([10, 11, 12, 20, 22])
    );
    assert!(select_tracked_pids(&rows, &HashSet::from([99])).is_empty());
    assert_eq!(
        select_tracked_pids_by_identity(&rows, &[(20, Some(2_000)), (10, Some(1_500))]),
        HashSet::from([10, 11, 12])
    );
}

#[test]
fn validates_external_identity_and_epoch_shifts() {
    for (actual, expected, matches) in [
        (10_000, None, true),
        (10_000, Some(10_000), true),
        (10_000, Some(10_999), true),
        (10_000, Some(11_000), false),
        (10_000, Some(9_999), false),
        (0, Some(999), true),
        (0, Some(1_000), false),
        (u64::MAX, None, true),
        (u64::MAX, Some(u64::MAX), false),
    ] {
        assert_eq!(matches_external_identity(actual, expected), matches);
    }

    assert!(matches_process_start_time(10_000, 13_600, 3_600));
    assert!(!matches_process_start_time(10_000, 13_601, 3_600));
    assert!(matches_process_start_time(10_000, 6_400, -3_600));
    assert!(!matches_process_start_time(10_000, 6_401, -3_600));
    assert_eq!(inaccessible_process_count(5, 3), 2);
    assert_eq!(inaccessible_process_count(3, 5), 0);
}

#[test]
fn clamps_intervals_to_supported_bounds() {
    assert_eq!(clamp_sample_interval(0), None);
    assert_eq!(clamp_sample_interval(1), Some(Duration::from_millis(250)));
    assert_eq!(clamp_sample_interval(250), Some(Duration::from_millis(250)));
    assert_eq!(
        clamp_sample_interval(100_000),
        Some(Duration::from_millis(60_000))
    );
}

#[test]
fn requires_configuration_before_sampling_or_mutating() {
    let engine = TelemetryEngine::new();
    assert!(matches!(
        engine.sample_now(None),
        Err(TelemetryError::NotConfigured { .. })
    ));
    assert!(matches!(
        engine.set_external_processes(Vec::new()),
        Err(TelemetryError::NotConfigured { .. })
    ));
    assert!(matches!(
        engine.set_sample_interval(1_000),
        Err(TelemetryError::NotConfigured { .. })
    ));
    assert!(matches!(
        engine.read_history("h-1", 60_000),
        Err(TelemetryError::NotConfigured { .. })
    ));
}

#[test]
fn bounds_history_by_count_entries_bytes_and_backward_clock() {
    assert_eq!(MAX_HISTORY_SNAPSHOTS, 3_600);
    assert_eq!(MAX_HISTORY_ENTRIES, 20_000);
    assert_eq!(MAX_HISTORY_BYTES, 64 * 1024 * 1024);
    assert_eq!(HISTORY_RETENTION_MS, 3_600_000);

    let mut ring = HistoryRing::new();
    for sequence in 0..=MAX_HISTORY_SNAPSHOTS {
        ring.record(&sample_snapshot(sequence as u64, sequence as u64 * 1_000));
    }
    assert_eq!(ring.len(), MAX_HISTORY_SNAPSHOTS);
    assert_eq!(
        ring.read(10_000, MAX_HISTORY_SNAPSHOTS as u64 * 1_000).len(),
        11
    );
    assert!(ring.read(0, 500).is_empty());

    let mut byte_ring = HistoryRing::new();
    let process = ProcessSample {
        pid: 1,
        ppid: 0,
        start_time_ms: 0,
        run_time_ms: 0,
        name: String::from("proc"),
        command: "x".repeat(128),
        status: String::from("Run"),
        cpu_percent: 0.0,
        cpu_time_ms: 0,
        resident_bytes: 0,
        virtual_bytes: 0,
        io_read_bytes: 0,
        io_write_bytes: 0,
        io_semantics: IoSemantics::Storage,
    };
    let mut base = sample_snapshot(0, 0);
    base.external_processes = vec![ExternalProcess {
        pid: 7,
        start_time_ms: Some(1_000),
    }];
    base.processes = vec![process];
    let one_bytes = base.estimated_history_bytes();
    let limits = HistoryLimits {
        max_age_ms: HISTORY_RETENTION_MS,
        max_snapshots: 10,
        max_entries: 4,
        max_bytes: one_bytes * 2,
    };
    for sequence in 0..3 {
        let mut snap = base.clone();
        snap.sequence = sequence;
        snap.sampled_at_unix_ms = sequence * 1_000;
        byte_ring.record_with_limits(&snap, limits);
    }
    let stats = byte_ring.stats();
    assert_eq!(stats.snapshot_count, 2);
    assert_eq!(stats.entry_count, 4);
    assert!(stats.estimated_bytes <= one_bytes * 2);

    byte_ring.record(&sample_snapshot(99, 500));
    assert_eq!(byte_ring.len(), 1);
    assert_eq!(byte_ring.read(1_000, 500)[0].sequence, 99);
}

#[test]
fn paginates_history_chunks_including_empty_case() {
    let empty = paginate_history_chunks("empty", Vec::new(), HISTORY_CHUNK_SNAPSHOTS);
    assert_eq!(empty.len(), 1);
    assert!(empty[0].done);
    assert!(empty[0].snapshots.is_empty());

    let snaps = (0..(HISTORY_CHUNK_SNAPSHOTS + 5))
        .map(|index| sample_snapshot(index as u64, index as u64 * 1_000))
        .collect::<Vec<_>>();
    let chunks = paginate_history_chunks("paged", snaps, HISTORY_CHUNK_SNAPSHOTS);
    assert_eq!(chunks.len(), 2);
    assert!(!chunks[0].done);
    assert_eq!(chunks[0].snapshots.len(), HISTORY_CHUNK_SNAPSHOTS);
    assert!(chunks[1].done);
    assert_eq!(chunks[1].snapshots.len(), 5);
}

#[test]
fn detects_wakeup_drift_and_filters_sleep_resume_jumps() {
    let normal = sample_wakeup_drift(1_000, 1_010);
    assert_eq!(normal.drift_ms, 10);
    assert!(!normal.is_jank);
    assert!(!normal.sleep_resume_filtered);

    let jank = sample_wakeup_drift(1_000, 1_000 + DEFAULT_JANK_THRESHOLD_MS);
    assert!(jank.is_jank);
    assert!(!jank.is_stall);

    let stall = sample_wakeup_drift(1_000, 1_000 + DEFAULT_STALL_THRESHOLD_MS);
    assert!(stall.is_stall);
    assert!(!stall.is_noticeable_stall);

    let noticeable = sample_wakeup_drift(1_000, 1_000 + DEFAULT_NOTICEABLE_STALL_MS);
    assert!(noticeable.is_noticeable_stall);

    let sleep_jump = sample_wakeup_drift(1_000, 1_000 + DEFAULT_SLEEP_JUMP_THRESHOLD_MS);
    assert!(sleep_jump.sleep_resume_filtered);
    assert!(!sleep_jump.is_jank);
    assert!(!sleep_jump.is_stall);

    let backward = sample_wakeup_drift(2_000, 1_000);
    assert!(backward.clock_moved_backward);
    assert_eq!(backward.drift_ms, 0);

    let mut detector = JankDetector::default();
    detector.record(0, DEFAULT_JANK_THRESHOLD_MS + 10);
    detector.record(0, DEFAULT_NOTICEABLE_STALL_MS + 10);
    detector.record(0, DEFAULT_SLEEP_JUMP_THRESHOLD_MS + 10);
    assert_eq!(detector.jank_count(), 2);
    assert_eq!(detector.stall_count(), 1);
    assert_eq!(detector.sleep_resume_count(), 1);
    assert_eq!(detector.max_drift_ms(), DEFAULT_NOTICEABLE_STALL_MS + 10);
    assert!(detector.latest_noticeable_stall().is_some());
}

#[test]
fn samples_current_process_and_records_bounded_history() {
    let engine = TelemetryEngine::new();
    let own_pid = std::process::id();
    let clamped = engine.configure(own_pid, 10, Vec::new());
    assert_eq!(clamped, Some(Duration::from_millis(250)));

    let Ok(snapshot) = engine.sample_now(Some(String::from("live-1"))) else {
        panic!("configured engine should produce a snapshot");
    };
    assert_eq!(snapshot.version, PROTOCOL_VERSION);
    assert_eq!(snapshot.event_type, "snapshot");
    assert_eq!(snapshot.request_id.as_deref(), Some("live-1"));
    assert_eq!(snapshot.sequence, 1);

    let Some(own) = snapshot.processes.iter().find(|proc| proc.pid == own_pid) else {
        panic!("snapshot should include current process pid");
    };
    assert!(!own.command.is_empty());
    assert!(own.resident_bytes > 0);
    assert!(own.cpu_percent.is_finite());
    assert_eq!(own.io_semantics, IoSemantics::current());

    let metrics = snapshot.tree_metrics(own_pid);
    assert_eq!(metrics.root_pid, own_pid);
    assert_eq!(metrics.process_count, snapshot.processes.len());
    assert!(metrics.resident_bytes >= own.resident_bytes);

    let Ok(chunks) = engine.read_history("hist-1", 60_000) else {
        panic!("configured engine should read history");
    };
    assert_eq!(chunks.len(), 1);
    assert!(chunks[0].done);
    assert_eq!(chunks[0].snapshots.len(), 1);
    assert!(chunks[0].snapshots[0].request_id.is_none());

    let table = engine.process_table();
    assert!(table.iter().any(|entry| entry.pid == own_pid));
    assert!(table.windows(2).all(|pair| pair[0].pid < pair[1].pid));
    assert!(table.iter().all(|entry| entry.pid > 0));

    let Ok(json) = serde_json::to_string(&snapshot) else {
        panic!("snapshot should serialize to json");
    };
    assert!(json.contains("\"sampledAtUnixMs\""));
    assert!(json.contains("\"collectionDurationMicros\""));
    assert!(json.contains(if cfg!(target_os = "windows") {
        "\"all-io\""
    } else {
        "\"storage\""
    }));
}

#[test]
fn rejects_reused_external_pid_and_truncates_utf8_safely() {
    let engine = TelemetryEngine::new();
    let own_pid = std::process::id();
    engine.configure(
        u32::MAX,
        0,
        vec![ExternalProcess {
            pid: own_pid,
            start_time_ms: Some(0),
        }],
    );
    let Ok(snapshot) = engine.sample_now(None) else {
        panic!("snapshot should succeed with mismatched external pid");
    };
    assert!(snapshot.external_processes.is_empty());
    assert!(snapshot.processes.is_empty());

    let value = "é".repeat(MAX_PROCESS_NAME_BYTES);
    let truncated = truncate_utf8(value, MAX_PROCESS_NAME_BYTES - 1);
    assert!(truncated.len() < MAX_PROCESS_NAME_BYTES);
    assert!(truncated.is_char_boundary(truncated.len()));

    assert_eq!(
        parse_proc_stat(b"4242 (tmux: server) S 1 4242 4242 0 -1 4194560 3101"),
        Some((String::from("tmux: server"), 1))
    );
    assert_eq!(
        parse_proc_stat(b"77 (a) b (c)) R 4242 77 77 34816 77 4194304"),
        Some((String::from("a) b (c)"), 4242))
    );
    assert_eq!(parse_proc_stat(b"77 (truncated"), None);
}

#[test]
fn tree_metrics_respects_root_pid_and_pid_reuse() {
    let make_proc = |pid, ppid, start_time_ms, resident_bytes| ProcessSample {
        pid,
        ppid,
        start_time_ms,
        run_time_ms: 0,
        name: String::from("p"),
        command: String::from("p"),
        status: String::from("Run"),
        cpu_percent: 1.0,
        cpu_time_ms: 10,
        resident_bytes,
        virtual_bytes: 0,
        io_read_bytes: 5,
        io_write_bytes: 2,
        io_semantics: IoSemantics::current(),
    };
    let mut snapshot = sample_snapshot(1, 1_000);
    snapshot.processes = vec![
        make_proc(10, 1, 2_000, 100),
        make_proc(11, 10, 2_100, 200),
        make_proc(12, 10, 1_000, 400),
        make_proc(99, 1, 2_000, 800),
    ];

    let tree = snapshot.tree_metrics(10);
    assert_eq!(tree.root_pid, 10);
    assert_eq!(tree.process_count, 2);
    assert_eq!(tree.resident_bytes, 300);
    assert_eq!(tree.io_read_bytes, 10);
    assert_eq!(tree.io_write_bytes, 4);

    let missing = snapshot.tree_metrics(777);
    assert_eq!(missing.root_pid, 777);
    assert_eq!(missing.process_count, 0);
    assert_eq!(missing.resident_bytes, 0);
}

#[test]
fn history_ring_shares_arc_snapshots_without_cloning() {
    let mut ring = HistoryRing::new();
    let shared = std::sync::Arc::new(ResourceSnapshot {
        request_id: None,
        ..sample_snapshot(7, 5_000)
    });
    ring.record_arc(std::sync::Arc::clone(&shared));
    let first = ring.read_shared(10_000, 5_000);
    let second = ring.read_shared(10_000, 5_000);
    assert_eq!(first.len(), 1);
    assert_eq!(second.len(), 1);
    assert!(std::sync::Arc::ptr_eq(&shared, &first[0]));
    assert!(std::sync::Arc::ptr_eq(&first[0], &second[0]));
}
