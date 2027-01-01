//! Drain PTY output and propagate terminal state under bounded backpressure.
use super::*;
use crate::TerminalActivity;
use crate::activity::ActivityParser;

// ConPTY consumes a literal OSC on its input pipe. Send both ESC bytes as
// Win32 input events so the foreground application reads the same ST reply.
#[cfg(windows)]
const PROBE_REPLY: &[u8] = b"\x1b[27;1;27;1;0;1_]7501;?\x1b[27;1;27;1;0;1_\\";
#[cfg(not(windows))]
const PROBE_REPLY: &[u8] = b"\x1b]7501;?\x1b\\";

#[path = "session_input.rs"]
mod input;

impl PtySessionPool {
    /// The latest projected state, independent of output credits and history retention.
    pub fn subscribe_activity(
        &self,
        thread_id: &str,
        terminal_id: &str,
    ) -> Result<watch::Receiver<crate::ActivityStatus>, PtyError> {
        let session = self.lookup(thread_id, terminal_id)?;
        let mut rx =
            session
                .output
                .activity
                .get()
                .cloned()
                .ok_or_else(|| PtyError::SessionClosed {
                    thread_id: thread_id.to_owned(),
                    terminal_id: terminal_id.to_owned(),
                })?;
        rx.mark_unchanged();
        Ok(rx)
    }
}

fn publish(tx: &watch::Sender<crate::ActivityStatus>, next: Option<TerminalActivity>) {
    tx.send_if_modified(|current| {
        if current.state == next {
            return false;
        }
        current.state = next;
        current.revision = current.revision.wrapping_add(1);
        true
    });
}

pub(super) fn spawn_reader_thread(
    shared: Arc<SharedPool>,
    session: Arc<SessionInner>,
    mut reader: Box<dyn Read + Send>,
) -> Result<(), PtyError> {
    let owner = Arc::clone(&session);
    let (activity_tx, activity_rx) = watch::channel(crate::ActivityStatus::default());
    session
        .output
        .activity
        .set(activity_rx)
        .map_err(|_| PtyError::SpawnFailed {
            reason: "PTY reader already started".into(),
        })?;
    // Never block the output reader on a program that isn't consuming replies.
    input::attach(&session)?;
    // ConPTY keeps stdout open until the pseudoconsole is released, even after shell exit.
    #[cfg(windows)]
    if session.killer.lock().is_some() {
        let waiting = Arc::clone(&session);
        let waiter = std::thread::Builder::new()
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
        owner.workers.lock().push(waiter);
    }
    std::thread::Builder::new()
        .name(format!("coop-pty-{}", session.key.terminal_id))
        .spawn(move || {
            let mut buf = vec![0u8; READER_BUFFER_BYTES];
            let mut sanitizer = VtHistorySanitizer::new();
            let mut activity = ActivityParser::default();
            let mut reserve_timeout = OUTPUT_RESERVE_TIMEOUT;
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let raw = &buf[..n];
                        let sanitized = sanitizer.push(raw);
                        let events = activity.push(raw);
                        if events.probes > 0
                            && let Some(writer) = session.writer.lock().as_mut()
                        {
                            // One bounded queue entry per read. A full or closed input
                            // queue must not prevent output drain or session shutdown.
                            let _ = writer.write_all(&PROBE_REPLY.repeat(events.probes));
                        }
                        let update = events.changed.then(|| activity.current());
                        let mut history = session.history.lock();
                        let subscribed = session.output_tx.lock().as_ref().is_some_and(|tx| {
                            if reserve_timeout.is_zero() && tx.is_empty() {
                                reserve_timeout = OUTPUT_RESERVE_TIMEOUT;
                            }
                            tx.receiver_count() > 0
                        });
                        let chunk = if subscribed {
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
                            Some(chunk)
                        } else {
                            None
                        };
                        history.append(&sanitized);
                        if let Some(next) = update {
                            publish(&activity_tx, next);
                        }
                        if let Some(chunk) = chunk
                            && let Some(tx) = session.output_tx.lock().as_ref()
                        {
                            let _ = tx.send(chunk);
                        }
                        session.touch();
                    }
                }
            }
            drop(reader);
            activity.end_command();
            publish(&activity_tx, activity.current());
            shared.reader_finished(&session);
        })
        .map(|worker| owner.workers.lock().push(worker))
        .map_err(|err| PtyError::SpawnFailed {
            reason: format!("failed to spawn pty reader thread: {err}"),
        })
}
