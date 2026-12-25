//! @layer L1
//! @purpose Exercise guarded child I/O and termination with a real subprocess.
//! @invariants Helper subprocesses run only the selected fixture.
//! @public-surface Internal tests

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
