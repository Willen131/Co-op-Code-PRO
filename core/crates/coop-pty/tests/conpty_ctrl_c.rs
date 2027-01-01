#![cfg(windows)]

use std::io::{self, Write};
use std::os::windows::process::CommandExt;
use std::time::Duration;
use windows_sys::Win32::System::Threading::DETACHED_PROCESS;

use coop_pty::{PtySessionConfig, PtySessionPool};
use tokio::time::timeout;
use windows_sys::Win32::System::Console::{
    CONSOLE_SCREEN_BUFFER_INFO, GetConsoleScreenBufferInfo, GetStdHandle, STD_OUTPUT_HANDLE,
    SetConsoleCtrlHandler,
};

#[tokio::test]
async fn child_ctrl_c_works_even_if_parent_ignores_it() -> Result<(), Box<dyn std::error::Error>> {
    const PROBE: &str = "PTY_CTRL_C_PROBE";
    if std::env::var_os(PROBE).is_some() {
        let mut line = String::new();
        io::stdin().read_line(&mut line)?;
        assert_eq!(line.trim(), "measure");
        let mut info = CONSOLE_SCREEN_BUFFER_INFO::default();
        // SAFETY: this child is attached to the test console and owns the result buffer.
        if unsafe { GetConsoleScreenBufferInfo(GetStdHandle(STD_OUTPUT_HANDLE), &mut info) } == 0 {
            return Err(io::Error::last_os_error().into());
        }
        assert_eq!((info.dwSize.X, info.dwSize.Y), (97, 33));
        io::stdout().write_all(b"READY-TO-INTERRUPT\r\n")?;
        io::stdout().flush()?;
        std::thread::park_timeout(Duration::from_secs(15));
        return Err("Ctrl+C did not interrupt the child".into());
    }
    if std::env::var_os("PTY_DETACHED_TEST").is_none() {
        let status = std::process::Command::new(std::env::current_exe()?)
            .creation_flags(DETACHED_PROCESS)
            .env("PTY_DETACHED_TEST", "1")
            .arg("--nocapture")
            .status()?;
        assert!(status.success(), "detached host failed: {status}");
    }
    let pool = PtySessionPool::default();
    let exe = std::env::current_exe()?.to_string_lossy().into_owned();
    let config = PtySessionConfig {
        requested_shell: Some(exe.clone()),
        env_overrides: vec![(PROBE.into(), "1".into())],
        ..Default::default()
    };
    // SAFETY: this is the only test in this process. Simulate a detached host.
    assert_ne!(unsafe { SetConsoleCtrlHandler(None, 1) }, 0);
    let shell = pool.open("ctrl", "c", config);
    // SAFETY: restore default handling in the test process.
    assert_ne!(unsafe { SetConsoleCtrlHandler(None, 0) }, 0);
    assert_eq!(shell?.shell, exe);
    let (_, mut bytes, mut rx) = pool.subscribe_with_history("ctrl", "c")?;
    pool.resize("ctrl", "c", 97, 33)?;
    pool.write_input("ctrl", "c", b"measure\r")?;
    let result = timeout(Duration::from_secs(5), async {
        while !String::from_utf8_lossy(&bytes).contains("READY-TO-INTERRUPT") {
            bytes.extend_from_slice(&rx.recv().await?);
        }
        pool.write_input("ctrl", "c", b"\x03")?;
        while rx.recv().await.is_ok() {}
        Ok::<_, Box<dyn std::error::Error>>(())
    })
    .await;
    let code = pool.get("ctrl", "c").and_then(|h| h.exit_code);
    assert!(pool.shutdown_all());
    result??;
    assert_eq!(code, Some(0xc000_013a));
    Ok(())
}
