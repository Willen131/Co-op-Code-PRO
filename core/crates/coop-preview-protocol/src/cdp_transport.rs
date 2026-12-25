use serde_json::value::RawValue;
mod cef;
pub use cef::{CefControl, CefIo, SurfaceSink};

pub const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;
pub const PIPE_SWITCH: &str = "--remote-debugging-pipe";
pub const CHILD_READ_FD: i32 = 3;
pub const CHILD_WRITE_FD: i32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CdpTransportKind {
    WebView2ComInProcess,
    AnonymousPipeFd3Fd4,
}

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("CDP frame exceeds 64 MiB")]
    Oversize,
    #[error("invalid CDP UTF-8: {0}")]
    Utf8(#[from] std::str::Utf8Error),
    #[error("invalid CDP JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("EOF before CDP frame delimiter")]
    Truncated,
    #[error("CDP pipe already failed")]
    Failed,
}

/// One per connection. After a framing error the transport must detach.
#[derive(Default)]
pub struct CdpPipeFramer {
    pending: Vec<u8>,
    failed: bool,
}

fn validate(json: &str) -> Result<(), FrameError> {
    serde_json::from_str::<&RawValue>(json)?;
    Ok(())
}

impl CdpPipeFramer {
    pub fn encode(json: &str) -> Result<Vec<u8>, FrameError> {
        if json.len() > MAX_FRAME_BYTES {
            return Err(FrameError::Oversize);
        }
        validate(json)?;
        let mut frame = Vec::with_capacity(json.len() + 1);
        frame.extend_from_slice(json.as_bytes());
        frame.push(0);
        Ok(frame)
    }

    /// Deliver complete frames immediately, including any before a malformed frame.
    pub fn push(&mut self, mut chunk: &[u8], mut emit: impl FnMut(&str)) -> Result<(), FrameError> {
        if self.failed {
            return Err(FrameError::Failed);
        }
        self.failed = true;
        while !chunk.is_empty() {
            let remaining = MAX_FRAME_BYTES - self.pending.len();
            let scan = &chunk[..chunk.len().min(remaining + 1)];
            let Some(end) = scan.iter().position(|&b| b == 0) else {
                if chunk.len() > remaining {
                    return Err(FrameError::Oversize);
                }
                self.pending.extend_from_slice(chunk);
                break;
            };
            let (part, tail) = chunk.split_at(end);
            let payload = if self.pending.is_empty() {
                part
            } else {
                self.pending.extend_from_slice(part);
                &self.pending
            };
            let json = std::str::from_utf8(payload)?;
            validate(json)?;
            emit(json);
            self.pending.clear();
            chunk = &tail[1..];
        }
        self.failed = false;
        Ok(())
    }

    pub fn finish(self) -> Result<(), FrameError> {
        if self.failed {
            Err(FrameError::Failed)
        } else if !self.pending.is_empty() {
            Err(FrameError::Truncated)
        } else {
            Ok(())
        }
    }
}

use parking_lot::Mutex;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::sync::{broadcast, oneshot};

pub const EVALUATE_LIMIT: usize = 64 * 1024;
pub const SNAPSHOT_LIMIT: usize = 20 * 1024;
const MAX_IN_FLIGHT: usize = 128;

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("CDP connection closed")]
    Closed,
    #[error("CDP deadline exceeded")]
    Timeout,
    #[error("CDP queue full")]
    Busy,
    #[error("CDP payload too large")]
    Limit,
    #[error("CDP method failed: {0}")]
    Protocol(Value),
    #[error("invalid CDP message")]
    Invalid,
    #[error(transparent)]
    Frame(#[from] FrameError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

type Reply = Result<Value, TransportError>;

pub fn bounded(value: Value, limit: usize) -> Reply {
    if serde_json::to_vec(&value)
        .map_err(|_| TransportError::Invalid)?
        .len()
        > limit
    {
        return Err(TransportError::Limit);
    }
    Ok(value)
}

struct Pending {
    session: Option<String>,
    tx: oneshot::Sender<Reply>,
}

#[derive(Default)]
struct State {
    closed: bool,
    next: u64,
    pending: HashMap<u64, Pending>,
    events: HashMap<Option<String>, broadcast::Sender<Arc<Value>>>,
}

#[derive(Clone, Default)]
pub struct Receiver(Arc<Mutex<State>>);

impl Receiver {
    pub fn disconnect(&self) {
        let mut state = self.0.lock();
        state.closed = true;
        state.pending.clear();
        state.events.clear();
    }

    fn complete(&self, id: u64, session: Option<String>, result: Reply) {
        let mut state = self.0.lock();
        if state.pending.get(&id).is_some_and(|p| p.session == session)
            && let Some(p) = state.pending.remove(&id)
        {
            let _ = p.tx.send(result);
        }
    }

    fn message(&self, mut msg: Value) -> Result<(), TransportError> {
        let session = match msg.get("sessionId") {
            Some(Value::String(s)) => Some(s.clone()),
            None => None,
            _ => return Err(TransportError::Invalid),
        };
        if let Some(id) = msg.get("id") {
            let id = id.as_u64().ok_or(TransportError::Invalid)?;
            let result = if msg.get("error").is_some() {
                Err(TransportError::Protocol(msg["error"].take()))
            } else if msg.get("result").is_some() {
                Ok(msg["result"].take())
            } else {
                return Err(TransportError::Invalid);
            };
            self.complete(id, session, result);
        } else if msg.get("method").is_some_and(Value::is_string) {
            if let Some(tx) = self.0.lock().events.get(&session) {
                let _ = tx.send(Arc::new(msg));
            }
        } else {
            return Err(TransportError::Invalid);
        }
        Ok(())
    }

    pub fn dev_tools_protocol_event_received(
        &self,
        session: Option<&str>,
        method: &str,
        params: &str,
    ) -> Result<(), TransportError> {
        let mut event = json!({"method":method,"params":parse(params)?});
        if let Some(s) = session {
            event["sessionId"] = s.into();
        }
        self.message(event)
    }
}

fn parse(json: &str) -> Reply {
    if json.len() > MAX_FRAME_BYTES {
        return Err(TransportError::Limit);
    }
    serde_json::from_str(json).map_err(|_| TransportError::Invalid)
}

/// The WebView2 owner schedules calls on its STA and holds the event token until drop.
pub trait WebView2Com {
    fn subscribe(&mut self, events: Receiver) -> Result<(), TransportError>;
    fn call_dev_tools_protocol_method(
        &self,
        session: Option<&str>,
        method: &str,
        params: String,
        complete: Box<dyn FnOnce(Result<String, TransportError>) + Send>,
    ) -> Result<(), TransportError>;
}

enum Backend {
    Com(Box<dyn WebView2Com>),
    Pipe(std::sync::mpsc::SyncSender<(u64, Vec<u8>)>),
}

pub struct CdpTransport {
    backend: Backend,
    receiver: Receiver,
}

struct Cancel<'a>(&'a Receiver, u64);
impl Drop for Cancel<'_> {
    fn drop(&mut self) {
        self.0.0.lock().pending.remove(&self.1);
    }
}

impl Drop for CdpTransport {
    fn drop(&mut self) {
        self.receiver.disconnect();
    }
}

impl CdpTransport {
    pub fn webview(mut view: Box<dyn WebView2Com>) -> Result<Self, TransportError> {
        let receiver = Receiver::default();
        view.subscribe(receiver.clone())?;
        Ok(Self {
            backend: Backend::Com(view),
            receiver,
        })
    }

    pub fn kind(&self) -> CdpTransportKind {
        match self.backend {
            Backend::Com(_) => CdpTransportKind::WebView2ComInProcess,
            Backend::Pipe(_) => CdpTransportKind::AnonymousPipeFd3Fd4,
        }
    }

    pub fn events(
        &self,
        session: Option<&str>,
    ) -> Result<broadcast::Receiver<Arc<Value>>, TransportError> {
        self.receiver.events(session)
    }
}

impl Receiver {
    fn events(
        &self,
        session: Option<&str>,
    ) -> Result<broadcast::Receiver<Arc<Value>>, TransportError> {
        let mut state = self.0.lock();
        if state.closed {
            return Err(TransportError::Closed);
        }
        state.events.retain(|_, tx| tx.receiver_count() > 0);
        Ok(state
            .events
            .entry(session.map(str::to_owned))
            .or_insert_with(|| broadcast::channel(64).0)
            .subscribe())
    }

    async fn call(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
        timeout: Duration,
        send: impl FnOnce(u64, Value) -> Result<(), TransportError>,
    ) -> Reply {
        let deadline = tokio::time::Instant::now()
            .checked_add(timeout)
            .ok_or(TransportError::Invalid)?;
        if timeout.is_zero() {
            return Err(TransportError::Timeout);
        }
        if method.is_empty() || !params.is_object() {
            return Err(TransportError::Invalid);
        }
        let (tx, rx) = oneshot::channel();
        let id = {
            let mut s = self.0.lock();
            if s.closed {
                return Err(TransportError::Closed);
            }
            if s.pending.len() >= MAX_IN_FLIGHT {
                return Err(TransportError::Busy);
            }
            s.next = s.next.checked_add(1).ok_or(TransportError::Closed)?;
            let id = s.next;
            s.pending.insert(
                id,
                Pending {
                    session: session.map(str::to_owned),
                    tx,
                },
            );
            id
        };
        let _cancel = Cancel(self, id);
        send(id, params)?;
        let result = tokio::time::timeout_at(deadline, rx)
            .await
            .map_err(|_| TransportError::Timeout)?
            .map_err(|_| TransportError::Closed)??;
        match method {
            "Runtime.evaluate" => bounded(result, EVALUATE_LIMIT),
            "Accessibility.getFullAXTree" => bounded(result, SNAPSHOT_LIMIT),
            _ => Ok(result),
        }
    }
}

fn command_frame(
    id: u64,
    session: Option<&str>,
    method: &str,
    params: Value,
) -> Result<Vec<u8>, TransportError> {
    let mut msg = json!({"id":id,"method":method});
    msg["params"] = params;
    if let Some(s) = session {
        msg["sessionId"] = s.into();
    }
    Ok(CdpPipeFramer::encode(&msg.to_string())?)
}

impl CdpTransport {
    pub async fn call(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Reply {
        self.receiver
            .call(session, method, params, timeout, |id, params| {
                match &self.backend {
                    Backend::Com(view) => {
                        let sink = self.receiver.clone();
                        let target = session.map(str::to_owned);
                        let params = params.to_string();
                        if params.len() > MAX_FRAME_BYTES {
                            return Err(TransportError::Limit);
                        }
                        view.call_dev_tools_protocol_method(
                            session,
                            method,
                            params,
                            Box::new(move |result| {
                                sink.complete(id, target, result.and_then(|s| parse(&s)));
                            }),
                        )?;
                    }
                    Backend::Pipe(tx) => {
                        let frame = command_frame(id, session, method, params)?;
                        use std::sync::mpsc::TrySendError;
                        tx.try_send((id, frame)).map_err(|e| match e {
                            TrySendError::Full(_) => TransportError::Busy,
                            TrySendError::Disconnected(_) => TransportError::Closed,
                        })?;
                    }
                }
                Ok(())
            })
            .await
    }
}

use coop_process_guard::{ProcessGuardError, create_noninheritable_pipe_pair};
use std::{
    fs::File,
    io::{Read, Write},
    thread,
};

/// The launcher maps these ends to child fd 3/4 (or the Win32 CRT handle table)
/// and drops its copies after spawn. Parent ends are never inherited.
pub struct ChromiumPipes {
    pub child_read: File,
    pub child_write: File,
    pub parent_read: File,
    pub parent_write: File,
}

fn pair() -> Result<(File, File), ProcessGuardError> {
    let pair = create_noninheritable_pipe_pair()?;
    // SAFETY: process guard transfers sole ownership of the fresh raw write end.
    #[cfg(windows)]
    let writer = unsafe {
        use std::os::windows::io::FromRawHandle;
        File::from_raw_handle(pair.child_fd_or_handle as _)
    };
    #[cfg(unix)]
    let writer = unsafe {
        use std::os::fd::FromRawFd;
        File::from_raw_fd(pair.child_fd_or_handle as _)
    };
    Ok((pair.parent_end, writer))
}

impl ChromiumPipes {
    pub fn new() -> Result<Self, ProcessGuardError> {
        let (child_read, parent_write) = pair()?;
        let (parent_read, child_write) = pair()?;
        Ok(Self {
            child_read,
            child_write,
            parent_read,
            parent_write,
        })
    }
}

impl CdpTransport {
    pub fn pipe(mut reader: File, mut writer: File) -> Result<Self, TransportError> {
        let receiver = Receiver::default();
        let (tx, rx) = std::sync::mpsc::sync_channel::<(u64, Vec<u8>)>(8);
        let sink = receiver.clone();
        thread::Builder::new()
            .name("preview-cdp-write".into())
            .spawn(move || {
                for (id, frame) in rx {
                    if !sink.0.lock().pending.contains_key(&id) {
                        continue;
                    }
                    if writer.write_all(&frame).is_err() {
                        break;
                    }
                }
                sink.disconnect();
            })?;
        let sink = receiver.clone();
        thread::Builder::new()
            .name("preview-cdp-read".into())
            .spawn(move || {
                let mut codec = CdpPipeFramer::default();
                let mut buf = [0u8; 16384];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            let mut valid = true;
                            let framed = codec.push(&buf[..n], |s| {
                                if valid {
                                    valid = parse(s).and_then(|msg| sink.message(msg)).is_ok();
                                }
                            });
                            if !valid || framed.is_err() || sink.0.lock().closed {
                                break;
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
                sink.disconnect();
            })?;
        Ok(Self {
            backend: Backend::Pipe(tx),
            receiver,
        })
    }
}

/// The desktop launcher owns process lifetime, sandbox setup and the inheritance allowlist.
pub struct PipeLaunch {
    pub switch: &'static str,
    pub read: (i32, File),
    pub write: (i32, File),
}

impl CdpTransport {
    pub fn launch<C>(
        spawn: impl FnOnce(PipeLaunch) -> Result<C, TransportError>,
    ) -> Result<(Self, C), TransportError> {
        let ChromiumPipes {
            parent_read,
            parent_write,
            child_read,
            child_write,
        } = ChromiumPipes::new().map_err(|e| TransportError::Io(std::io::Error::other(e)))?;
        let transport = Self::pipe(parent_read, parent_write)?;
        let child = spawn(PipeLaunch {
            switch: PIPE_SWITCH,
            read: (CHILD_READ_FD, child_read),
            write: (CHILD_WRITE_FD, child_write),
        })?;
        Ok((transport, child))
    }
}

#[cfg(target_os = "linux")]
impl PipeLaunch {
    /// Use private CLOEXEC duplicates so fd 3 and 4 may already be occupied in either order.
    pub fn configure(self, command: &mut std::process::Command) -> std::io::Result<()> {
        use std::os::{
            fd::{AsRawFd, FromRawFd, OwnedFd},
            unix::process::CommandExt,
        };
        unsafe extern "C" {
            fn fcntl(fd: i32, cmd: i32, ...) -> i32;
            fn dup2(old: i32, new: i32) -> i32;
        }
        fn duplicate(file: &File) -> std::io::Result<OwnedFd> {
            const F_DUPFD_CLOEXEC: i32 = 1030;
            // SAFETY: the source is borrowed live, and on success fcntl transfers a fresh fd.
            let raw = unsafe { fcntl(file.as_raw_fd(), F_DUPFD_CLOEXEC, 5i32) };
            if raw < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(unsafe { OwnedFd::from_raw_fd(raw) })
        }
        let read = duplicate(&self.read.1)?;
        let write = duplicate(&self.write.1)?;
        command.arg(PIPE_SWITCH);
        // SAFETY: the child only performs async-signal-safe dup2 calls on captured descriptors.
        unsafe {
            command.pre_exec(move || {
                if dup2(read.as_raw_fd(), CHILD_READ_FD) < 0
                    || dup2(write.as_raw_fd(), CHILD_WRITE_FD) < 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok(())
    }
}

/// Parses a Win32 HANDLE encoded as JSON u64, decimal string, or `0x`-prefixed hex string.
pub fn parse_win32_handle(value: &Value) -> Option<u64> {
    let raw = match value {
        Value::Number(n) => n.as_u64()?,
        Value::String(s) => {
            let trimmed = s.trim();
            if let Some(hex) = trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")) {
                u64::from_str_radix(hex, 16).ok()?
            } else {
                trimmed.parse::<u64>().ok()?
            }
        }
        _ => return None,
    };
    (raw != 0 && raw != u64::MAX).then_some(raw)
}

