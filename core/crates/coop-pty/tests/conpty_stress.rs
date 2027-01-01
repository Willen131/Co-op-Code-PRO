//! One isolated test process so unrelated test threads cannot skew handle accounting.
#![cfg(windows)]

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use coop_pty::{MAX_WRITE_BYTES, PtySessionConfig, PtySessionPool};
use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessHandleCount, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};

const CONCURRENCY: usize = 4;
const ROUNDS: usize = 200;
type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

fn handles() -> io::Result<u32> {
    let mut count = 0;
    // SAFETY: use our own process pseudo-handle and a valid output pointer.
    if unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(count)
}

fn observe(pid: u32) -> io::Result<OwnedHandle> {
    // SAFETY: request only synchronization on the just-launched shell. Keep
    // this same object through close so a recycled PID cannot affect the check.
    let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if process.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: successful OpenProcess transferred one handle to this test.
    Ok(unsafe { OwnedHandle::from_raw_handle(process) })
}

fn run_session(pool: &PtySessionPool, round: usize, lane: usize) -> TestResult {
    let id = format!("shell-{lane}");
    let marker = format!("wave-{round}-{lane}-live");
    let config = PtySessionConfig {
        requested_shell: Some("cmd.exe".into()),
        env_overrides: vec![("PTY_WAVE".into(), marker.clone())],
        ..Default::default()
    };
    let handle = pool.reopen("stress", &id, config)?;
    assert_eq!(handle.shell, "cmd.exe");
    let process = observe(handle.pid.ok_or("missing shell pid")?)?;
    let mut output = pool.subscribe_output("stress", &id)?;
    // The marker is only present after expansion in the intended cmd process.
    pool.write_input("stress", &id, b"@echo off\recho %PTY_WAVE%\rfor /L %i in (1,1,99999) do @echo %i-abcdefghijklmnopqrstuvwxyz-0123456789-abcdefghijklmnopqrstuvwxyz\r")?;
    let mut raw = Vec::new();
    while raw.len() < 8192 {
        raw.extend_from_slice(&output.blocking_recv()?);
    }
    assert!(String::from_utf8_lossy(&raw).contains(&marker), "{marker}");
    assert!(!raw.windows(4).any(|w| w == b"\x1b[6n"));
    // Stop consuming output deliberately and race input, random resizes and close.
    let mut seed = ((round * CONCURRENCY + lane + 1) as u32).wrapping_mul(2654435761);
    let payload = vec![b'x'; MAX_WRITE_BYTES];
    // Queue half a MiB for the independent input worker while the command writes output.
    for _ in 0..8 {
        pool.write_input("stress", &id, &payload)?;
    }
    for _ in 0..8 {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let cols = 60 + (seed % 128) as u16;
        let rows = 15 + ((seed >> 16) % 48) as u16;
        pool.resize("stress", &id, cols, rows)?;
        let resized = pool.get("stress", &id).ok_or("lost shell")?;
        assert_eq!((resized.cols, resized.rows), (cols, rows));
    }
    // SAFETY: process is a live synchronization handle owned by this test.
    assert_eq!(
        unsafe { WaitForSingleObject(process.as_raw_handle(), 0) },
        WAIT_TIMEOUT
    );
    pool.close("stress", &id)?;
    // SAFETY: process remains open until this function returns.
    assert_eq!(
        unsafe { WaitForSingleObject(process.as_raw_handle(), 0) },
        WAIT_OBJECT_0
    );
    assert!(pool.is_closed_tombstone("stress", &id));
    Ok(())
}

#[test]
fn concurrent_conpty_flood_resize_close_200_rounds() -> TestResult {
    let (progress, events) = mpsc::channel();
    let runner = thread::spawn(move || -> TestResult {
        let pool = PtySessionPool::default();
        let mut baseline = 0;
        for round in 0..=ROUNDS {
            thread::scope(|scope| -> TestResult {
                let workers: Vec<_> = (0..CONCURRENCY)
                    .map(|lane| {
                        let pool = &pool;
                        scope.spawn(move || run_session(pool, round, lane))
                    })
                    .collect();
                for worker in workers {
                    worker.join().map_err(|_| "session panicked")??;
                }
                Ok(())
            })?;
            assert_eq!(pool.session_count(), 0);
            let count = handles()?;
            if round == 0 {
                baseline = count; // warm up the runtime before measuring
            }
            assert_eq!(count, baseline, "handle leak in round {round}");
            progress.send(round)?;
        }
        assert!(pool.shutdown_all());
        eprintln!("{ROUNDS} rounds x {CONCURRENCY} sessions, {baseline} handles after every round");
        Ok(())
    });
    for round in 0..=ROUNDS {
        match events.recv_timeout(Duration::from_secs(20)) {
            Ok(done) => assert_eq!(done, round),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => panic!("ConPTY stalled in round {round}"),
        }
    }
    runner.join().map_err(|_| "stress runner panicked")?
}
