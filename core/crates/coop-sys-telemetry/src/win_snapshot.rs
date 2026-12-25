//! @layer L1
//! @purpose Lightweight Windows Toolhelp32 process tree discovery without OpenProcess calls.
//! @invariants Zero external subprocesses; skips PID 0 and closes snapshot handle via RAII.
//! @public-surface Internal discovery helper for collector

#[cfg(any(windows, test))]
use std::collections::{HashMap, HashSet, VecDeque};

#[cfg(any(windows, test))]
use crate::types::ProcessTableEntry;

/// Breadth-first candidate PID selection from lightweight `(pid, ppid)` rows.
/// Used before targeted detail refresh so unrelated OS processes are never opened.
#[cfg(any(windows, test))]
pub(crate) fn select_candidate_pids_by_ppid(
    entries: &[ProcessTableEntry],
    roots: &HashSet<u32>,
) -> HashSet<u32> {
    if roots.is_empty() {
        return HashSet::new();
    }
    let mut present = HashSet::with_capacity(entries.len());
    let mut children_by_parent = HashMap::<u32, Vec<u32>>::new();
    for entry in entries {
        present.insert(entry.pid);
        children_by_parent
            .entry(entry.ppid)
            .or_default()
            .push(entry.pid);
    }
    let mut selected = HashSet::new();
    let mut queue = roots
        .iter()
        .copied()
        .filter(|pid| present.contains(pid))
        .collect::<VecDeque<_>>();
    while let Some(pid) = queue.pop_front() {
        if !selected.insert(pid) {
            continue;
        }
        if let Some(children) = children_by_parent.get(&pid) {
            for &child in children {
                if !selected.contains(&child) {
                    queue.push_back(child);
                }
            }
        }
    }
    selected
}

#[cfg(windows)]
pub(crate) fn win32_process_table() -> Option<Vec<ProcessTableEntry>> {
    use std::os::windows::io::RawHandle;

    use crate::types::{MAX_PROCESS_NAME_BYTES, truncate_utf8};

    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    const INVALID_HANDLE_VALUE: RawHandle = -1isize as RawHandle;
    const MAX_PATH: usize = 260;

    #[repr(C)]
    struct ProcessEntry32W {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        th32_default_heap_id: usize,
        th32_module_id: u32,
        cnt_threads: u32,
        th32_parent_process_id: u32,
        pc_pri_class_base: i32,
        dw_flags: u32,
        sz_exe_file: [u16; MAX_PATH],
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, process_id: u32) -> RawHandle;
        fn Process32FirstW(snapshot: RawHandle, entry: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(snapshot: RawHandle, entry: *mut ProcessEntry32W) -> i32;
        fn CloseHandle(handle: RawHandle) -> i32;
    }

    struct SnapshotGuard(RawHandle);
    impl Drop for SnapshotGuard {
        fn drop(&mut self) {
            // SAFETY: SnapshotGuard owns the valid Toolhelp32 snapshot handle.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    // SAFETY: TH32CS_SNAPPROCESS captures a read-only snapshot of OS processes.
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if raw.is_null() || raw == INVALID_HANDLE_VALUE {
        return None;
    }
    let snapshot = SnapshotGuard(raw);
    let mut entry = ProcessEntry32W {
        dw_size: size_of::<ProcessEntry32W>() as u32,
        cnt_usage: 0,
        th32_process_id: 0,
        th32_default_heap_id: 0,
        th32_module_id: 0,
        cnt_threads: 0,
        th32_parent_process_id: 0,
        pc_pri_class_base: 0,
        dw_flags: 0,
        sz_exe_file: [0u16; MAX_PATH],
    };
    let mut processes = Vec::with_capacity(256);
    // SAFETY: entry.dw_size matches ProcessEntry32W and snapshot handle is valid.
    let mut has_next = unsafe { Process32FirstW(snapshot.0, &mut entry) } != 0;
    while has_next {
        let pid = entry.th32_process_id;
        if pid != 0 {
            let nul = entry
                .sz_exe_file
                .iter()
                .position(|&unit| unit == 0)
                .unwrap_or(MAX_PATH);
            let name = truncate_utf8(
                String::from_utf16_lossy(&entry.sz_exe_file[..nul]),
                MAX_PROCESS_NAME_BYTES,
            );
            processes.push(ProcessTableEntry {
                pid,
                ppid: entry.th32_parent_process_id,
                name,
            });
        }
        // SAFETY: entry remains valid and initialized across Process32NextW calls.
        has_next = unsafe { Process32NextW(snapshot.0, &mut entry) } != 0;
    }
    processes.sort_by_key(|process| process.pid);
    processes.dedup_by_key(|process| process.pid);
    Some(processes)
}
