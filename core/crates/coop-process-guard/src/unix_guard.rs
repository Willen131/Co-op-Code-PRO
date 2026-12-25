//! @layer L1
//! @purpose Bind Linux children to their parent and terminate a dedicated Unix group.
//! @invariants Only async-signal-safe operations run between fork and exec.
//! @public-surface Internal Unix process backend

use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitStatus};
use std::time::{Duration, Instant};

use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout};

use crate::ProcessGuardError;

#[cfg(target_os = "linux")]
#[path = "linux_watch.rs"]
mod linux_watch;

const SIGTERM: i32 = 15;
const SIGKILL: i32 = 9;
const F_SETFD: i32 = 2;
const ESRCH: i32 = 3;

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
    watcher: Option<linux_watch::Watcher>,
    pub(super) stdin: Option<ChildStdin>,
    pub(super) stdout: Option<ChildStdout>,
    pub(super) stderr: Option<ChildStderr>,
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
    let expected_ppid = std::process::id() as i32;
    // SAFETY: all inputs are captured before fork and the closure only performs syscalls.
    unsafe {
        command.pre_exec(move || {
            if setpgid(0, 0) != 0 {
                return Err(io::Error::last_os_error());
            }
            #[cfg(target_os = "linux")]
            if _kill_on_parent_death {
                const PR_SET_PDEATHSIG: i32 = 1;
                if prctl(PR_SET_PDEATHSIG, SIGKILL as usize, 0usize, 0usize, 0usize) != 0 {
                    return Err(io::Error::last_os_error());
                }
                if getppid() != expected_ppid {
                    _exit(1);
                }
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
    let mut process = Process {
        group: Some(pid as i32),
        stdin: child.stdin.take(),
        stdout: child.stdout.take(),
        stderr: child.stderr.take(),
        child,
        #[cfg(target_os = "linux")]
        watcher: None,
    };
    #[cfg(target_os = "linux")]
    if _kill_on_parent_death {
        match linux_watch::Watcher::start(pid as i32) {
            Ok(watcher) => process.watcher = Some(watcher),
            Err(error) => {
                let _ = process.kill_tree();
                return Err(error.into());
            }
        }
    }
    Ok((pid, process))
}

fn signal_group(group: i32, signal: i32) -> io::Result<bool> {
    // SAFETY: group is a positive PID returned by spawn, never the caller's own group.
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

impl Process {
    pub(super) fn kill_tree(&mut self) -> io::Result<()> {
        if let Some(group) = self.group {
            if signal_group(group, SIGTERM)? {
                std::thread::sleep(Duration::from_millis(50));
                signal_group(group, SIGKILL)?;
            }
            self.group = None;
            #[cfg(target_os = "linux")]
            self.watcher.take();
            self.child.try_wait()?;
        }
        Ok(())
    }

    pub(super) fn kill_tree_and_wait(&mut self, timeout: Duration) -> io::Result<()> {
        let deadline = Instant::now() + timeout;
        if let Some(group) = self.group {
            let grace_deadline = Instant::now() + timeout.min(Duration::from_millis(200));
            if signal_group(group, SIGTERM)? {
                while Instant::now() < grace_deadline {
                    let _ = self.child.try_wait()?;
                    if !signal_group(group, 0)? {
                        break;
                    }
                    let rem = grace_deadline.saturating_duration_since(Instant::now());
                    std::thread::sleep(Duration::from_millis(10).min(rem));
                }
                if signal_group(group, 0)? {
                    let _ = signal_group(group, SIGKILL)?;
                }
            }
            loop {
                let reaped = self.child.id().is_none() || self.child.try_wait()?.is_some();
                let group_gone = !signal_group(group, 0)?;
                if reaped && group_gone {
                    break;
                }
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!("process group {group} did not drain within {}ms", timeout.as_millis()),
                    ));
                }
                std::thread::sleep(Duration::from_millis(5).min(rem));
            }
            self.group = None;
            #[cfg(target_os = "linux")]
            self.watcher.take();
        } else {
            let _ = self.child.try_wait()?;
        }
        Ok(())
    }

    pub(super) async fn wait(&mut self) -> io::Result<ExitStatus> {
        let status = self.child.wait().await?;
        // Do not retain a recyclable process group ID after reaping the leader.
        self.kill_tree()?;
        Ok(status)
    }
}
