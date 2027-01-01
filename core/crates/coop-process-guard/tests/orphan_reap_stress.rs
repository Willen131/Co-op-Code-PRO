#![deny(unsafe_op_in_unsafe_fn)]

use std::ffi::OsString;
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use coop_process_guard::{GuardedChild, SpawnSpec, create_noninheritable_pipe_pair};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const MODE_ENV: &str = "COOP_ORPHAN_HELPER_MODE";

#[cfg(windows)]
fn is_process_alive(pid: u32) -> bool {
    use std::os::windows::io::RawHandle;

    const SYNCHRONIZE: u32 = 0x0010_0000;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const WAIT_TIMEOUT: u32 = 0x0000_0102;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> RawHandle;
        fn WaitForSingleObject(handle: RawHandle, millis: u32) -> u32;
        fn CloseHandle(handle: RawHandle) -> i32;
    }

    // SAFETY: OpenProcess returns null or a newly opened process handle closed below.
    let handle = unsafe { OpenProcess(SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return false;
    }
    // SAFETY: handle is valid and non-null until CloseHandle runs right after.
    let alive = unsafe { WaitForSingleObject(handle, 0) } == WAIT_TIMEOUT;
    // SAFETY: handle was created by OpenProcess and is closed exactly once.
    unsafe {
        CloseHandle(handle);
    }
    alive
}

#[cfg(unix)]
fn is_process_alive(pid: u32) -> bool {
    const ESRCH: i32 = 3;
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    // SAFETY: signal 0 performs only an existence check.
    if unsafe { kill(pid as i32, 0) } == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() != Some(ESRCH)
}

async fn wait_until_dead(pid: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if !is_process_alive(pid) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        // sleep-ok: OS process exit polling for external grandchild PID without portable waitpid
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

fn parse_prefixed_pid(line: &str, prefix: &str) -> Result<u32, Box<dyn std::error::Error>> {
    let raw = line
        .trim()
        .strip_prefix(prefix)
        .ok_or_else(|| format!("expected prefix `{prefix}`, got `{line}`"))?;
    Ok(raw.parse::<u32>()?)
}

fn spawn_spec_for_helper(test_name: &str, mode: &str) -> Result<SpawnSpec, std::io::Error> {
    Ok(SpawnSpec {
        program: std::env::current_exe()?,
        args: ["--exact", test_name, "--nocapture"]
            .map(OsString::from)
            .to_vec(),
        cwd: None,
        env_clear: false,
        envs: vec![(MODE_ENV.into(), mode.into())],
        kill_on_parent_death: true,
        hide_window: true,
        extra_pipes: 0,
    })
}

#[test]
fn grandchild_sleeper_helper() -> TestResult {
    if std::env::var(MODE_ENV).as_deref() != Ok("grandchild") {
        return Ok(());
    }
    // sleep-ok: helper grandchild intentionally stays alive until reaped by parent job/pgroup
    std::thread::sleep(Duration::from_secs(120));
    Ok(())
}

#[test]
fn child_spawner_helper() -> TestResult {
    if std::env::var(MODE_ENV).as_deref() != Ok("child") {
        return Ok(());
    }
    let mut grandchild = Command::new(std::env::current_exe()?)
        .args(["--exact", "grandchild_sleeper_helper", "--nocapture"])
        .env(MODE_ENV, "grandchild")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    // With one test thread libtest writes "test … " without a newline.
    // Start the PID record on its own line in either output mode.
    println!("\nGRANDCHILD_PID={}", grandchild.id());
    std::io::stdout().flush()?;
    // sleep-ok: helper grandchild intentionally stays alive until reaped by parent job/pgroup
    std::thread::sleep(Duration::from_secs(120));
    let _ = grandchild.kill();
    let _ = grandchild.wait();
    Ok(())
}

async fn read_prefixed_pid<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    prefix: &str,
) -> Result<u32, Box<dyn std::error::Error>> {
    let mut line = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        line.clear();
        let read = tokio::time::timeout_at(deadline, reader.read_line(&mut line)).await??;
        if read == 0 {
            return Err(format!("EOF before seeing `{prefix}`").into());
        }
        if line.trim_start().starts_with(prefix) {
            return parse_prefixed_pid(line.trim(), prefix);
        }
    }
}

#[test]
fn abrupt_parent_helper() -> TestResult {
    if std::env::var(MODE_ENV).as_deref() != Ok("abrupt_parent") {
        return Ok(());
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(async {
        let mut guarded = GuardedChild::spawn(spawn_spec_for_helper("child_spawner_helper", "child")?)?;
        let child_pid = guarded.pid();
        let stdout = guarded.take_stdout().ok_or("missing guarded stdout")?;
        let mut reader = BufReader::new(stdout);
        let grandchild_pid = read_prefixed_pid(&mut reader, "GRANDCHILD_PID=").await?;
        println!("\nCHILD_PID={child_pid}");
        println!("GRANDCHILD_PID={grandchild_pid}");
        std::io::stdout().flush()?;
        let mut buf = [0_u8; 1];
        let _ = std::io::stdin().read(&mut buf);
        // Leak guard and exit abruptly so Drop::drop and kill_tree never run.
        std::mem::forget(guarded);
        std::process::exit(137);
    })
}

static EXECVE_QUIESCE: std::sync::RwLock<()> = std::sync::RwLock::new(());

#[tokio::test]
async fn kill_tree_reaps_child_and_grandchild_instantly() -> TestResult {
    let mut child = {
        let _g = EXECVE_QUIESCE.read().map_err(|_| "quiesce lock poisoned")?;
        GuardedChild::spawn(spawn_spec_for_helper("child_spawner_helper", "child")?)?
    };
    let child_pid = child.pid();
    let stdout = child.take_stdout().ok_or("missing child stdout")?;
    let mut reader = BufReader::new(stdout);
    let grandchild_pid = read_prefixed_pid(&mut reader, "GRANDCHILD_PID=").await?;

    assert!(is_process_alive(child_pid), "child {child_pid} should be alive");
    assert!(
        is_process_alive(grandchild_pid),
        "grandchild {grandchild_pid} should be alive"
    );

    let start = Instant::now();
    child.kill_tree()?;
    let status = tokio::time::timeout(Duration::from_secs(3), child.wait()).await??;
    assert!(!status.success(), "killed child should not exit successfully");
    assert!(
        wait_until_dead(child_pid, Duration::from_secs(3)).await,
        "child {child_pid} survived kill_tree"
    );
    assert!(
        wait_until_dead(grandchild_pid, Duration::from_secs(3)).await,
        "grandchild {grandchild_pid} survived kill_tree as orphan"
    );
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "tree reaping took too long: {:?}",
        start.elapsed()
    );
    Ok(())
}

#[tokio::test]
async fn abrupt_parent_death_reaps_child_and_grandchild_with_zero_orphans() -> TestResult {
    let exe = std::env::current_exe()?;
    let mut parent = {
        let _g = EXECVE_QUIESCE.read().map_err(|_| "quiesce lock poisoned")?;
        tokio::process::Command::new(exe)
            .args(["--exact", "abrupt_parent_helper", "--nocapture"])
            .env(MODE_ENV, "abrupt_parent")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?
    };

    let mut parent_stdin = parent.stdin.take().ok_or("missing parent stdin")?;
    let parent_stdout = parent.stdout.take().ok_or("missing parent stdout")?;
    let mut reader = BufReader::new(parent_stdout);

    let child_pid = read_prefixed_pid(&mut reader, "CHILD_PID=").await?;
    let grandchild_pid = read_prefixed_pid(&mut reader, "GRANDCHILD_PID=").await?;

    assert!(is_process_alive(child_pid), "child {child_pid} should be alive");
    assert!(
        is_process_alive(grandchild_pid),
        "grandchild {grandchild_pid} should be alive"
    );

    parent_stdin.write_all(b"x").await?;
    parent_stdin.shutdown().await?;
    drop(parent_stdin);

    let status = tokio::time::timeout(Duration::from_secs(5), parent.wait()).await??;
    assert_eq!(status.code(), Some(137));

    assert!(
        wait_until_dead(child_pid, Duration::from_secs(3)).await,
        "child {child_pid} survived abrupt parent death"
    );
    assert!(
        wait_until_dead(grandchild_pid, Duration::from_secs(3)).await,
        "grandchild {grandchild_pid} survived abrupt parent death as orphan"
    );
    Ok(())
}

fn take_child_writer(raw: u64) -> File {
    #[cfg(windows)]
    // SAFETY: create_noninheritable_pipe_pair transfers sole ownership of the write handle.
    unsafe {
        <File as std::os::windows::io::FromRawHandle>::from_raw_handle(
            raw as std::os::windows::io::RawHandle,
        )
    }
    #[cfg(unix)]
    // SAFETY: create_noninheritable_pipe_pair transfers sole ownership of the write fd.
    unsafe {
        <File as std::os::fd::FromRawFd>::from_raw_fd(raw as i32)
    }
}

fn assert_non_inheritable(file: &File) {
    #[cfg(windows)]
    {
        use std::os::windows::io::{AsRawHandle, RawHandle};
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetHandleInformation(handle: RawHandle, flags: *mut u32) -> i32;
        }
        let mut flags = 0_u32;
        // SAFETY: borrowed handle and flags pointer are valid for the call.
        assert_ne!(
            unsafe { GetHandleInformation(file.as_raw_handle(), &mut flags) },
            0
        );
        assert_eq!(flags & 1, 0, "handle must not have HANDLE_FLAG_INHERIT set");
    }
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        unsafe extern "C" {
            fn fcntl(fd: i32, cmd: i32, ...) -> i32;
        }
        // SAFETY: F_GETFD takes no extra arguments on a live fd.
        let flags = unsafe { fcntl(file.as_raw_fd(), 1) };
        assert!(flags >= 0 && (flags & 1) == 1, "fd must have FD_CLOEXEC set");
    }
}

#[test]
fn noninheritable_pipe_pair_does_not_leak_across_concurrent_spawns() -> TestResult {
    use std::sync::{Arc, Barrier};

    const UNRELATED_SPAWNS: usize = 8;
    const PIPE_ROUNDS: usize = 12;

    let exe = std::env::current_exe()?;
    let barrier = Arc::new(Barrier::new(UNRELATED_SPAWNS + 1));

    let mut pairs = Vec::with_capacity(PIPE_ROUNDS);
    for _ in 0..PIPE_ROUNDS {
        let pair = create_noninheritable_pipe_pair()?;
        let writer = take_child_writer(pair.child_fd_or_handle);
        assert_non_inheritable(&pair.parent_end);
        assert_non_inheritable(&writer);
        pairs.push((pair.parent_end, writer));
    }

    let mut spawners = Vec::with_capacity(UNRELATED_SPAWNS);
    for idx in 0..UNRELATED_SPAWNS {
        let exe = exe.clone();
        let barrier = Arc::clone(&barrier);
        spawners.push(std::thread::spawn(move || -> Result<std::process::Child, std::io::Error> {
            barrier.wait();
            Command::new(&exe)
                .args(["--exact", "grandchild_sleeper_helper", "--nocapture"])
                .env(MODE_ENV, "grandchild")
                .env("COOP_UNRELATED_IDX", idx.to_string())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
        }));
    }

    barrier.wait();
    // Create additional pipes in the middle of concurrent unrelated spawns.
    for _ in 0..PIPE_ROUNDS {
        let pair = create_noninheritable_pipe_pair()?;
        let writer = take_child_writer(pair.child_fd_or_handle);
        assert_non_inheritable(&pair.parent_end);
        assert_non_inheritable(&writer);
        pairs.push((pair.parent_end, writer));
    }

    let mut unrelated_children = Vec::with_capacity(UNRELATED_SPAWNS);
    for handle in spawners {
        let child = handle.join().map_err(|_| "spawner thread panicked")??;
        assert!(is_process_alive(child.id()), "unrelated child must still be alive");
        unrelated_children.push(child);
    }

    // Wait for any sibling test's in-flight bprm_execve to finish do_close_on_exec.
    let _quiesce = EXECVE_QUIESCE.write().map_err(|_| "quiesce lock poisoned")?;

    // While all unrelated children remain alive, verify neither parent_end nor child writer leaked.
    for (idx, (mut parent_end, mut child_writer)) in pairs.into_iter().enumerate() {
        if idx % 2 == 0 {
            drop(parent_end);
            let err = child_writer
                .write_all(b"leak-probe")
                .err()
                .ok_or("write succeeded after parent_end dropped: handle leaked to child")?;
            assert_eq!(err.kind(), ErrorKind::BrokenPipe);
        } else {
            child_writer.write_all(b"eof-probe")?;
            drop(child_writer);
            let mut buf = Vec::new();
            parent_end.read_to_end(&mut buf)?;
            assert_eq!(buf, b"eof-probe");
        }
    }
    drop(_quiesce);

    for mut child in unrelated_children {
        let _ = child.kill();
        let _ = child.wait();
    }
    Ok(())
}

#[tokio::test]
async fn kill_tree_and_wait_drains_child_and_grandchild_synchronously() -> TestResult {
    let mut child = {
        let _g = EXECVE_QUIESCE.read().map_err(|_| "quiesce lock poisoned")?;
        GuardedChild::spawn(spawn_spec_for_helper("child_spawner_helper", "child")?)?
    };
    let child_pid = child.pid();
    let stdout = child.take_stdout().ok_or("missing child stdout")?;
    let mut reader = BufReader::new(stdout);
    let grandchild_pid = read_prefixed_pid(&mut reader, "GRANDCHILD_PID=").await?;

    assert!(is_process_alive(child_pid), "child {child_pid} should be alive");
    assert!(
        is_process_alive(grandchild_pid),
        "grandchild {grandchild_pid} should be alive"
    );

    child.kill_tree_and_wait(Duration::from_secs(5))?;
    assert!(
        !is_process_alive(child_pid),
        "child {child_pid} still alive after kill_tree_and_wait returned"
    );
    assert!(
        !is_process_alive(grandchild_pid),
        "grandchild {grandchild_pid} still alive after kill_tree_and_wait returned"
    );
    // Second call must remain idempotent.
    child.kill_tree_and_wait(Duration::from_secs(1))?;
    Ok(())
}
