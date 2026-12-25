//! @layer L1
//! @purpose Attach suspended children to private Windows jobs before any user code runs.
//! @invariants Temporary inheritable handles close before the spawn mutex unlocks.
//! @public-surface Internal Windows process backend

use std::fs::File;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::os::windows::process::ExitStatusExt;
use std::process::{Command, ExitStatus};
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};
use tokio::process::{ChildStderr, ChildStdin, ChildStdout};

use crate::{ProcessGuardError, win_spawn};

const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x00002000;
const JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION: i32 = 1;
const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: i32 = 9;
const WAIT_OBJECT_0: u32 = 0x0000_0000;
const WAIT_TIMEOUT: u32 = 0x0000_0102;
const WAIT_FAILED: u32 = 0xFFFF_FFFF;
const INFINITE: u32 = 0xFFFF_FFFF;

#[repr(C)]
#[derive(Default)]
struct BasicLimits {
    process_time: i64,
    job_time: i64,
    flags: u32,
    min_working_set: usize,
    max_working_set: usize,
    active_processes: u32,
    affinity: usize,
    priority: u32,
    scheduling: u32,
}

#[repr(C)]
#[derive(Default)]
struct ExtendedLimits {
    basic: BasicLimits,
    io_counters: [u64; 6],
    memory_limits_and_peaks: [usize; 4],
}

#[repr(C)]
#[derive(Default)]
struct BasicAccountingInfo {
    total_user_time: i64,
    total_kernel_time: i64,
    this_period_total_user_time: i64,
    this_period_total_kernel_time: i64,
    total_page_fault_count: u32,
    total_processes: u32,
    active_processes: u32,
    total_terminated_processes: u32,
}

#[repr(C)]
struct ProcessIdListHeader {
    assigned: u32,
    in_list: u32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateJobObjectW(attributes: RawHandle, name: *const u16) -> RawHandle;
    fn SetInformationJobObject(
        job: RawHandle,
        class: i32,
        info: *const ExtendedLimits,
        len: u32,
    ) -> i32;
    fn QueryInformationJobObject(
        job: RawHandle,
        class: i32,
        info: RawHandle,
        len: u32,
        return_len: *mut u32,
    ) -> i32;
    fn AssignProcessToJobObject(job: RawHandle, process: RawHandle) -> i32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> RawHandle;
    fn IsProcessInJob(process: RawHandle, job: RawHandle, member: *mut i32) -> i32;
    fn TerminateJobObject(job: RawHandle, code: u32) -> i32;
    fn TerminateProcess(process: RawHandle, code: u32) -> i32;
    fn GetExitCodeProcess(process: RawHandle, exit_code: *mut u32) -> i32;
    fn WaitForSingleObject(handle: RawHandle, milliseconds: u32) -> u32;
    fn ResumeThread(thread: RawHandle) -> u32;
}

fn new_job(kill_on_parent_death: bool) -> io::Result<OwnedHandle> {
    // SAFETY: null security attributes and name create a private non-inheritable job.
    let raw = unsafe { CreateJobObjectW(null_mut(), null()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the fresh job handle transfers to one owner which calls CloseHandle on drop.
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    if kill_on_parent_death {
        let mut limits = ExtendedLimits::default();
        limits.basic.flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: the class matches the repr(C) buffer and its exact byte length.
        if unsafe {
            SetInformationJobObject(
                raw,
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                &limits,
                size_of::<ExtendedLimits>() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(job)
}

#[derive(Debug)]
struct PendingWait {
    join: tokio::task::JoinHandle<io::Result<ExitStatus>>,
    done: Arc<(Mutex<Option<Option<ExitStatus>>>, Condvar)>,
}

impl PendingWait {
    fn wait_until(&self, deadline: Instant) -> io::Result<Option<ExitStatus>> {
        let (lock, cv) = &*self.done;
        let mut guard = lock.lock();
        while guard.is_none() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() || cv.wait_for(&mut guard, remaining).timed_out() {
                if guard.is_some() {
                    break;
                }
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "timed out waiting for cancelled process wait task to drain",
                ));
            }
        }
        Ok(guard.flatten())
    }
}

#[derive(Debug)]
pub(super) struct Process {
    job: Option<OwnedHandle>,
    process: Arc<OwnedHandle>,
    waiting: Option<PendingWait>,
    status: Option<ExitStatus>,
    pub(super) stdin: Option<ChildStdin>,
    pub(super) stdout: Option<ChildStdout>,
    pub(super) stderr: Option<ChildStderr>,
}

pub(super) fn spawn(
    command: Command,
    writers: Vec<File>,
    kill_on_parent_death: bool,
    hide: bool,
    env_clear: bool,
    pipe_stdio: bool,
) -> Result<(u32, Process), ProcessGuardError> {
    let job = new_job(kill_on_parent_death)?;
    let mut child = win_spawn::spawn_suspended(&command, writers, hide, env_clear, pipe_stdio)?;
    let mut attach = || -> io::Result<_> {
        // SAFETY: the job and the suspended process remain owned for the entire call.
        if unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.process.as_raw_handle()) }
            == 0
        {
            return Err(io::Error::last_os_error());
        }
        let stdin = child.stdin.take().map(ChildStdin::from_std).transpose()?;
        let stdout = child.stdout.take().map(ChildStdout::from_std).transpose()?;
        let stderr = child.stderr.take().map(ChildStderr::from_std).transpose()?;
        // SAFETY: Child owns the primary thread handle until we return from ResumeThread.
        if unsafe { ResumeThread(child.main_thread.as_raw_handle()) } == u32::MAX {
            return Err(io::Error::last_os_error());
        }
        Ok((stdin, stdout, stderr))
    };
    let (stdin, stdout, stderr) = attach().map_err(|error| {
        // SAFETY: handles are valid and owned until this error path returns.
        unsafe {
            let _ = TerminateJobObject(job.as_raw_handle(), 1);
            let _ = TerminateProcess(child.process.as_raw_handle(), 1);
            let _ = WaitForSingleObject(child.process.as_raw_handle(), 2_000);
        }
        ProcessGuardError::AttachFailed {
            reason: error.to_string(),
        }
    })?;
    drop(child.main_thread);
    Ok((
        child.pid,
        Process {
            job: Some(job),
            process: Arc::new(child.process),
            waiting: None,
            status: None,
            stdin,
            stdout,
            stderr,
        },
    ))
}

impl Process {
    pub(super) fn kill_tree(&mut self) -> io::Result<()> {
        if let Some(job) = self.job.take() {
            // SAFETY: the unique job handle stays open through termination, then closes via RAII.
            if unsafe { TerminateJobObject(job.as_raw_handle(), 1) } == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    pub(super) fn kill_tree_and_wait(&mut self, timeout: Duration) -> io::Result<()> {
        let deadline = Instant::now() + timeout;
        // Terminate first to freeze spawning of new descendants before snapshotting members.
        if let Some(ref job_handle) = self.job {
            // SAFETY: job_handle stays open until every active job process drains or timeout fires.
            if unsafe { TerminateJobObject(job_handle.as_raw_handle(), 1) } == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        if self.status.is_none() {
            let wait_ms = remaining_ms(deadline);
            // SAFETY: self.process owns the valid Win32 process handle throughout the wait call.
            match unsafe { WaitForSingleObject(self.process.as_raw_handle(), wait_ms) } {
                WAIT_OBJECT_0 => {
                    self.status = Some(exit_status_from_handle(self.process.as_raw_handle())?);
                }
                WAIT_TIMEOUT => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "timed out waiting for primary child process to exit",
                    ));
                }
                WAIT_FAILED => return Err(io::Error::last_os_error()),
                other => {
                    return Err(io::Error::other(format!(
                        "unexpected WaitForSingleObject status: {other}"
                    )));
                }
            }
        }
        if let Some(pending) = self.waiting.take() {
            match pending.wait_until(deadline) {
                Ok(Some(status)) => {
                    if self.status.is_none() {
                        self.status = Some(status);
                    }
                }
                Ok(None) => {}
                Err(err) => {
                    self.waiting = Some(pending);
                    return Err(err);
                }
            }
        }
        if let Some(ref job_handle) = self.job {
            drain_job_and_members(job_handle.as_raw_handle(), deadline, timeout)?;
        }
        self.job.take();
        Ok(())
    }

    pub(super) async fn wait(&mut self) -> io::Result<ExitStatus> {
        if let Some(status) = self.status {
            return Ok(status);
        }
        if self.waiting.is_none() {
            let handle = Arc::clone(&self.process);
            let done = Arc::new((Mutex::new(None), Condvar::new()));
            let signal = Arc::clone(&done);
            let join = tokio::task::spawn_blocking(move || {
                let res = wait_process_handle(&handle);
                // Drop cloned handle before waking kill_tree_and_wait so zero handles linger.
                drop(handle);
                let mut guard = signal.0.lock();
                *guard = Some(res.as_ref().ok().copied());
                signal.1.notify_all();
                res
            });
            self.waiting = Some(PendingWait { join, done });
        }
        // Keep the join handle here so cancelling a wait never loses the exit status.
        let wait = self
            .waiting
            .as_mut()
            .ok_or_else(|| io::Error::other("process wait failed"))?;
        let result = (&mut wait.join).await;
        self.waiting = None;
        let status = result.map_err(io::Error::other)??;
        self.status = Some(status);
        Ok(status)
    }
}

fn exit_status_from_handle(handle: RawHandle) -> io::Result<ExitStatus> {
    let mut code = 0u32;
    // SAFETY: handle is a valid live process handle and code is writable.
    if unsafe { GetExitCodeProcess(handle, &mut code) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(ExitStatus::from_raw(code))
}

fn wait_process_handle(handle: &OwnedHandle) -> io::Result<ExitStatus> {
    // SAFETY: OwnedHandle keeps the process handle open for the entire wait.
    match unsafe { WaitForSingleObject(handle.as_raw_handle(), INFINITE) } {
        WAIT_OBJECT_0 => exit_status_from_handle(handle.as_raw_handle()),
        WAIT_FAILED => Err(io::Error::last_os_error()),
        other => Err(io::Error::other(format!(
            "unexpected WaitForSingleObject status: {other}"
        ))),
    }
}

fn parse_job_pid_list(ids: &[usize]) -> &[usize] {
    let header = 8 / size_of::<usize>();
    if ids.len() < header {
        return &[];
    }
    // SAFETY: `ids` has at least 8 bytes and pointer alignment >= align_of::<ProcessIdListHeader>().
    let count = unsafe { (*ids.as_ptr().cast::<ProcessIdListHeader>()).in_list as usize };
    let available = ids.len() - header;
    let len = count.min(available);
    &ids[header..header + len]
}

fn snapshot_members(job: RawHandle) -> io::Result<Vec<OwnedHandle>> {
    const PROCESS_ID_LIST: i32 = 3;
    const SYNCHRONIZE_QUERY: u32 = 0x0010_1000;
    let mut ids = vec![0usize; 64];
    loop {
        let bytes = u32::try_from(size_of_val(ids.as_slice())).map_err(io::Error::other)?;
        // SAFETY: the buffer is pointer-aligned and includes the two DWORD counts.
        if unsafe {
            QueryInformationJobObject(
                job,
                PROCESS_ID_LIST,
                ids.as_mut_ptr().cast(),
                bytes,
                null_mut(),
            )
        } != 0
        {
            break;
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(234) {
            return Err(error);
        }
        ids.fill(0);
        ids.resize(ids.len() * 2, 0);
    }
    let mut handles = Vec::new();
    for &pid in parse_job_pid_list(&ids) {
        if pid == 0 {
            continue;
        }
        // SAFETY: the PID comes from the job snapshot; a process may already have exited.
        let raw = unsafe { OpenProcess(SYNCHRONIZE_QUERY, 0, pid as u32) };
        if raw.is_null() {
            continue;
        }
        // SAFETY: OpenProcess returns a new handle owned by this scope.
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut member = 0;
        // SAFETY: both handles are live; recheck membership in case Windows reused the PID.
        if unsafe { IsProcessInJob(raw, job, &mut member) } != 0 && member != 0 {
            handles.push(handle);
        }
    }
    Ok(handles)
}

fn remaining_ms(deadline: Instant) -> u32 {
    deadline
        .saturating_duration_since(Instant::now())
        .as_millis()
        .min(u32::MAX as u128) as u32
}

fn query_active_processes(job_handle: RawHandle) -> io::Result<u32> {
    let mut info = BasicAccountingInfo::default();
    // SAFETY: job_handle is owned by caller and info matches JobObjectBasicAccountingInformation.
    if unsafe {
        QueryInformationJobObject(
            job_handle,
            JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION,
            (&raw mut info).cast(),
            size_of::<BasicAccountingInfo>() as u32,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(info.active_processes)
}

fn wait_member_handles(members: Vec<OwnedHandle>, deadline: Instant) -> io::Result<()> {
    for member in members {
        // SAFETY: the snapshot owns this process handle throughout the wait.
        match unsafe { WaitForSingleObject(member.as_raw_handle(), remaining_ms(deadline)) } {
            WAIT_OBJECT_0 => {}
            WAIT_TIMEOUT => return Err(io::ErrorKind::TimedOut.into()),
            _ => return Err(io::Error::last_os_error()),
        }
    }
    Ok(())
}

fn drain_job_and_members(
    job_handle: RawHandle,
    deadline: Instant,
    timeout: Duration,
) -> io::Result<()> {
    loop {
        let members = snapshot_members(job_handle)?;
        if !members.is_empty() {
            // Re-terminate in case a descendant joined concurrently with the previous call.
            // SAFETY: job_handle remains open for the entire drain loop.
            let _ = unsafe { TerminateJobObject(job_handle, 1) };
            wait_member_handles(members, deadline)?;
            continue;
        }
        let active = query_active_processes(job_handle)?;
        if active == 0 {
            // Job accounting can reach zero before the last process object becomes signalled.
            let tail = snapshot_members(job_handle)?;
            if tail.is_empty() {
                return Ok(());
            }
            wait_member_handles(tail, deadline)?;
            continue;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "job object still has {active} active processes after {}ms",
                    timeout.as_millis()
                ),
            ));
        }
        std::thread::sleep(Duration::from_millis(5).min(remaining));
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn parse_job_pid_list_honors_exact_count_and_ignores_dirty_tail() {
        let header = 8 / size_of::<usize>();
        let mut buf = vec![0usize; header + 5];
        let hdr = ProcessIdListHeader {
            assigned: 2,
            in_list: 2,
        };
        // SAFETY: buffer has room for the 8-byte header at offset 0.
        unsafe {
            std::ptr::write(buf.as_mut_ptr().cast::<ProcessIdListHeader>(), hdr);
        }
        buf[header] = 101;
        buf[header + 1] = 202;
        buf[header + 2] = 9999; // stale PID from a previous larger snapshot
        buf[header + 3] = 8888;
        assert_eq!(parse_job_pid_list(&buf), &[101, 202]);
    }
}
