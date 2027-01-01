use std::{
    ffi::OsString,
    fs::File,
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use crate::{browser, pipes};

/// Only remove a directory we created exclusively, never the caller's profile root.
pub(super) struct Profile(PathBuf);

impl Profile {
    pub(super) fn create(root: &Path, attempt: usize) -> io::Result<Self> {
        let root = std::path::absolute(root)?;
        let mut dir = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut dir, 0o700);
        dir.recursive(true).create(&root)?;
        let path = root.join(format!("run-{attempt}"));
        dir.recursive(false).create(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        // Windows may briefly retain cache file locks even after the job has drained.
        #[cfg(windows)]
        for delay in [10, 20, 40, 80, 160, 320] {
            match std::fs::remove_dir_all(&self.0) {
                Err(e) if matches!(e.raw_os_error(), Some(5 | 32 | 145)) => {
                    std::thread::sleep(std::time::Duration::from_millis(delay));
                }
                _ => return,
            }
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(windows)]
pub(super) struct BrowserProcess(crate::platform::Process);
#[cfg(unix)]
pub(super) struct BrowserProcess {
    child: std::process::Child,
    watcher: Option<crate::platform::group_watch::Watcher>,
}

pub(super) fn start(
    exe: &Path,
    profile: &Profile,
    width: u32,
    height: u32,
) -> io::Result<(BrowserProcess, File, File)> {
    let profile = &profile.0;
    let mut user_data = OsString::from("--user-data-dir=");
    user_data.push(profile);
    let mut command = browser::command(exe);
    #[cfg(windows)]
    {
        // Keep Edge's user profile independent of both its user data and TEMP.
        // Sharing these roots can make the browser close its debugging pipe on startup.
        let home = profile.join("user");
        let local = home.join("AppData/Local");
        let roaming = home.join("AppData/Roaming");
        let temp = profile.join("tmp");
        // WinINet otherwise creates a protected compatibility junction here
        // that prevents the private profile from being removed after shutdown.
        std::fs::create_dir_all(local.join("Microsoft/Windows/INetCache/Content.IE5"))?;
        std::fs::create_dir(&roaming)?;
        std::fs::create_dir(&temp)?;
        command
            .env("USERPROFILE", &home)
            .env("HOME", &home)
            .env("APPDATA", &roaming)
            .env("LOCALAPPDATA", &local);
        std::fs::File::create(profile.join("First Run"))?;
        // Avoid speculative connections to the user's preview server.
        std::fs::create_dir(profile.join("Default"))?;
        std::fs::write(
            profile.join("Default/Preferences"),
            br#"{"net":{"network_prediction_options":2}}"#,
        )?;
        for name in ["TEMP", "TMP", "TMPDIR"] {
            command.env(name, &temp);
        }
    }
    command
        .current_dir(profile)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(
            if cfg!(unix) && std::env::var_os("COOP_TEST_PREVIEW_RUNTIME").is_some() {
                Stdio::inherit()
            } else {
                Stdio::null()
            },
        )
        .args([
            "--headless=new",
            "--remote-debugging-pipe",
            "--no-startup-window",
            "--enable-automation",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-background-networking",
            "--disable-component-update",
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
    let (_, process) = crate::platform::spawn(command, vec![read, write], true, true, true, false)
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
    #[cfg(target_os = "linux")]
    crate::platform::bind_parent(&mut command);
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
    // Own the process before starting the watcher so a monitor launch error
    // also terminates and reaps the browser.
    let mut process = BrowserProcess {
        child: command.spawn()?,
        watcher: None,
    };
    process.watcher = Some(crate::platform::group_watch::Watcher::start(
        process.child.id() as i32,
    )?);
    Ok(process)
}

#[cfg(unix)]
impl Drop for BrowserProcess {
    fn drop(&mut self) {
        // Keep the leader unreaped until the watcher has disarmed. Its PID
        // cannot be reused while either owner can still signal the group.
        let _ = crate::platform::signal_group(self.child.id() as i32, 9);
        self.watcher.take();
        let _ = self.child.wait();
    }
}

#[cfg(all(test, unix))]
#[test]
fn abrupt_exit_closes_the_entire_browser_group() -> Result<(), Box<dyn std::error::Error>> {
    use std::io::Read;
    use std::sync::mpsc;
    use std::time::Duration;

    const HELPER: &str = "COOP_TEST_BROWSER_PARENT";
    if std::env::var(HELPER).as_deref() == Ok("1") {
        let (read, _writer) = pipes::open()?;
        let (mut result, write) = pipes::open()?;
        let mut command = Command::new("/bin/sh");
        // Both the leader and its descendant keep inherited stdout open.
        command.args(["-c", "sleep 20 & printf ready >&4; wait"]);
        let _browser = spawn(command, read, write)?;
        let mut ready = [0; 5];
        result.read_exact(&mut ready)?;
        assert_eq!(&ready, b"ready");
        println!("browser group established");
        std::process::exit(0);
    }
    let mut parent = Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "browser_pipe::process::abrupt_exit_closes_the_entire_browser_group",
            "--nocapture",
        ])
        .env(HELPER, "1")
        .stdout(Stdio::piped())
        .spawn()?;
    let mut stdout = parent.stdout.take().ok_or("missing helper stdout")?;
    let (sender, receiver) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut result = String::new();
        let _ = sender.send(stdout.read_to_string(&mut result).map(|_| result));
    });
    assert!(parent.wait()?.success());
    let out = receiver.recv_timeout(Duration::from_secs(5))??;
    reader.join().map_err(|_| "pipe read failed")?;
    assert!(out.contains("browser group established"));
    Ok(())
}
