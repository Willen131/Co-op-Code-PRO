use std::{
    ffi::OsString,
    fs::File,
    io,
    path::Path,
    process::{Command, Stdio},
};

use crate::{browser, pipes};

#[cfg(windows)]
pub(super) struct BrowserProcess(crate::platform::Process);
#[cfg(unix)]
pub(super) struct BrowserProcess(std::process::Child);

pub(super) fn start(
    profile: &Path,
    width: u32,
    height: u32,
) -> io::Result<(BrowserProcess, File, File)> {
    let exe = browser::executable().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "Preview needs Microsoft Edge, Google Chrome or Chromium.",
        )
    })?;
    let profile = std::path::absolute(profile)?;
    let mut dir = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut dir, 0o700);
    dir.recursive(true).create(&profile)?;
    let mut user_data = OsString::from("--user-data-dir=");
    user_data.push(&profile);
    let mut command = browser::command(&exe);
    command
        .current_dir(&profile)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .args([
            "--headless=new",
            "--remote-debugging-pipe",
            "--no-startup-window",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-background-networking",
            "--disable-features=MediaRouter,DialMediaRouteProvider,CastMediaRouteProvider",
            "--disable-extensions",
            "--disable-sync",
        ])
        .arg(user_data)
        .arg(format!("--window-size={width},{height}"));

    let (child_read, writer) = pipes::open()?;
    let (reader, child_write) = pipes::open()?;
    let process = spawn(command, child_read, child_write)?;
    Ok((process, reader, writer))
}

#[cfg(windows)]
fn spawn(mut command: Command, read: File, write: File) -> io::Result<BrowserProcess> {
    command.arg(format!(
        "--remote-debugging-io-pipes={},{}",
        pipes::raw(&read),
        pipes::raw(&write)
    ));
    // Null standard streams keep the suspended job launch independent of a Tokio runtime.
    let (_, process) =
        crate::platform::spawn(command, vec![read, write], true, true, true, false)
            .map_err(io::Error::other)?;
    Ok(BrowserProcess(process))
}

#[cfg(windows)]
impl Drop for BrowserProcess {
    fn drop(&mut self) {
        let _ = self.0.kill_tree_and_wait(std::time::Duration::from_secs(2));
    }
}

#[cfg(unix)]
fn spawn(mut command: Command, read: File, write: File) -> io::Result<BrowserProcess> {
    use std::os::{fd::AsRawFd, unix::process::CommandExt};
    unsafe extern "C" {
        fn fcntl(fd: i32, cmd: i32, ...) -> i32;
        fn dup2(old: i32, new: i32) -> i32;
        fn close(fd: i32) -> i32;
    }
    command.process_group(0);
    // SAFETY: only async-signal-safe operations run after fork. Either source may occupy 3 or 4.
    unsafe {
        command.pre_exec(move || {
            const F_DUPFD: i32 = 0;
            let input = fcntl(read.as_raw_fd(), F_DUPFD, 5);
            let output = fcntl(write.as_raw_fd(), F_DUPFD, 5);
            if input == -1 || output == -1 || dup2(input, 3) == -1 || dup2(output, 4) == -1 {
                return Err(io::Error::last_os_error());
            }
            close(input);
            close(output);
            Ok(())
        });
    }
    command.spawn().map(BrowserProcess)
}

#[cfg(unix)]
impl Drop for BrowserProcess {
    fn drop(&mut self) {
        unsafe extern "C" {
            fn kill(pid: i32, signal: i32) -> i32;
        }
        // SAFETY: the unreaped child is the leader of the dedicated process group.
        unsafe { kill(-(self.0.id() as i32), 9) };
        let _ = self.0.wait();
    }
}
