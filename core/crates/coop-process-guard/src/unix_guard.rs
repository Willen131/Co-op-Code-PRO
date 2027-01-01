//! Bind Linux children to their parent and terminate a dedicated Unix group.
//! Only async-signal-safe operations run between fork and exec.

use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitStatus};
use std::time::{Duration, Instant};

use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout};

use crate::ProcessGuardError;

#[path = "linux_watch.rs"]
pub(super) mod group_watch;

const SIGKILL: i32 = 9;
const SIGTERM: i32 = 15;
const F_SETFD: i32 = 2;
const ESRCH: i32 = 3;
const MIN_MANAGED_PGID: i32 = 2;
pub(super) const DEFAULT_GRACE_PERIOD: Duration = Duration::from_secs(3);
const POLL_INTERVAL: Duration = Duration::from_millis(5);
const POST_KILL_DRAIN_DEFAULT: Duration = Duration::from_millis(250);

unsafe extern "C" {
    fn setpgid(pid: i32, pgid: i32) -> i32;
    fn kill(pid: i32, signal: i32) -> i32;
    fn fcntl(fd: i32, cmd: i32, ...) -> i32;
    #[cfg(target_os = "linux")]
    fn prctl(option: i32, ...) -> i32;
    #[cfg(target_os = "linux")]
    fn getppid() -> i32;
    #[cfg(target_os = "linux")]
    fn _exit(status: i32) -> !;
}

#[derive(Debug)]
pub(super) struct Process {
    group: Option<i32>,
    child: Child,
    #[cfg(target_os = "linux")]
    watcher: Option<group_watch::Watcher>,
    pub(super) stdin: Option<ChildStdin>,
    pub(super) stdout: Option<ChildStdout>,
    pub(super) stderr: Option<ChildStderr>,
}

#[cfg(target_os = "linux")]
pub(super) fn bind_parent(command: &mut Command) {
    const PR_SET_PDEATHSIG: i32 = 1;
    let expected_ppid = std::process::id() as i32;
    // SAFETY: only async-signal-safe syscalls run in the forked child.
    unsafe {
        command.pre_exec(move || {
            if prctl(PR_SET_PDEATHSIG, SIGKILL as usize, 0usize, 0usize, 0usize) != 0 {
                return Err(io::Error::last_os_error());
            }
            if getppid() != expected_ppid {
                _exit(1);
            }
            Ok(())
        });
    }
}

pub(super) fn spawn(
    mut command: Command,
    writers: Vec<File>,
    _kill_on_parent_death: bool,
    _hide: bool,
    _env_clear: bool,
    _pipe_stdio: bool,
) -> Result<(u32, Process), ProcessGuardError> {
    #[cfg(target_os = "linux")]
    if _kill_on_parent_death {
        bind_parent(&mut command);
    }
    // SAFETY: all inputs are captured before fork and the closure only performs syscalls.
    unsafe {
        command.pre_exec(move || {
            if setpgid(0, 0) != 0 {
                return Err(io::Error::last_os_error());
            }
            for file in &writers {
                if fcntl(file.as_raw_fd(), F_SETFD, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    let mut child = tokio::process::Command::from(command)
        .kill_on_drop(true)
        .spawn()?;
    let pid = child
        .id()
        .ok_or_else(|| io::Error::other("missing process ID"))?;
    let group = i32::try_from(pid)
        .ok()
        .filter(|&pgid| pgid >= MIN_MANAGED_PGID)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid managed process group ID {pid}"),
            )
        })?;
    let process = Process {
        group: Some(group),
        stdin: child.stdin.take(),
        stdout: child.stdout.take(),
        stderr: child.stderr.take(),
        child,
        #[cfg(target_os = "linux")]
        watcher: None,
    };
    #[cfg(target_os = "linux")]
    let mut process = process;
    #[cfg(target_os = "linux")]
    if _kill_on_parent_death {
        match group_watch::Watcher::start(group) {
            Ok(watcher) => process.watcher = Some(watcher),
            Err(error) => {
                let _ = process.kill_tree();
                return Err(error.into());
            }
        }
    }
    Ok((pid, process))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TerminationOutcome {
    AlreadyExited,
    Graceful,
    ForceKilled,
}

pub(super) fn signal_group(group: i32, signal: i32) -> io::Result<bool> {
    if group < MIN_MANAGED_PGID {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("refusing to signal unmanaged process group {group}"),
        ));
    }
    // SAFETY: group >= 2 targets only the dedicated child PGID (never 0, -1, or i32::MIN).
    if unsafe { kill(-group, signal) } == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(ESRCH) {
        Ok(false)
    } else {
        Err(error)
    }
}

/// Sends SIGTERM to `-group`, polls liveness at short intervals up to `grace` while reaping the
/// leader to prevent zombie false-positives, and escalates to SIGKILL if any member stays alive.
pub(super) fn terminate_group_with_grace<F>(
    group: i32,
    grace: Duration,
    mut reap_leader: F,
) -> io::Result<TerminationOutcome>
where
    F: FnMut() -> io::Result<bool>,
{
    if group < MIN_MANAGED_PGID {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("refusing to terminate unmanaged process group {group}"),
        ));
    }
    reap_leader()?;
    if !signal_group(group, SIGTERM)? {
        return Ok(TerminationOutcome::AlreadyExited);
    }
    if wait_for_group_exit(group, grace, &mut reap_leader)? || !signal_group(group, SIGKILL)? {
        return Ok(TerminationOutcome::Graceful);
    }
    Ok(TerminationOutcome::ForceKilled)
}

fn wait_for_group_exit(
    group: i32,
    timeout: Duration,
    mut reap_leader: impl FnMut() -> io::Result<bool>,
) -> io::Result<bool> {
    let start = Instant::now();
    loop {
        // Reap the leader first. A zombie also responds to signal zero.
        if reap_leader()? && !signal_group(group, 0)? {
            return Ok(true);
        }
        let remaining = timeout.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            return Ok(false);
        }
        std::thread::sleep(POLL_INTERVAL.min(remaining));
    }
}

impl Process {
    fn reap_child(&mut self) -> io::Result<bool> {
        Ok(self.child.id().is_none() || self.child.try_wait()?.is_some())
    }

    pub(super) fn kill_tree(&mut self) -> io::Result<()> {
        let _ = self.kill_tree_with_grace(DEFAULT_GRACE_PERIOD)?;
        Ok(())
    }

    pub(super) fn kill_tree_with_grace(
        &mut self,
        grace: Duration,
    ) -> io::Result<TerminationOutcome> {
        self.terminate(grace, None)
    }

    pub(super) fn kill_tree_and_wait(&mut self, timeout: Duration) -> io::Result<()> {
        self.kill_tree_and_wait_with_grace(DEFAULT_GRACE_PERIOD, timeout)?;
        Ok(())
    }

    pub(super) fn kill_tree_and_wait_with_grace(
        &mut self,
        grace: Duration,
        timeout: Duration,
    ) -> io::Result<TerminationOutcome> {
        let reserve = (timeout / 4).min(POST_KILL_DRAIN_DEFAULT);
        self.terminate(grace.min(timeout.saturating_sub(reserve)), Some(timeout))
    }

    fn terminate(
        &mut self,
        grace: Duration,
        timeout: Option<Duration>,
    ) -> io::Result<TerminationOutcome> {
        let Some(group) = self.group else {
            return Ok(TerminationOutcome::AlreadyExited);
        };
        let start = Instant::now();
        let outcome = terminate_group_with_grace(group, grace, || self.reap_child())?;
        if outcome == TerminationOutcome::ForceKilled {
            let remaining = timeout.map_or(POST_KILL_DRAIN_DEFAULT, |limit| {
                limit.saturating_sub(start.elapsed())
            });
            if !wait_for_group_exit(group, remaining, || self.reap_child())? && timeout.is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("process group {group} did not drain before the deadline"),
                ));
            }
        }
        self.group = None;
        #[cfg(target_os = "linux")]
        self.watcher.take();
        Ok(outcome)
    }

    pub(super) async fn wait(&mut self) -> io::Result<ExitStatus> {
        let status = self.child.wait().await?;
        if let Some(group) = self.group {
            if signal_group(group, SIGTERM)? {
                let start = Instant::now();
                while signal_group(group, 0)? {
                    let remaining = DEFAULT_GRACE_PERIOD.saturating_sub(start.elapsed());
                    if remaining.is_zero() {
                        signal_group(group, SIGKILL)?;
                        break;
                    }
                    tokio::time::sleep(remaining.min(POLL_INTERVAL)).await;
                }
            }
            self.group = None;
            #[cfg(target_os = "linux")]
            self.watcher.take();
        }
        Ok(status)
    }
}
