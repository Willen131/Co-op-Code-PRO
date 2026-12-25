//! Regression tests for session.
use super::*;

fn make_inactive_session(key: TerminalSessionKey, last_active_ms: u64) -> Arc<SessionInner> {
    let (output_tx, _) = broadcast::channel(MAX_PENDING_CHUNKS);
    Arc::new(SessionInner {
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

#[test]
fn stalled_consumer_detects_gap_even_when_last_chunk_times_out() -> Result<(), Box<dyn std::error::Error>> {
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
    let session = make_inactive_session(key.clone(), 0);
    session.alive.store(true, Ordering::Release);
    pool.state.lock().sessions.insert(key, session.clone());
    let mut rx = pool.subscribe_output("test", "slow")?;
    let (done, drained) = std::sync::mpsc::channel();
    let len = READER_BUFFER_BYTES * MAX_PENDING_CHUNKS + 1;
    let reader = Reader { data: std::io::Cursor::new(vec![b'a'; len]), done };
    spawn_reader_thread(pool.state.clone(), session, Box::new(reader))?;
    drained.recv_timeout(Duration::from_secs(5))?;
    assert_eq!(pool.history_snapshot("test", "slow")?.len(), len);
    assert!(matches!(rx.try_recv(), Err(broadcast::error::TryRecvError::Lagged(_))));
    Ok(())
}

#[test]
fn evict_inactive_returns_oldest_excess_sessions_without_killing_under_lock() {
    let mut state = PoolState {
        sessions: HashMap::new(),
        closed: ClosedTerminals::default(),
        max_retained_inactive: 1,
    };
    let k1 = TerminalSessionKey::new("t", "old");
    let k2 = TerminalSessionKey::new("t", "new");
    state.sessions.insert(k1.clone(), make_inactive_session(k1.clone(), 10));
    state.sessions.insert(k2.clone(), make_inactive_session(k2.clone(), 20));
    let evicted = state.evict_inactive();
    assert_eq!(evicted.len(), 1);
    assert_eq!(evicted[0].key, k1);
    assert!(state.sessions.contains_key(&k2));
    assert!(!state.sessions.contains_key(&k1));
}

#[test]
fn close_kills_child_before_acquiring_blocked_writer_lock() -> Result<(), Box<dyn std::error::Error>> {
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
            Ok(self.0.state.lock().1.then(|| ExitStatus::with_exit_code(137)))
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
    let session = make_inactive_session(key.clone(), 0);
    session.alive.store(true, Ordering::Release);
    *session.writer.lock() = Some(Box::new(BlockingWriter(Arc::clone(&gate))));
    *session.child.lock() = Some(Box::new(MockChild(Arc::clone(&gate))));
    #[cfg(windows)]
    {
        *session.killer.lock() = Some(Box::new(MockKiller(Arc::clone(&gate))));
    }
    pool.state.lock().sessions.insert(key, session);

    let writer_pool = pool.clone();
    let writer_thread = std::thread::spawn(move || writer_pool.write_input("thread-1", "full-pty", b"hi"));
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
