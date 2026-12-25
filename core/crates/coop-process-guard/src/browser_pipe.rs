//! Synchronous CDP over Chromium's NUL-delimited debugging pipes.
mod process;
#[cfg(test)]
mod tests;

use std::{
    collections::{HashMap, VecDeque},
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, Sender, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

const MAX_FRAME: usize = 64 * 1024 * 1024;
const MAX_EVENTS: usize = 512;
const MAX_EVENT_BYTES: usize = 16 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Default)]
struct Events {
    items: VecDeque<(usize, Value)>,
    bytes: usize,
}

impl Events {
    fn push(&mut self, len: usize, event: Value) {
        if len > MAX_EVENT_BYTES {
            return;
        }
        while self.items.len() >= MAX_EVENTS || self.bytes + len > MAX_EVENT_BYTES {
            if let Some((size, _)) = self.items.pop_front() {
                self.bytes -= size;
            }
        }
        self.items.push_back((len, event));
        self.bytes += len;
    }
}

type Inbox = Arc<Mutex<Events>>;
type Reply = Result<Value, String>;

#[derive(Default)]
struct PendingReplies {
    waiters: HashMap<u64, Sender<Reply>>,
    closed: bool,
    closed_error: Option<String>,
}

#[derive(Clone, Default)]
struct ReplyRouter {
    state: Arc<Mutex<PendingReplies>>,
}

impl ReplyRouter {
    fn register(&self, id: u64) -> Result<Receiver<Reply>, String> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return Err(state
                .closed_error
                .clone()
                .unwrap_or_else(|| "Chromium disconnected".into()));
        }
        let (tx, rx) = mpsc::channel();
        state.waiters.insert(id, tx);
        Ok(rx)
    }

    fn unregister(&self, id: u64) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .waiters
            .remove(&id);
    }

    fn deliver(&self, id: u64, reply: Reply) {
        let waiter = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .waiters
            .remove(&id);
        if let Some(tx) = waiter {
            // Unbounded per-request channel never blocks the cdp-reader thread.
            let _ = tx.send(reply);
        }
    }

    fn close(&self, error: Option<String>) {
        let waiters: Vec<Sender<Reply>> = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.closed = true;
            if state.closed_error.is_none() {
                state.closed_error = error.clone();
            }
            state.waiters.drain().map(|(_, tx)| tx).collect()
        };
        if let Some(msg) = error {
            for tx in waiters {
                let _ = tx.send(Err(msg.clone()));
            }
        }
    }

    #[cfg(test)]
    fn pending_len(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .waiters
            .len()
    }
}

struct PendingGuard<'a> {
    router: &'a ReplyRouter,
    id: u64,
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        self.router.unregister(self.id);
    }
}

/// One private Chromium process and one flattened CDP page session.
/// Calls block the current thread and do not require an async runtime.
pub struct BrowserPipe {
    _process: process::BrowserProcess,
    requests: SyncSender<Vec<u8>>,
    replies: ReplyRouter,
    events: Inbox,
    next_id: u64,
    session: Option<String>,
}

impl BrowserPipe {
    /// The caller owns the dedicated profile directory and its lifetime.
    pub fn launch(profile: &Path, width: u32, height: u32) -> Result<Self, String> {
        if width == 0 || height == 0 {
            return Err("Preview dimensions must be positive".into());
        }
        let (process, reader, mut writer) = process::start(profile, width, height)
            .map_err(|e| format!("Failed to start Chromium: {e}"))?;
        let (requests, outgoing) = mpsc::sync_channel::<Vec<u8>>(16);
        let replies = ReplyRouter::default();
        let reader_replies = replies.clone();
        let events = Inbox::default();
        let inbox = events.clone();
        thread::Builder::new()
            .name("cdp-reader".into())
            .spawn(move || {
                let outcome = read_messages(BufReader::new(reader), &reader_replies, &inbox);
                reader_replies.close(outcome.err().map(|error| error.to_string()));
            })
            .map_err(|e| e.to_string())?;

        // A stalled browser can fill the OS pipe before the first byte of a response arrives.
        thread::Builder::new()
            .name("cdp-writer".into())
            .spawn(move || {
                for frame in outgoing {
                    if writer.write_all(&frame).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?;

        let mut pipe = Self {
            _process: process,
            requests,
            replies,
            events,
            next_id: 0,
            session: None,
        };
        let target = pipe.call("Target.createTarget", json!({"url":"about:blank"}))?;
        let target_id = target["targetId"]
            .as_str()
            .ok_or("Missing Chromium page target")?;
        let attached = pipe.call(
            "Target.attachToTarget",
            json!({"targetId":target_id,"flatten":true}),
        )?;
        pipe.session = Some(
            attached["sessionId"]
                .as_str()
                .ok_or("Missing Chromium page session")?
                .to_owned(),
        );
        pipe.call(
            "Emulation.setDeviceMetricsOverride",
            json!({
                "width":width,"height":height,"deviceScaleFactor":1,"mobile":false
            }),
        )?;
        Ok(pipe)
    }

    /// Returns the CDP result object. Browser and Target commands use the root connection.
    pub fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.call_with_timeout(method, params, TIMEOUT)
    }

    pub fn call_with_timeout(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let started = Instant::now();
        self.next_id += 1;
        let mut request = json!({"id":self.next_id,"method":method});
        request["params"] = params;
        if !method.starts_with("Browser.")
            && !method.starts_with("Target.")
            && let Some(session) = &self.session
        {
            request["sessionId"] = Value::String(session.clone());
        }
        let mut frame = serde_json::to_vec(&request).map_err(|e| e.to_string())?;
        if frame.len() > MAX_FRAME {
            return Err("CDP request exceeds 64 MiB".into());
        }
        frame.push(0);
        let rx = self.replies.register(self.next_id)?;
        let _guard = PendingGuard {
            router: &self.replies,
            id: self.next_id,
        };
        self.requests
            .try_send(frame)
            .map_err(|e| format!("CDP {method}: {e}"))?;
        receive_reply(&rx, method, started, timeout)
    }

    /// Nonblocking, oldest first. Retains up to 512 events and 16 MiB of wire data.
    pub fn drain_events(&mut self) -> Vec<Value> {
        let mut events = self.events.lock().unwrap_or_else(|e| e.into_inner());
        events.bytes = 0;
        events.items.drain(..).map(|(_, event)| event).collect()
    }
}

fn receive_reply(
    reply_rx: &Receiver<Reply>,
    method: &str,
    started: Instant,
    timeout: Duration,
) -> Reply {
    let remaining = timeout.saturating_sub(started.elapsed());
    let mut message = reply_rx.recv_timeout(remaining).map_err(|e| match e {
        mpsc::RecvTimeoutError::Timeout => format!("CDP {method} timed out"),
        mpsc::RecvTimeoutError::Disconnected => {
            format!("Chromium disconnected during {method}")
        }
    })??;
    if let Some(error) = message.get("error") {
        return Err(format!("CDP {method}: {error}"));
    }
    message
        .get_mut("result")
        .map(Value::take)
        .ok_or_else(|| format!("Missing CDP result for {method}"))
}

fn read_messages(
    mut reader: impl BufRead,
    replies: &ReplyRouter,
    events: &Inbox,
) -> io::Result<()> {
    let mut frame = Vec::new();
    loop {
        frame.clear();
        let size = reader
            .by_ref()
            .take((MAX_FRAME + 1) as u64)
            .read_until(0, &mut frame)?;
        if size == 0 {
            return Ok(());
        }
        if frame.pop() != Some(0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Truncated or oversized CDP frame",
            ));
        }
        let message: Value = serde_json::from_slice(&frame)?;
        if let Some(id) = message["id"].as_u64() {
            replies.deliver(id, Ok(message));
        } else if message["method"].is_string() {
            events
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(size, message);
        } else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid CDP message",
            ));
        }
    }
}
