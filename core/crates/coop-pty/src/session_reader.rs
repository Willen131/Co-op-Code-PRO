//! Drain PTY output and propagate terminal state under bounded backpressure.
use super::*;

pub(super) fn spawn_reader_thread(
    pool_state: Arc<Mutex<PoolState>>,
    session: Arc<SessionInner>,
    mut reader: Box<dyn Read + Send>,
) -> Result<(), PtyError> {
    // ConPTY keeps stdout open until the pseudoconsole is released, even after shell exit.
    #[cfg(windows)]
    if session.killer.lock().is_some() {
        let waiting = Arc::clone(&session);
        std::thread::Builder::new()
            .name(format!("coop-pty-exit-{}", session.key.terminal_id))
            .spawn(move || {
                let mut child = waiting.child.lock();
                if let Some(status) = child.as_mut().and_then(|c| c.wait().ok()) {
                    *waiting.exit_code.lock() = Some(status.exit_code());
                    child.take();
                    waiting.killer.lock().take();
                }
                drop(child);
                let master = waiting.master.lock().take();
                drop(master);
            })
            .map_err(|err| PtyError::SpawnFailed {
                reason: format!("failed to start ConPTY exit waiter: {err}"),
            })?;
    }
    std::thread::Builder::new()
        .name(format!("coop-pty-{}", session.key.terminal_id))
        .spawn(move || {
            let mut buf = vec![0u8; READER_BUFFER_BYTES];
            let mut sanitizer = VtHistorySanitizer::new();
            let mut reserve_timeout = OUTPUT_RESERVE_TIMEOUT;
            #[cfg(windows)]
            let mut first_read = true;
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let raw = &buf[..n];
                        #[cfg(windows)]
                        let raw = if std::mem::take(&mut first_read) {
                            raw.strip_prefix(b"\x1b[6n").unwrap_or(raw)
                        } else {
                            raw
                        };
                        if raw.is_empty() {
                            continue;
                        }
                        let sanitized = sanitizer.push(raw);
                        let mut history = session.history.lock();
                        let subscribed = session.output_tx.lock().as_ref().is_some_and(|tx| {
                            if reserve_timeout.is_zero() && tx.is_empty() {
                                reserve_timeout = OUTPUT_RESERVE_TIMEOUT;
                            }
                            tx.receiver_count() > 0
                        });
                        if subscribed {
                            drop(history);
                            let chunk = match session.output.reserve_with_timeout(
                                raw,
                                &session.alive,
                                reserve_timeout,
                            ) {
                                ReserveOutcome::Chunk(chunk) => chunk,
                                ReserveOutcome::TimedOut => {
                                    // An empty frame invalidates the cursor even if no more data follows.
                                    reserve_timeout = Duration::ZERO;
                                    Bytes::new()
                                }
                                ReserveOutcome::Closed => break,
                            };
                            history = session.history.lock();
                            history.append(&sanitized);
                            if let Some(tx) = session.output_tx.lock().as_ref() {
                                let _ = tx.send(chunk);
                            }
                        } else {
                            history.append(&sanitized);
                        }
                        session.touch();
                    }
                }
            }
            drop(reader);
            session.reap_and_release_after_eof();
            let evicted = pool_state.lock().evict_inactive();
            for old in evicted {
                old.kill_and_release();
            }
        })
        .map(|_| ())
        .map_err(|err| PtyError::SpawnFailed {
            reason: format!("failed to spawn pty reader thread: {err}"),
        })
}
