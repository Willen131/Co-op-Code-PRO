//! Regression tests for session.
use super::shutdown::terminate_and_reap_child;
use super::*;

fn make_inactive_session(key: TerminalSessionKey, last_active_ms: u64) -> Arc<SessionInner> {
    let (output_tx, _) = broadcast::channel(MAX_PENDING_CHUNKS);
    Arc::new(SessionInner {
        workers: Mutex::default(),
        key,
        pid: None,
        shell: "test".to_string(),
        cols: Mutex::new(DEFAULT_OPEN_COLS),
        rows: Mutex::new(DEFAULT_OPEN_ROWS),
        master: Mutex::new(None),
        writer: Mutex::new(None),
        child: Mutex::new(None),
        #[cfg(windows)]
        killer: Mutex::new(None),
        history: Mutex::new(BoundedTerminalHistory::new(
            DEFAULT_HISTORY_LINE_LIMIT,
            DEFAULT_HISTORY_BYTE_LIMIT,
        )),
        alive: AtomicBool::new(false),
        exit_code: Mutex::new(None),
        last_active_ms: Mutex::new(last_active_ms),
        output_tx: Mutex::new(Some(output_tx)),
        output: Arc::default(),
    })
}

fn insert_live_session(pool: &PtySessionPool, session: Arc<SessionInner>) {
    session.alive.store(true, Ordering::Release);
    pool.shared
        .update(|state, active| state.insert_live(session, active));
}

#[test]
fn late_reader_cannot_retire_a_replacement_with_the_same_key()
-> Result<(), Box<dyn std::error::Error>> {
    let pool = PtySessionPool::default();
    let key = TerminalSessionKey::new("t", "shell");
    let old = make_inactive_session(key.clone(), 0);
    insert_live_session(&pool, old.clone());
    // Reproduce the interval between detaching the old session and killing it.
    let removed = pool
        .shared
        .update(|state, active| state.remove(&key, active));
    assert_eq!(pool.active_count(), 0);
    let replacement = make_inactive_session(key, 0);
    insert_live_session(&pool, replacement.clone());
    let mut active = pool.subscribe_active();
    pool.shared.reader_finished(&old);
    assert!(!active.has_changed()?);
    assert_eq!(pool.active_count(), 1);
    assert!(replacement.handle().is_alive);
    removed.ok_or("missing detached session")?.close_removed();
    pool.shared.reader_finished(&replacement);
    assert_eq!(*active.borrow_and_update(), 0);
    pool.close("t", "shell")?;
    assert!(!active.has_changed()?);
    Ok(())
}

#[test]
fn stalled_consumer_detects_gap_even_when_last_chunk_times_out()
-> Result<(), Box<dyn std::error::Error>> {
    struct Reader {
        data: std::io::Cursor<Vec<u8>>,
        done: std::sync::mpsc::Sender<()>,
    }
    impl Read for Reader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.data.read(buf)?;
            if n == 0 {
                let _ = self.done.send(());
            }
            Ok(n)
        }
    }
    let pool = PtySessionPool::default();
    let key = TerminalSessionKey::new("test", "slow");
    let session = make_inactive_session(key, 0);
    insert_live_session(&pool, session.clone());
    let mut rx = pool.subscribe_output("test", "slow")?;
    let (done, drained) = std::sync::mpsc::channel();
    let mut data = vec![b'a'; READER_BUFFER_BYTES * MAX_PENDING_CHUNKS];
    data.extend_from_slice(b"\x1b]7501;state=done\x07");
    let len = data.len();
    let reader = Reader {
        data: std::io::Cursor::new(data),
        done,
    };
    spawn_reader_thread(pool.shared.clone(), session, Box::new(reader))?;
    drained.recv_timeout(Duration::from_secs(5))?;
    assert_eq!(pool.history_snapshot("test", "slow")?.len(), len);
    assert_eq!(
        pool.subscribe_activity("test", "slow")?.borrow().state,
        Some(crate::TerminalActivity::Completed)
    );
    assert!(matches!(
        rx.try_recv(),
        Err(broadcast::error::TryRecvError::Lagged(_))
    ));
    Ok(())
}

#[tokio::test]
async fn activity_without_output_viewers_is_live_deduplicated_and_cleared_on_eof()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::TerminalActivity::{Approval, Running};

    struct Reader(std::sync::mpsc::Receiver<&'static [u8]>);
    impl Read for Reader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let Ok(bytes) = self.0.recv_timeout(Duration::from_secs(5)) else {
                return Ok(0);
            };
            buf[..bytes.len()].copy_from_slice(bytes);
            Ok(bytes.len())
        }
    }

    let pool = PtySessionPool::default();
    let key = TerminalSessionKey::new("test", "activity");
    let session = make_inactive_session(key, 0);
    insert_live_session(&pool, session.clone());
    let (tx, reader) = std::sync::mpsc::channel();
    spawn_reader_thread(pool.shared.clone(), session, Box::new(Reader(reader)))?;
    let mut rx = pool.subscribe_activity("test", "activity")?;
    assert_eq!(rx.borrow().state, None);
    let timeout = Duration::from_secs(5);
    tx.send(b"\x1b]7501;state=blocked:kind=permission\x1b")?;
    tx.send(b"\\")?;
    tokio::time::timeout(timeout, rx.changed()).await??;
    assert_eq!(rx.borrow_and_update().state, Some(Approval));
    let late = pool.subscribe_activity("test", "activity")?;
    assert_eq!(late.borrow().state, Some(Approval));
    assert_eq!(late.borrow().revision, 1);
    let mut output = pool.subscribe_output("test", "activity")?;
    let duplicate = b"\x1b]7501;state=blocked:kind=permission\x07";
    tx.send(duplicate)?;
    assert_eq!(
        &tokio::time::timeout(timeout, output.recv()).await??[..],
        duplicate
    );
    assert!(!rx.has_changed()?);
    assert!(!late.has_changed()?);
    tx.send(b"\x1b]7501;state=working\x07")?;
    tokio::time::timeout(timeout, rx.changed()).await??;
    assert_eq!(rx.borrow_and_update().state, Some(Running));
    assert_eq!(rx.borrow().revision, 2);
    drop(tx);
    tokio::time::timeout(timeout, rx.changed()).await??;
    assert_eq!(rx.borrow_and_update().state, None);
    assert!(tokio::time::timeout(timeout, rx.changed()).await?.is_err());
    assert!(pool.shutdown_all());
    Ok(())
}

#[test]
fn evict_inactive_returns_oldest_excess_sessions_without_killing_under_lock() {
    let mut state = PoolState {
        admission: None,
        sessions: HashMap::new(),
        closed: ClosedTerminals::default(),
        max_retained_inactive: 1,
    };
    let k1 = TerminalSessionKey::new("t", "old");
    let k2 = TerminalSessionKey::new("t", "new");
    state
        .sessions
        .insert(k1.clone(), make_inactive_session(k1.clone(), 10));
    state
        .sessions
        .insert(k2.clone(), make_inactive_session(k2.clone(), 20));
    let evicted = state.evict_inactive();
    assert_eq!(evicted.len(), 1);
    assert_eq!(evicted[0].key, k1);
    assert!(state.sessions.contains_key(&k2));
    assert!(!state.sessions.contains_key(&k1));
}

#[test]
fn close_kills_child_before_acquiring_blocked_writer_lock() -> Result<(), Box<dyn std::error::Error>>
{
    use parking_lot::Condvar;
    use portable_pty::{ChildKiller, ExitStatus};

    #[derive(Default)]
    struct Gate {
        state: Mutex<(bool, bool)>,
        cv: Condvar,
    }
    impl std::fmt::Debug for Gate {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("Gate").finish()
        }
    }

    struct BlockingWriter(Arc<Gate>);
    impl Write for BlockingWriter {
        fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
            let mut guard = self.0.state.lock();
            guard.0 = true;
            self.0.cv.notify_all();
            while !guard.1 {
                self.0.cv.wait(&mut guard);
            }
            Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "pty slave closed after kill",
            ))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[derive(Debug)]
    struct MockKiller(Arc<Gate>);
    impl ChildKiller for MockKiller {
        fn kill(&mut self) -> std::io::Result<()> {
            let mut guard = self.0.state.lock();
            guard.1 = true;
            self.0.cv.notify_all();
            Ok(())
        }
        fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
            Box::new(MockKiller(Arc::clone(&self.0)))
        }
    }

    #[derive(Debug)]
    struct MockChild(Arc<Gate>);
    impl ChildKiller for MockChild {
        fn kill(&mut self) -> std::io::Result<()> {
            let mut guard = self.0.state.lock();
            guard.1 = true;
            self.0.cv.notify_all();
            Ok(())
        }
        fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
            Box::new(MockKiller(Arc::clone(&self.0)))
        }
    }
    impl Child for MockChild {
        fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
            Ok(self
                .0
                .state
                .lock()
                .1
                .then(|| ExitStatus::with_exit_code(137)))
        }
        fn wait(&mut self) -> std::io::Result<ExitStatus> {
            let mut guard = self.0.state.lock();
            while !guard.1 {
                self.0.cv.wait(&mut guard);
            }
            Ok(ExitStatus::with_exit_code(137))
        }
        fn process_id(&self) -> Option<u32> {
            None
        }
        #[cfg(windows)]
        fn as_raw_handle(&self) -> Option<std::os::windows::io::RawHandle> {
            None
        }
    }

    let gate = Arc::new(Gate::default());
    let pool = PtySessionPool::default();
    let key = TerminalSessionKey::new("thread-1", "full-pty");
    let session = make_inactive_session(key, 0);
    *session.writer.lock() = Some(Box::new(BlockingWriter(Arc::clone(&gate))));
    *session.child.lock() = Some(Box::new(MockChild(Arc::clone(&gate))));
    #[cfg(windows)]
    {
        *session.killer.lock() = Some(Box::new(MockKiller(Arc::clone(&gate))));
    }
    insert_live_session(&pool, session);

    let writer_pool = pool.clone();
    let writer_thread =
        std::thread::spawn(move || writer_pool.write_input("thread-1", "full-pty", b"hi"));
    {
        let mut guard = gate.state.lock();
        while !guard.0 {
            gate.cv.wait(&mut guard);
        }
    }
    pool.close("thread-1", "full-pty")?;
    let write_outcome = writer_thread
        .join()
        .map_err(|_| std::io::Error::other("writer thread panicked"))?;
    assert!(matches!(write_outcome, Err(PtyError::Io { .. })));

    let gate2 = Arc::new(Gate::default());
    assert_eq!(
        terminate_and_reap_child(Some(Box::new(MockChild(gate2)))),
        Some(137)
    );
    Ok(())
}

#[test]
fn shutdown_closes_admission_and_bounds_stuck_worker() -> Result<(), Box<dyn std::error::Error>> {
    let pool = PtySessionPool::default();
    let key = TerminalSessionKey::new("t", "test");
    let session = make_inactive_session(key.clone(), 0);
    let (release, gate) = std::sync::mpsc::channel();
    session.workers.lock().push(std::thread::spawn(move || {
        let _ = gate.recv();
    }));
    pool.shared.state.lock().sessions.insert(key, session);
    insert_live_session(
        &pool,
        make_inactive_session(TerminalSessionKey::new("t", "live"), 0),
    );
    let mut active = pool.subscribe_active();
    assert_eq!(*active.borrow(), 1);
    assert!(!pool.drain_until(Instant::now()));
    assert!(active.has_changed()?);
    assert_eq!(*active.borrow_and_update(), 0);
    assert_eq!(pool.active_count(), 0);
    assert_eq!(pool.session_count(), 0);
    assert!(
        pool.clone()
            .reopen("t", "new", PtySessionConfig::default())
            .is_err()
    );
    release.send(())?;
    assert!(pool.shutdown_all());
    assert!(!active.has_changed()?);
    Ok(())
}

#[test]
fn shutdown_reaps_shell_and_joins_workers() -> Result<(), Box<dyn std::error::Error>> {
    let pool = PtySessionPool::default();
    let config = PtySessionConfig {
        requested_shell: Some(if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }.into()),
        ..Default::default()
    };
    pool.open("t", "shell", config)?;
    let session = pool.lookup("t", "shell")?;
    assert!(pool.shutdown_all());
    assert!(session.child.lock().is_none());
    assert!(session.exit_code.lock().is_some());
    assert!(session.workers.lock().is_empty());
    assert!(!session.handle().is_alive);
    Ok(())
}
