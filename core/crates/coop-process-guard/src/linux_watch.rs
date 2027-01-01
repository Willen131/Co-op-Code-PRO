//! Watch a private Unix process group through a pipe owned by its parent.
//! Uses posix_spawn execve (/bin/sh) so O_CLOEXEC descriptors never leak across fork; distroless fallback caps fd sweep.

#[cfg(target_os = "linux")]
use std::ffi::{c_long, c_void};
#[cfg(target_os = "linux")]
use std::fs::File;
use std::io::{self, Write};
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdin, Command, Stdio};

#[cfg(target_os = "linux")]
use super::{_exit, SIGKILL, kill};

#[cfg(target_os = "linux")]
unsafe extern "C" {
    fn fork() -> i32;
    fn dup2(old: i32, new: i32) -> i32;
    fn syscall(number: c_long, ...) -> c_long;
    fn close(fd: i32) -> i32;
    fn sysconf(name: i32) -> c_long;
    fn read(fd: i32, buf: *mut c_void, count: usize) -> isize;
    fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
}

#[derive(Debug)]
pub(crate) enum Watcher {
    Exec {
        child: Child,
        control: Option<ChildStdin>,
    },
    #[cfg(target_os = "linux")]
    Fork { pid: i32, control: File },
}

impl Watcher {
    pub(crate) fn start(group: i32) -> io::Result<Self> {
        if group < super::MIN_MANAGED_PGID {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid watcher process group",
            ));
        }
        let mut cmd = Command::new("/bin/sh");
        cmd.process_group(0)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .args([
                "-c",
                "IFS= read -r _ || kill -9 -$1 2>/dev/null || true",
                "sh",
                &group.to_string(),
            ]);
        match cmd.spawn() {
            Ok(mut child) => {
                let control = child.stdin.take();
                Ok(Self::Exec { child, control })
            }
            #[cfg(target_os = "linux")]
            Err(err) if err.kind() == io::ErrorKind::NotFound => Self::start_fork_fallback(group),
            Err(err) => Err(err),
        }
    }

    #[cfg(target_os = "linux")]
    fn start_fork_fallback(group: i32) -> io::Result<Self> {
        const SC_OPEN_MAX: i32 = 4;
        let (reader, control) = crate::pipes::open()?;
        // SAFETY: query descriptor bound before fork; cap fallback sweep for container rlimits.
        let raw_max = unsafe { sysconf(SC_OPEN_MAX) };
        let max_fd = if raw_max <= 0 {
            4096
        } else {
            raw_max.min(65_536) as i32
        };
        let fd = reader.as_raw_fd();
        // SAFETY: fallback child only runs async-signal-safe descriptor/signal syscalls and _exit.
        let pid = unsafe { fork() };
        match pid {
            -1 => Err(io::Error::last_os_error()),
            0 => watch_fallback(fd, group, max_fd),
            _ => Ok(Self::Fork { pid, control }),
        }
    }
}

#[cfg(target_os = "linux")]
fn watch_fallback(fd: i32, group: i32, max_fd: i32) -> ! {
    const SYS_CLOSE_RANGE: c_long = 436;
    // SAFETY: runs in forked child with private descriptor table before blocking on pipe EOF.
    unsafe {
        if dup2(fd, 0) == -1 {
            kill(-group, SIGKILL);
            _exit(1);
        }
        if syscall(SYS_CLOSE_RANGE, 1u32, u32::MAX, 0u32) == -1 {
            for other in 1..max_fd {
                close(other);
            }
        }
    }
    let mut byte: u8 = 0;
    loop {
        // SAFETY: fd 0 is the private pipe reader and buffer holds 1 byte.
        let n = unsafe { read(0, (&raw mut byte).cast::<c_void>(), 1) };
        if n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        // SAFETY: EOF means parent exited abruptly without disarming this watcher.
        unsafe {
            if n != 1 {
                kill(-group, SIGKILL);
            }
            _exit(0);
        }
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        match self {
            Self::Exec { child, control } => {
                if let Some(mut stdin) = control.take() {
                    let _ = stdin.write_all(b"ok\n");
                }
                let _ = child.wait();
            }
            #[cfg(target_os = "linux")]
            Self::Fork { pid, control } => {
                let _ = control.write_all(&[1]);
                loop {
                    // SAFETY: waits only for this watcher's dedicated child PID.
                    let res = unsafe { waitpid(*pid, std::ptr::null_mut(), 0) };
                    if res != -1 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted
                    {
                        break;
                    }
                }
            }
        }
    }
}
