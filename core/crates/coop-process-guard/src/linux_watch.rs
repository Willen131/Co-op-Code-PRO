//! @layer L1
//! @purpose Cover descendants which do not inherit Linux PR_SET_PDEATHSIG.
//! @invariants The watcher keeps no application descriptors and exits via _exit.
//! @public-surface Internal Linux group watcher

use std::ffi::{c_long, c_void};
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::AsRawFd;

use super::{_exit, SIGKILL, kill};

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
pub(super) struct Watcher {
    pid: i32,
    control: File,
}

impl Watcher {
    pub(super) fn start(group: i32) -> io::Result<Self> {
        const SC_OPEN_MAX: i32 = 4;
        let (reader, control) = crate::pipes::open()?;
        // SAFETY: query the descriptor bound before fork for kernels without close_range.
        let max_fd = unsafe { sysconf(SC_OPEN_MAX) };
        if max_fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = reader.as_raw_fd();
        // SAFETY: the child runs only descriptor and signal syscalls and never unwinds.
        let pid = unsafe { fork() };
        match pid {
            -1 => Err(io::Error::last_os_error()),
            0 => watch(fd, group, max_fd as i32),
            _ => Ok(Self { pid, control }),
        }
    }
}

fn watch(fd: i32, group: i32, max_fd: i32) -> ! {
    const SYS_CLOSE_RANGE: c_long = 436;
    // SAFETY: this branch runs in the forked process with a private descriptor table.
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
        // SAFETY: fd 0 is the private reader and the buffer holds exactly one byte.
        let n = unsafe { read(0, (&raw mut byte).cast::<c_void>(), 1) };
        if n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        // SAFETY: EOF means the parent died without disarming this guard.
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
        let _ = self.control.write_all(&[1]);
        loop {
            // SAFETY: wait only for this guard's own watcher, ignoring its status.
            let result = unsafe { waitpid(self.pid, std::ptr::null_mut(), 0) };
            if result != -1 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                break;
            }
        }
    }
}
