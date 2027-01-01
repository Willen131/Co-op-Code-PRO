#![cfg(windows)]

use coop_pty::{PtyError, PtySessionConfig, PtySessionPool};
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::time::Duration;
use tokio::time::timeout;
use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

async fn shell_roundtrip(shell: &str, input: &[u8], code: u32) -> TestResult {
    let pool = PtySessionPool::default();
    let config = PtySessionConfig {
        configured_shell: Some("definitely-not-a-shell-0123.exe".into()),
        requested_shell: Some(shell.into()),
        cwd: Some(std::env::temp_dir()),
        env_overrides: vec![("TeRm_PrOgRaM".into(), "roundtrip".into())],
        ..Default::default()
    };
    let handle = pool.open("t", "shell", config)?;
    assert_eq!(handle.shell, shell);
    let (_, mut bytes, mut output) = pool.subscribe_with_history("t", "shell")?;
    pool.write_input("t", "shell", input)?;
    let result = timeout(Duration::from_secs(12), async {
        loop {
            match output.recv().await {
                Ok(chunk) => bytes.extend_from_slice(&chunk),
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                Err(err) => panic!("shell stream lost data: {err}"),
            }
        }
    })
    .await;
    let history = pool.history_snapshot("t", "shell")?;
    let state = pool.get("t", "shell").ok_or("lost shell")?;
    assert!(pool.shutdown_all());
    let transcript = String::from_utf8_lossy(&bytes);
    assert!(result.is_ok(), "timeout: {transcript:?}");
    assert!(!state.is_alive);
    assert_eq!(state.exit_code, Some(code), "{transcript:?}");
    assert!(!transcript.starts_with("\x1b[6n"));
    assert!(
        String::from_utf8_lossy(&history).contains("ECHO-roundtrip"),
        "{transcript:?}"
    );
    Ok(())
}

#[tokio::test]
async fn command_interpreter_resolves_pathext_and_preserves_259() -> TestResult {
    shell_roundtrip("cmd", b"echo ECHO-%TERM_PROGRAM%\rexit 259\r", 259).await
}

#[tokio::test]
async fn powershell_bootstrap_and_exit() -> TestResult {
    shell_roundtrip(
        "powershell.exe",
        b"Write-Output ECHO-$env:TERM_PROGRAM\rexit 42\r",
        42,
    )
    .await
}

#[tokio::test]
async fn git_bash_launcher_in_path_with_spaces() -> TestResult {
    let git = std::env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .ok_or("no ProgramFiles")?;
    let bash = git.join(r"Git\bin\bash.exe");
    if !bash.is_file() {
        eprintln!(
            "Git for Windows launcher not installed at {}",
            bash.display()
        );
        return Ok(());
    }
    shell_roundtrip(
        &bash.to_string_lossy(),
        b"echo ECHO-$TERM_PROGRAM\rexit 43\r",
        43,
    )
    .await
}

#[tokio::test]
async fn close_reaps_running_descendant() -> TestResult {
    let pool = PtySessionPool::default();
    let config = PtySessionConfig {
        requested_shell: Some("cmd.exe".into()),
        ..Default::default()
    };
    let root = pool.open("t", "tree", config)?;
    assert_eq!(root.shell, "cmd.exe");
    let mut output = pool.subscribe_output("t", "tree")?;
    pool.write_input("t", "tree", b"@echo off\rpowershell.exe -NoLogo -NoProfile -Command \"[Console]::WriteLine('child=' + $PID + ';'); [Console]::ReadLine()\"\r")?;
    let pid = timeout(Duration::from_secs(12), async {
        let mut bytes = Vec::new();
        loop {
            bytes.extend_from_slice(&output.recv().await?);
            if let Some(value) = String::from_utf8_lossy(&bytes)
                .rsplit_once("child=")
                .and_then(|(_, tail)| tail.split_once(';'))
                .and_then(|(value, _)| value.parse::<u32>().ok())
            {
                return Ok::<_, Box<dyn std::error::Error>>(value);
            }
        }
    })
    .await??;
    assert_ne!(Some(pid), root.pid);
    // SAFETY: observation only, no termination by PID. Retain the same process object.
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: sole ownership of the successful OpenProcess result.
    let child = unsafe { OwnedHandle::from_raw_handle(handle) };
    // SAFETY: both waits use the live synchronization handle.
    assert_eq!(
        unsafe { WaitForSingleObject(child.as_raw_handle(), 0) },
        WAIT_TIMEOUT
    );
    pool.mark_thread_deleted("t");
    assert_eq!(
        unsafe { WaitForSingleObject(child.as_raw_handle(), 3000) },
        WAIT_OBJECT_0
    );
    assert!(pool.shutdown_all());
    Ok(())
}

#[test]
fn invalid_environment_cannot_inject_another_variable() {
    let pool = PtySessionPool::default();
    for (key, value) in [
        ("TEST", "foo\0PATH=bad"),
        ("=C:", r"C:\explicit"),
        ("BAD=NAME", "value"),
        ("", "empty name"),
    ] {
        let config = PtySessionConfig {
            requested_shell: Some("cmd.exe".into()),
            env_overrides: vec![(key.into(), value.into())],
            ..Default::default()
        };
        assert!(matches!(
            pool.open("t", "bad", config),
            Err(PtyError::SpawnFailed { .. })
        ));
        assert_eq!(pool.session_count(), 0);
    }
    assert!(pool.shutdown_all());
}

#[test]
fn unrelated_inheritable_pipe_closes_while_shell_is_still_alive() -> TestResult {
    use std::io::Read;
    use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};

    let pool = PtySessionPool::default();
    let (mut reader, writer) = io::pipe()?;
    // SAFETY: the writer stays owned across the flag change and spawn.
    if unsafe {
        SetHandleInformation(
            writer.as_raw_handle(),
            HANDLE_FLAG_INHERIT,
            HANDLE_FLAG_INHERIT,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    let config = PtySessionConfig {
        requested_shell: Some("cmd.exe".into()),
        ..Default::default()
    };
    let shell = pool.open("t", "inherit", config)?;
    drop(writer);
    let (event, completed) = std::sync::mpsc::channel();
    let probe = std::thread::spawn(move || {
        let _ = event.send(reader.read(&mut [0u8]));
    });
    let eof = completed.recv_timeout(Duration::from_secs(3));
    assert_eq!(pool.active_count(), 1);
    // SAFETY: retain a synchronization handle to observe last-owner cleanup.
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, shell.pid.ok_or("no pid")?) };
    if handle.is_null() {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: successful OpenProcess gave us ownership.
    let process = unsafe { OwnedHandle::from_raw_handle(handle) };
    let last_owner = pool.clone();
    drop(pool);
    // SAFETY: both waits reference the same owned process object.
    assert_eq!(
        unsafe { WaitForSingleObject(process.as_raw_handle(), 0) },
        WAIT_TIMEOUT
    );
    drop(last_owner);
    assert_eq!(
        unsafe { WaitForSingleObject(process.as_raw_handle(), 0) },
        WAIT_OBJECT_0
    );
    probe.join().map_err(|_| "reader panicked")?;
    assert_eq!(eof??, 0);
    Ok(())
}
