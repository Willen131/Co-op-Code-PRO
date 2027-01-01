use std::sync::{Arc, Barrier};
use std::time::Duration;

use coop_pty::{PtyError, PtySessionConfig, PtySessionPool};
use tokio::time::timeout;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn shell() -> PtySessionConfig {
    PtySessionConfig {
        requested_shell: Some(if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }.into()),
        ..Default::default()
    }
}

#[tokio::test]
async fn late_subscriber_observes_natural_exit_without_output_viewers() -> TestResult {
    let pool = PtySessionPool::default();
    pool.open("t", "shell", shell())?;
    let mut active = pool.clone().subscribe_active();
    assert_eq!(*active.borrow(), 1);
    assert!(!active.has_changed()?);
    pool.write_input("t", "shell", b"exit 0\r")?;
    timeout(Duration::from_secs(10), active.changed()).await??;
    assert_eq!(*active.borrow_and_update(), 0);
    assert_eq!(pool.active_count(), 0);
    assert_eq!(pool.session_count(), 1);
    assert!(!pool.open("t", "shell", shell())?.is_alive);
    pool.close("t", "shell")?;
    assert!(!active.has_changed()?);
    assert!(pool.shutdown_all());
    Ok(())
}

#[tokio::test]
async fn immediate_exit_cannot_leave_a_phantom_session() -> TestResult {
    let pool = PtySessionPool::new(1);
    let mut active = pool.subscribe_active();
    let command = if cfg!(windows) { "where.exe" } else { "true" };
    for id in ["first", "second"] {
        let config = PtySessionConfig {
            requested_shell: Some(command.into()),
            ..Default::default()
        };
        assert_eq!(pool.open("t", id, config)?.shell, command);
        // The open and EOF revisions may already have coalesced.
        assert!(active.has_changed()?);
        assert_eq!(
            *timeout(Duration::from_secs(10), active.wait_for(|n| *n == 0)).await??,
            0
        );
        assert_eq!(pool.active_count(), 0);
        assert_eq!(pool.session_count(), 1);
    }
    assert!(pool.shutdown_all());
    assert!(!active.has_changed()?);
    Ok(())
}

#[test]
fn concurrent_opens_share_one_slot_and_close_is_idempotent() -> TestResult {
    let pool = PtySessionPool::default();
    let mut active = pool.subscribe_active();
    assert_eq!(*active.borrow(), 0);
    assert!(pool.open("t", "", shell()).is_err());
    assert!(!active.has_changed()?);
    let start = Arc::new(Barrier::new(2));
    let other = pool.clone();
    let ready = start.clone();
    let opening = std::thread::spawn(move || {
        ready.wait();
        other.open("t", "one", shell())
    });
    start.wait();
    let first = pool.open("t", "one", shell())?;
    let second = opening.join().map_err(|_| "open panicked")??;
    assert_eq!(first, second);
    assert_eq!(pool.active_count(), 1);
    assert_eq!(*active.borrow_and_update(), 1);
    pool.open("t", "one", shell())?;
    assert!(!active.has_changed()?);
    pool.close("t", "one")?;
    assert_eq!(*active.borrow_and_update(), 0);
    pool.close("t", "one")?;
    assert!(matches!(
        pool.open("t", "one", shell()),
        Err(PtyError::ClosedTombstone { .. })
    ));
    assert!(!active.has_changed()?);

    pool.reopen("t", "one", shell())?;
    assert_eq!(*active.borrow_and_update(), 1);
    pool.open("t", "two", shell())?;
    pool.open("other", "one", shell())?;
    assert_eq!(*active.borrow_and_update(), 3);
    pool.clone().mark_thread_deleted("t");
    assert_eq!(*active.borrow_and_update(), 1);
    assert_eq!(pool.active_count(), 1);
    pool.mark_thread_deleted("t");
    assert!(!active.has_changed()?);
    assert!(pool.shutdown_all());
    assert_eq!(*active.borrow_and_update(), 0);
    assert!(pool.shutdown_all());
    assert!(!active.has_changed()?);
    Ok(())
}
