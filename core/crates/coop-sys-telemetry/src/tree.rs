use std::collections::{HashMap, HashSet, VecDeque};

use crate::types::{MAX_PROCESS_NAME_BYTES, PROCESS_START_TIME_PRECISION_MS, truncate_utf8};

pub type ProcessIdentityRow = (u32, u32, u64);

/// Verifies that a process identity discovered in the primary `System` table
/// still refers to the same OS process in a secondary detail refresh, accounting
/// for any boot-epoch shift between the two `System` instances.
pub fn matches_process_start_time(discovered: u64, detail: u64, epoch_offset: i128) -> bool {
    i128::from(detail) - epoch_offset == i128::from(discovered)
}

/// Validates an external process `(pid, expected_start_time_ms)` against the
/// live `actual_start_time_ms` read from `sysinfo`.
/// Matches whole-second precision without admitting reused PIDs from adjacent seconds.
pub fn matches_external_identity(
    actual_start_time_ms: u64,
    expected_start_time_ms: Option<u64>,
) -> bool {
    expected_start_time_ms.is_none_or(|expected| {
        actual_start_time_ms == expected - (expected % PROCESS_START_TIME_PRECISION_MS)
    })
}

pub fn inaccessible_process_count(selected: usize, materialized: usize) -> usize {
    selected.saturating_sub(materialized)
}

/// Selects all `roots` present in `rows` and their descendants whose
/// `start_time_ms >= parent_start_time_ms`, preventing attribution to orphaned
/// children of a previously exited process that held the same reused PID.
pub fn select_tracked_pids(rows: &[ProcessIdentityRow], roots: &HashSet<u32>) -> HashSet<u32> {
    let mut children_by_parent = HashMap::<u32, Vec<(u32, u64)>>::new();
    let mut start_time_by_pid = HashMap::<u32, u64>::new();
    for (pid, ppid, start_time_ms) in rows {
        children_by_parent
            .entry(*ppid)
            .or_default()
            .push((*pid, *start_time_ms));
        start_time_by_pid.insert(*pid, *start_time_ms);
    }

    let mut tracked = HashSet::new();
    let mut visited_identities = HashSet::new();
    let mut queue = roots
        .iter()
        .filter_map(|pid| {
            start_time_by_pid
                .get(pid)
                .map(|start_time_ms| (*pid, *start_time_ms))
        })
        .collect::<VecDeque<_>>();

    while let Some((pid, start_time_ms)) = queue.pop_front() {
        if !visited_identities.insert((pid, start_time_ms)) {
            continue;
        }
        tracked.insert(pid);
        if let Some(children) = children_by_parent.get(&pid) {
            queue.extend(
                children
                    .iter()
                    .copied()
                    .filter(|(_, child_start_time_ms)| *child_start_time_ms >= start_time_ms),
            );
        }
    }

    tracked
}

/// Variant of [`select_tracked_pids`] that validates each root's expected
/// `start_time_ms` before traversing its descendants, rejecting recycled root PIDs.
pub fn select_tracked_pids_by_identity(
    rows: &[ProcessIdentityRow],
    roots: &[(u32, Option<u64>)],
) -> HashSet<u32> {
    let start_time_by_pid = rows
        .iter()
        .map(|(pid, _, start_time_ms)| (*pid, *start_time_ms))
        .collect::<HashMap<_, _>>();
    let verified_roots = roots
        .iter()
        .filter_map(|(pid, expected_start_time_ms)| {
            let actual_start_time_ms = *start_time_by_pid.get(pid)?;
            matches_external_identity(actual_start_time_ms, *expected_start_time_ms).then_some(*pid)
        })
        .collect::<HashSet<_>>();
    select_tracked_pids(rows, &verified_roots)
}

/// Name and parent pid from `/proc/<pid>/stat`: `pid (comm) state ppid ...`.
/// The name may itself contain spaces and parentheses, so it ends at the last `)`.
pub fn parse_proc_stat(stat: &[u8]) -> Option<(String, u32)> {
    let open = stat.iter().position(|&byte| byte == b'(')?;
    let close = stat.iter().rposition(|&byte| byte == b')')?;
    let name = stat.get(open + 1..close)?;
    let mut fields = stat.get(close + 1..)?.split(|&byte| byte == b' ');
    fields.next()?;
    fields.next()?;
    let ppid = std::str::from_utf8(fields.next()?).ok()?.parse().ok()?;
    let name = truncate_utf8(
        String::from_utf8_lossy(name).into_owned(),
        MAX_PROCESS_NAME_BYTES,
    );
    Some((name, ppid))
}
