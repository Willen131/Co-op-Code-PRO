//! Exercise guarded child I/O and termination with a real subprocess.
//! Helper subprocesses run only the selected fixture.

use std::io::{Read, Write};

use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn error_enum_formats_its_message() {
    let error = ProcessGuardError::AttachFailed {
        reason: String::from("job object unavailable"),
    };
    assert_eq!(
        error.to_string(),
        "guard attach failed: job object unavailable"
    );
    assert!(format!("{error:?}").contains("AttachFailed"));
}

#[test]
fn pipe_child() -> TestResult {
    if std::env::var_os("COOP_PROCESS_GUARD_FIXTURE").is_none() {
        return Ok(());
    }
    let raw = std::env::var("COOP_PIPE_0")?.parse::<u64>()?;
    #[cfg(windows)]
    // SAFETY: the fixture receives the unique inherited pipe write handle.
    let mut output =
        unsafe { <File as std::os::windows::io::FromRawHandle>::from_raw_handle(raw as _) };
    #[cfg(unix)]
    // SAFETY: the fixture receives the unique inherited pipe write descriptor.
    let mut output = unsafe { <File as std::os::fd::FromRawFd>::from_raw_fd(raw as _) };
    output.write_all(b"ready")?;
    drop(output);
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    println!("out:{input}");
    eprintln!("err:{input}");
    Ok(())
}

fn fixture() -> Result<GuardedChild, Box<dyn std::error::Error>> {
    Ok(GuardedChild::spawn(SpawnSpec {
        program: std::env::current_exe()?,
        args: ["--exact", "tests::pipe_child", "--nocapture"]
            .map(OsString::from)
            .to_vec(),
        cwd: None,
        env_clear: false,
        envs: vec![("COOP_PROCESS_GUARD_FIXTURE".into(), "1".into())],
        kill_on_parent_death: true,
        hide_window: true,
        extra_pipes: 1,
    })?)
}

#[tokio::test]
async fn transfers_only_the_child_writer_and_preserves_status() -> TestResult {
    let mut child = fixture()?;
    let mut pipe = child.take_extra_pipe(0).ok_or("missing pipe")?;
    assert!(child.take_extra_pipe(0).is_none());
    let mut ready = String::new();
    pipe.read_to_string(&mut ready)?;
    assert_eq!(ready, "ready");
    let mut stdin = child.take_stdin().ok_or("missing stdin")?;
    stdin.write_all(b"payload").await?;
    stdin.shutdown().await?;
    drop(stdin);
    let mut out = String::new();
    let mut err = String::new();
    child
        .take_stdout()
        .ok_or("missing stdout")?
        .read_to_string(&mut out)
        .await?;
    child
        .take_stderr()
        .ok_or("missing stderr")?
        .read_to_string(&mut err)
        .await?;
    let status = child.wait().await?;
    assert!(status.success(), "{out} {err}");
    assert!(out.contains("out:payload"));
    assert!(err.contains("err:payload"));
    assert_eq!(child.wait().await?, status);
    Ok(())
}

#[tokio::test]
async fn termination_is_idempotent_and_waitable() -> TestResult {
    let mut child = fixture()?;
    let pid = child.pid();
    let _input = child.take_stdin().ok_or("missing stdin")?;
    child.kill_tree()?;
    child.kill_tree()?;
    assert!(!child.wait().await?.success());
    assert_eq!(child.pid(), pid);
    Ok(())
}

#[test]
fn standalone_pipe_starts_with_inheritance_disabled() -> TestResult {
    let pair = create_noninheritable_pipe_pair()?;
    #[cfg(windows)]
    {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetHandleInformation(handle: RawHandle, flags: *mut u32) -> i32;
        }
        // SAFETY: the factory passes sole ownership of the raw writer to us.
        let writer = unsafe { File::from_raw_handle(pair.child_fd_or_handle as RawHandle) };
        for file in [&pair.parent_end, &writer] {
            let mut flags = 0;
            // SAFETY: both the borrowed handle and output pointer are valid.
            assert_ne!(
                unsafe { GetHandleInformation(file.as_raw_handle(), &mut flags) },
                0
            );
            assert_eq!(flags & 1, 0);
        }
    }
    #[cfg(unix)]
    {
        use std::os::fd::{AsRawFd, FromRawFd};
        unsafe extern "C" {
            fn fcntl(fd: i32, cmd: i32, ...) -> i32;
        }
        // SAFETY: the factory passes sole ownership of the raw writer to us.
        let writer = unsafe { File::from_raw_fd(pair.child_fd_or_handle as i32) };
        for file in [&pair.parent_end, &writer] {
            // SAFETY: F_GETFD takes no further arguments and File retains the descriptor.
            let flags = unsafe { fcntl(file.as_raw_fd(), 1) };
            assert!(flags >= 0 && flags & 1 == 1);
        }
    }
    Ok(())
}

#[tokio::test]
async fn dropping_guard_closes_child_output_even_with_input_held_open() -> TestResult {
    let mut child = fixture()?;
    let _input = child.take_stdin().ok_or("missing stdin")?;
    let mut output = child.take_stdout().ok_or("missing stdout")?;
    let mut ready = [0; 5];
    child
        .take_extra_pipe(0)
        .ok_or("missing pipe")?
        .read_exact(&mut ready)?;
    assert_eq!(&ready, b"ready");
    drop(child);
    let mut bytes = Vec::new();
    output.read_to_end(&mut bytes).await?;
    Ok(())
}

#[test]
fn silent_command_helpers_expose_win32_flag_and_program() {
    assert_eq!(WIN32_CREATE_NO_WINDOW, 0x0800_0000);
    let std_cmd = silent_command("git");
    assert_eq!(std_cmd.get_program(), "git");
    let mut std_cmd2 = Command::new("git");
    apply_no_window(&mut std_cmd2);
    assert_eq!(std_cmd2.get_program(), "git");
    let tokio_cmd = silent_tokio_command("git");
    assert_eq!(tokio_cmd.as_std().get_program(), "git");
    let mut tokio_cmd2 = tokio::process::Command::new("git");
    apply_no_window_tokio(&mut tokio_cmd2);
    assert_eq!(tokio_cmd2.as_std().get_program(), "git");
}

#[tokio::test]
async fn cancelled_wait_followed_by_kill_tree_and_wait_reclaims_primary_handle() -> TestResult {
    let mut child = fixture()?;
    let _input = child.take_stdin().ok_or("missing stdin")?;
    let mut ready = [0; 5];
    child
        .take_extra_pipe(0)
        .ok_or("missing pipe")?
        .read_exact(&mut ready)?;
    assert_eq!(&ready, b"ready");

    // Poll wait() once so the blocking wait task is spawned, then cancel the future.
    {
        let mut wait_fut = std::pin::pin!(child.wait());
        let mut polled_once = false;
        let _ = std::future::poll_fn(|cx| {
            if polled_once {
                return std::task::Poll::Ready(());
            }
            polled_once = true;
            let _ = wait_fut.as_mut().poll(cx);
            std::task::Poll::Ready(())
        })
        .await;
    }

    child.kill_tree_and_wait(Duration::from_secs(5))?;
    let status = child.wait().await?;
    assert!(!status.success());
    Ok(())
}

#[cfg(windows)]
#[tokio::test]
async fn handle_list_blocks_foreign_inheritable_pipe_handle() -> TestResult {
    let (mut foreign_read, foreign_write) = pipes::open()?;
    pipes::set_inheritance(&foreign_write, true)?;

    let mut child = fixture()?;
    let _input = child.take_stdin().ok_or("missing stdin")?;
    let mut ready = [0; 5];
    child
        .take_extra_pipe(0)
        .ok_or("missing pipe")?
        .read_exact(&mut ready)?;
    assert_eq!(&ready, b"ready");

    // Drop our copy while child is still alive; if child inherited it, read_to_end would hang.
    drop(foreign_write);
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let res = foreign_read.read_to_end(&mut buf);
        let _ = tx.send(res);
    });
    let read_res = rx.recv_timeout(Duration::from_secs(3))?;
    assert_eq!(read_res?, 0, "child must not inherit foreign handles");
    let _ = reader.join();

    child.kill_tree_and_wait(Duration::from_secs(5))?;
    Ok(())
}

#[cfg(unix)]
mod unix_graceful_tests {
    use std::ffi::{OsString, c_void};
    use std::fs::File;
    use std::io::{ErrorKind, Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::process::ExitStatusExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicI32, Ordering};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use super::TestResult;
    use crate::{GuardedChild, SpawnSpec, pipes, platform};

    const SIGKILL: i32 = 9;
    const SIGTERM: i32 = 15;
    const SIG_IGN: usize = 1;

    static TERM_PIPE_FD: AtomicI32 = AtomicI32::new(-1);

    unsafe extern "C" {
        fn signal(sig: i32, handler: usize) -> usize;
        fn write(fd: i32, buf: *const c_void, count: usize) -> isize;
    }

    extern "C" fn handle_sigterm(_sig: i32) {
        let fd = TERM_PIPE_FD.load(Ordering::Relaxed);
        if fd >= 0 {
            let byte = b'T';
            // SAFETY: write(2) is async-signal-safe per POSIX and `byte` is 1 valid byte.
            let _ = unsafe { write(fd, (&raw const byte).cast::<c_void>(), 1) };
        }
    }

    struct TempFileGuard(PathBuf);

    impl Drop for TempFileGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn spawn_unix_fixture(
        test_name: &str,
        envs: Vec<(OsString, OsString)>,
    ) -> Result<GuardedChild, Box<dyn std::error::Error>> {
        Ok(GuardedChild::spawn(SpawnSpec {
            program: std::env::current_exe()?,
            args: ["--exact", test_name, "--nocapture"]
                .map(OsString::from)
                .to_vec(),
            cwd: None,
            env_clear: false,
            envs,
            kill_on_parent_death: true,
            hide_window: true,
            extra_pipes: 1,
        })?)
    }

    fn signal_ready_pipe() -> TestResult {
        let raw = std::env::var("COOP_PIPE_0")?.parse::<i32>()?;
        // SAFETY: the fixture receives sole ownership of the inherited pipe write descriptor.
        let mut output = unsafe { File::from_raw_fd(raw) };
        output.write_all(b"ready")?;
        drop(output);
        Ok(())
    }

    fn wait_for_ready(child: &mut GuardedChild) -> TestResult {
        let mut pipe = child.take_extra_pipe(0).ok_or("missing pipe")?;
        let mut ready = String::new();
        pipe.read_to_string(&mut ready)?;
        assert_eq!(ready, "ready");
        Ok(())
    }

    #[test]
    fn sigterm_graceful_child() -> TestResult {
        let Some(marker) = std::env::var_os("COOP_PROCESS_GUARD_GRACEFUL_MARKER") else {
            return Ok(());
        };
        let (mut sig_read, sig_write) = pipes::open()?;
        TERM_PIPE_FD.store(sig_write.as_raw_fd(), Ordering::Relaxed);
        let handler = handle_sigterm as extern "C" fn(i32) as usize;
        // SAFETY: `handle_sigterm` is an async-signal-safe extern "C" SIGTERM handler.
        if unsafe { signal(SIGTERM, handler) } == usize::MAX {
            return Err(std::io::Error::last_os_error().into());
        }
        signal_ready_pipe()?;
        let mut buf = [0u8; 1];
        sig_read.read_exact(&mut buf)?;
        TERM_PIPE_FD.store(-1, Ordering::Relaxed);
        drop(sig_write);
        std::fs::write(marker, b"graceful")?;
        Ok(())
    }

    #[test]
    fn sigterm_ignore_child() -> TestResult {
        if std::env::var_os("COOP_PROCESS_GUARD_IGNORE_TERM").is_none() {
            return Ok(());
        }
        // SAFETY: SIG_IGN is a valid POSIX disposition for SIGTERM.
        if unsafe { signal(SIGTERM, SIG_IGN) } == usize::MAX {
            return Err(std::io::Error::last_os_error().into());
        }
        signal_ready_pipe()?;
        let mut input = Vec::new();
        std::io::stdin().read_to_end(&mut input)?;
        Ok(())
    }

    #[test]
    fn unix_default_grace_period_is_three_seconds() {
        assert_eq!(platform::DEFAULT_GRACE_PERIOD, Duration::from_secs(3));
    }

    #[test]
    fn unix_rejects_invalid_process_group_ids() {
        for invalid in [i32::MIN, -100, -1, 0, 1] {
            let sig_err = platform::signal_group(invalid, 0);
            assert!(matches!(
                sig_err,
                Err(ref err) if err.kind() == ErrorKind::InvalidInput
            ));
            let term_err = platform::terminate_group_with_grace(
                invalid,
                Duration::from_millis(10),
                || Ok(false),
            );
            assert!(matches!(
                term_err,
                Err(ref err) if err.kind() == ErrorKind::InvalidInput
            ));
        }
    }

    #[tokio::test]
    async fn unix_graceful_sigterm_exits_without_sigkill_and_reaps_zombie() -> TestResult {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let marker_guard = TempFileGuard(std::env::temp_dir().join(format!(
            "coop-process-guard-graceful-{}-{nanos}.txt",
            std::process::id()
        )));
        let mut child = spawn_unix_fixture(
            "tests::unix_graceful_tests::sigterm_graceful_child",
            vec![(
                "COOP_PROCESS_GUARD_GRACEFUL_MARKER".into(),
                marker_guard.0.as_os_str().to_os_string(),
            )],
        )?;
        let pgid = i32::try_from(child.pid())?;
        assert!(pgid >= 2);
        let _input = child.take_stdin().ok_or("missing stdin")?;
        wait_for_ready(&mut child)?;

        let outcome = child.process.kill_tree_with_grace(Duration::from_secs(2))?;
        assert_eq!(outcome, platform::TerminationOutcome::Graceful);
        assert_eq!(std::fs::read_to_string(&marker_guard.0)?, "graceful");
        assert!(!platform::signal_group(pgid, 0)?);

        let status = child.wait().await?;
        assert!(status.success());
        assert_eq!(status.signal(), None);
        Ok(())
    }

    #[tokio::test]
    async fn unix_escalates_to_sigkill_after_100ms_grace_timeout() -> TestResult {
        let mut child = spawn_unix_fixture(
            "tests::unix_graceful_tests::sigterm_ignore_child",
            vec![("COOP_PROCESS_GUARD_IGNORE_TERM".into(), "1".into())],
        )?;
        let pgid = i32::try_from(child.pid())?;
        assert!(pgid >= 2);
        let _input = child.take_stdin().ok_or("missing stdin")?;
        wait_for_ready(&mut child)?;

        let started = Instant::now();
        let outcome = child
            .process
            .kill_tree_and_wait_with_grace(Duration::from_millis(100), Duration::from_secs(2))?;
        let elapsed = started.elapsed();

        assert_eq!(outcome, platform::TerminationOutcome::ForceKilled);
        assert!(elapsed >= Duration::from_millis(100));
        assert!(elapsed < Duration::from_secs(2));
        assert!(!platform::signal_group(pgid, 0)?);

        let status = child.wait().await?;
        assert_eq!(status.signal(), Some(SIGKILL));
        Ok(())
    }
}
