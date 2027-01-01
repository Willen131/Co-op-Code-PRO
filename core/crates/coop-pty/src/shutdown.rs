//! Bound the entire pool drain, including in-flight open and close calls.
use super::*;
use std::sync::mpsc::RecvTimeoutError;

#[cfg(not(windows))]
const EXIT_REAP_GRACE: Duration = Duration::from_millis(200);
#[cfg(not(windows))]
const EXIT_REAP_POLL: Duration = Duration::from_millis(10);

pub(super) struct PoolDrain {
    pub(super) receiver: Mutex<std::sync::mpsc::Receiver<()>>,
    #[cfg(windows)]
    pub(super) shared: Arc<SharedPool>,
}

// Reader threads retain SharedPool but never PoolDrain. If the last client
// disappears without explicit shutdown, break the reader/shell lifetime cycle.
#[cfg(windows)]
impl Drop for PoolDrain {
    fn drop(&mut self) {
        let sessions = self.shared.update(|state, active| {
            *active = 0;
            std::mem::take(&mut state.sessions)
        });
        for session in sessions.into_values() {
            session.close_removed();
        }
    }
}

impl SessionInner {
    pub(super) fn close_removed(&self) {
        #[cfg(windows)]
        self.stop_and_join();
        // A Unix grandchild may still own the slave. Only shutdown_all waits
        // for these readers and uses its shared drain deadline.
        #[cfg(not(windows))]
        self.kill_and_release();
    }

    fn stop_and_join(&self) -> bool {
        self.kill_and_release();
        let workers = std::mem::take(&mut *self.workers.lock());
        let mut success = true;
        for worker in workers {
            success &= worker.join().is_ok();
        }
        success
    }

    pub(super) fn kill_and_release(&self) {
        self.output.close(&self.alive);
        self.output_tx.lock().take();
        self.release_resources();
    }

    fn release_resources(&self) {
        #[cfg(windows)]
        {
            if let Some(mut killer) = self.killer.lock().take() {
                let _ = killer.kill();
            }
            // Closing ConPTY while the reader can still drain also unblocks a full input pipe.
            // Never hold a session lock across ClosePseudoConsole or the worker joins.
            let master = self.master.lock().take();
            drop(master);
            self.writer.lock().take();
        }
        // A Unix child must also be terminated before waiting for a blocked writer.
        let child = self.child.lock().take();
        if let Some(code) = terminate_and_reap_child(child) {
            self.exit_code.lock().get_or_insert(code);
        }
        #[cfg(not(windows))]
        {
            self.writer.lock().take();
            self.master.lock().take();
        }
    }

    #[cfg(not(windows))]
    fn reap_after_eof(&self) {
        let writer = self.writer.lock().take();
        let master = self.master.lock().take();
        let child = self.child.lock().take();
        if let Some(code) = release_handles(writer, master, child, EXIT_REAP_GRACE) {
            *self.exit_code.lock() = Some(code);
        }
    }
}

impl SharedPool {
    pub(super) fn reader_finished(&self, session: &Arc<SessionInner>) {
        #[cfg(not(windows))]
        session.reap_after_eof();
        session.touch();
        let evicted = self.update(|state, active| {
            // Close or drain may have detached this reader and even reused its key.
            if !session.alive.load(Ordering::Acquire) {
                return Vec::new();
            }
            session.output.close(&session.alive);
            if !state
                .sessions
                .get(&session.key)
                .is_some_and(|s| Arc::ptr_eq(s, session))
            {
                return Vec::new();
            }
            *active -= 1;
            state.evict_inactive()
        });
        session.output_tx.lock().take();
        #[cfg(windows)]
        session.release_resources();
        for old in evicted {
            old.kill_and_release();
        }
    }
}

pub(super) fn terminate_and_reap_child(
    mut child: Option<Box<dyn Child + Send + Sync>>,
) -> Option<u32> {
    let mut c = child.take()?;
    if let Ok(Some(status)) = c.try_wait() {
        return Some(status.exit_code());
    }
    if let Err(_err) = c.kill() {
        // Child may already have exited between try_wait and kill.
    }
    c.wait().ok().map(|status| status.exit_code())
}

#[cfg(not(windows))]
fn release_handles(
    writer: Option<Box<dyn Write + Send>>,
    master: Option<Master>,
    mut child: Option<Box<dyn Child + Send + Sync>>,
    grace: Duration,
) -> Option<u32> {
    drop(writer);
    drop(master);
    let mut c = child.take()?;
    if let Ok(Some(status)) = c.try_wait() {
        return Some(status.exit_code());
    }
    if !grace.is_zero() {
        let deadline = Instant::now() + grace;
        loop {
            match c.try_wait() {
                Ok(Some(status)) => return Some(status.exit_code()),
                Ok(None) => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break;
                    }
                    std::thread::sleep(remaining.min(EXIT_REAP_POLL));
                }
                Err(_) => break,
            }
        }
    }
    if let Err(_err) = c.kill() {
        // Child may already have exited between try_wait and kill.
    }
    c.wait().ok().map(|status| status.exit_code())
}

impl PtySessionPool {
    /// Returns false when a worker failed or the shared drain deadline elapsed.
    pub fn shutdown_all(&self) -> bool {
        self.drain_until(Instant::now() + Duration::from_secs(3))
    }

    pub(super) fn drain_until(&self, deadline: Instant) -> bool {
        let (sessions, admission) = self.shared.update(|state, active| {
            *active = 0;
            (std::mem::take(&mut state.sessions), state.admission.take())
        });
        // Each worker holds an admission token until both OS waits and joins finish.
        // The last sender disconnects even if an open raced with shutdown.
        if let Some(token) = admission {
            for session in sessions.into_values() {
                let done = token.clone();
                let target = Arc::clone(&session);
                let result = std::thread::Builder::new()
                    .name("coop-pty-drain".into())
                    .spawn(move || {
                        if !target.stop_and_join() {
                            let _ = done.send(());
                        }
                        drop(done);
                    });
                if result.is_err() {
                    // Even with exhausted thread resources, signal the tracked child.
                    #[cfg(windows)]
                    if let Some(mut killer) = session.killer.lock().take() {
                        let _ = killer.kill();
                    }
                    #[cfg(not(windows))]
                    if let Some(mut child) = session.child.try_lock()
                        && let Some(child) = child.as_mut()
                    {
                        let _ = child.kill();
                    }
                    let _ = token.send(());
                }
            }
        }
        let Some(drained) = self.drained.receiver.try_lock_until(deadline) else {
            return false;
        };
        let mut success = true;
        loop {
            match drained.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(()) => success = false,
                Err(RecvTimeoutError::Disconnected) => return success,
                Err(RecvTimeoutError::Timeout) => return false,
            }
        }
    }
}
