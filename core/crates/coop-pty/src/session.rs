//! PTY sessions backed by native ConPTY on Windows and portable-pty elsewhere.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use parking_lot::Mutex;
use portable_pty::{Child, PtySize};
#[cfg(not(windows))]
use portable_pty::{CommandBuilder, native_pty_system};

use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, watch};

use crate::PtyError;
pub use crate::closed::{ClosedTerminals, DEFAULT_CLOSED_RING_CAPACITY, TerminalSessionKey};
use crate::history::{
    BoundedTerminalHistory, DEFAULT_HISTORY_BYTE_LIMIT, DEFAULT_HISTORY_LINE_LIMIT,
    VtHistorySanitizer,
};
use crate::live_output::{LiveOutput, OUTPUT_RESERVE_TIMEOUT, READER_BUFFER_BYTES, ReserveOutcome};
use crate::shell_resolver::{ShellCandidate, resolve_shell_candidates, terminal_environment};
use crate::window::MAX_PENDING_CHUNKS;

#[cfg(windows)]
#[path = "conpty.rs"]
mod conpty;
#[cfg(windows)]
use conpty::{Console as Master, spawn_candidate};
#[cfg(not(windows))]
type Master = Box<dyn portable_pty::MasterPty + Send>;

pub const DEFAULT_OPEN_COLS: u16 = 120;
pub const DEFAULT_OPEN_ROWS: u16 = 30;
pub const MAX_TERMINAL_COLS: u16 = 1_000;
pub const MAX_TERMINAL_ROWS: u16 = 500;
pub const MAX_TERMINAL_ID_LEN: usize = 128;
pub const MAX_WRITE_BYTES: usize = 65_536;
pub const DEFAULT_MAX_RETAINED_INACTIVE_SESSIONS: usize = 128;

#[derive(Debug, Clone)]
pub struct PtySessionConfig {
    pub cols: u16,
    pub rows: u16,
    pub cwd: Option<PathBuf>,
    pub configured_shell: Option<String>,
    pub requested_shell: Option<String>,
    pub env_overrides: Vec<(String, String)>,
    pub history_line_limit: usize,
    pub history_byte_limit: usize,
}

impl Default for PtySessionConfig {
    fn default() -> Self {
        Self {
            cols: DEFAULT_OPEN_COLS,
            rows: DEFAULT_OPEN_ROWS,
            cwd: None,
            configured_shell: None,
            requested_shell: None,
            env_overrides: Vec::new(),
            history_line_limit: DEFAULT_HISTORY_LINE_LIMIT,
            history_byte_limit: DEFAULT_HISTORY_BYTE_LIMIT,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtyHandle {
    pub key: TerminalSessionKey,
    pub pid: Option<u32>,
    pub cols: u16,
    pub rows: u16,
    pub shell: String,
    pub is_alive: bool,
    pub exit_code: Option<u32>,
}

struct SessionInner {
    workers: Mutex<Vec<std::thread::JoinHandle<()>>>,
    key: TerminalSessionKey,
    pid: Option<u32>,
    shell: String,
    cols: Mutex<u16>,
    rows: Mutex<u16>,
    master: Mutex<Option<Master>>,
    writer: Mutex<Option<Box<dyn Write + Send>>>,
    child: Mutex<Option<Box<dyn Child + Send + Sync>>>,
    #[cfg(windows)]
    killer: Mutex<Option<Box<dyn portable_pty::ChildKiller + Send + Sync>>>,
    history: Mutex<BoundedTerminalHistory>,
    alive: AtomicBool,
    exit_code: Mutex<Option<u32>>,
    last_active_ms: Mutex<u64>,
    output_tx: Mutex<Option<broadcast::Sender<Bytes>>>,
    output: Arc<LiveOutput>,
}

impl SessionInner {
    fn subscribe(&self) -> broadcast::Receiver<Bytes> {
        self.output_tx
            .lock()
            .as_ref()
            .map_or_else(|| broadcast::channel(1).1, broadcast::Sender::subscribe)
    }

    fn handle(&self) -> PtyHandle {
        PtyHandle {
            key: self.key.clone(),
            pid: self.pid,
            cols: *self.cols.lock(),
            rows: *self.rows.lock(),
            shell: self.shell.clone(),
            is_alive: self.alive.load(Ordering::Acquire),
            exit_code: *self.exit_code.lock(),
        }
    }

    fn touch(&self) {
        *self.last_active_ms.lock() = now_unix_ms();
    }
}

struct PoolState {
    admission: Option<std::sync::mpsc::Sender<()>>,
    sessions: HashMap<TerminalSessionKey, Arc<SessionInner>>,
    closed: ClosedTerminals,
    max_retained_inactive: usize,
}

impl PoolState {
    fn insert_live(&mut self, session: Arc<SessionInner>, active: &mut usize) {
        self.sessions.insert(session.key.clone(), session);
        *active += 1;
    }

    fn remove(
        &mut self,
        key: &TerminalSessionKey,
        active: &mut usize,
    ) -> Option<Arc<SessionInner>> {
        let session = self.sessions.remove(key)?;
        if session.alive.load(Ordering::Acquire) {
            *active -= 1;
        }
        Some(session)
    }

    fn evict_inactive(&mut self) -> Vec<Arc<SessionInner>> {
        let mut inactive: Vec<(u64, TerminalSessionKey)> = self
            .sessions
            .iter()
            .filter(|(_, s)| !s.alive.load(Ordering::Acquire))
            .map(|(k, s)| (*s.last_active_ms.lock(), k.clone()))
            .collect();
        if inactive.len() <= self.max_retained_inactive {
            return Vec::new();
        }
        inactive.sort_by_key(|(ts, _)| *ts);
        let excess = inactive.len() - self.max_retained_inactive;
        let mut evicted = Vec::with_capacity(excess);
        for (_, key) in inactive.into_iter().take(excess) {
            if let Some(session) = self.sessions.remove(&key) {
                evicted.push(session);
            }
        }
        evicted
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

struct SharedPool {
    state: Mutex<PoolState>,
    active: watch::Sender<usize>,
}

impl SharedPool {
    // Take the watch write lock first, so a subscriber borrowing the count can
    // inspect the pool without blocking a publisher that holds the pool lock.
    fn update<R>(&self, change: impl FnOnce(&mut PoolState, &mut usize) -> R) -> R {
        let mut result = None;
        self.active.send_if_modified(|active| {
            let before = *active;
            result = Some(change(&mut self.state.lock(), active));
            before != *active
        });
        let Some(result) = result else {
            unreachable!("send_if_modified always calls its closure");
        };
        result
    }
}

/// Thread-safe PTY session pool enforcing closed tombstones and inactive retention.
#[derive(Clone)]
pub struct PtySessionPool {
    shared: Arc<SharedPool>,
    drained: Arc<shutdown::PoolDrain>,
}

impl Default for PtySessionPool {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_RETAINED_INACTIVE_SESSIONS)
    }
}

impl PtySessionPool {
    pub fn new(max_retained_inactive: usize) -> Self {
        let (admission, drained) = std::sync::mpsc::channel();
        let shared = Arc::new(SharedPool {
            active: watch::Sender::new(0),
            state: Mutex::new(PoolState {
                admission: Some(admission),
                sessions: HashMap::new(),
                closed: ClosedTerminals::default(),
                max_retained_inactive: max_retained_inactive.max(1),
            }),
        });
        Self {
            drained: Arc::new(shutdown::PoolDrain {
                receiver: Mutex::new(drained),
                #[cfg(windows)]
                shared: Arc::clone(&shared),
            }),
            shared,
        }
    }

    pub fn is_closed_tombstone(&self, thread_id: &str, terminal_id: &str) -> bool {
        self.shared.state.lock().closed.has(thread_id, terminal_id)
    }

    pub fn reopen(
        &self,
        thread_id: &str,
        terminal_id: &str,
        config: PtySessionConfig,
    ) -> Result<PtyHandle, PtyError> {
        self.shared
            .state
            .lock()
            .closed
            .reopen(thread_id, terminal_id);
        self.open(thread_id, terminal_id, config)
    }

    pub fn open(
        &self,
        thread_id: &str,
        terminal_id: &str,
        config: PtySessionConfig,
    ) -> Result<PtyHandle, PtyError> {
        validate_terminal_id(terminal_id)?;
        validate_dimensions(config.cols, config.rows)?;
        let key = TerminalSessionKey::new(thread_id, terminal_id);
        let _opening = {
            let state = self.shared.state.lock();
            if state.closed.has(thread_id, terminal_id) {
                return Err(PtyError::ClosedTombstone {
                    thread_id: thread_id.to_string(),
                    terminal_id: terminal_id.to_string(),
                });
            }
            if let Some(existing) = state.sessions.get(&key) {
                return Ok(existing.handle());
            }
            state
                .admission
                .clone()
                .ok_or_else(|| PtyError::SessionClosed {
                    thread_id: thread_id.to_owned(),
                    terminal_id: terminal_id.to_owned(),
                })?
        };

        let (session, reader) = spawn_session(key, &config)?;
        let handle = session.handle();
        let mut admitted = false;
        let result = self.shared.update(|state, active| {
            if state.admission.is_none() || state.closed.has(thread_id, terminal_id) {
                return Err(PtyError::ClosedTombstone {
                    thread_id: thread_id.to_string(),
                    terminal_id: terminal_id.to_string(),
                });
            }
            if let Some(existing) = state.sessions.get(&session.key) {
                return Ok(existing.handle());
            }
            // Even an immediate EOF must wait for this insertion to commit.
            spawn_reader_thread(Arc::clone(&self.shared), Arc::clone(&session), reader)?;
            state.insert_live(Arc::clone(&session), active);
            admitted = true;
            Ok(handle)
        });
        if !admitted {
            session.close_removed();
        }
        result
    }

    pub fn write_input(
        &self,
        thread_id: &str,
        terminal_id: &str,
        data: &[u8],
    ) -> Result<(), PtyError> {
        if data.is_empty() || data.len() > MAX_WRITE_BYTES {
            return Err(PtyError::InvalidWrite { len: data.len() });
        }
        let session = self.lookup(thread_id, terminal_id)?;
        let mut guard = session.writer.lock();
        let writer = guard.as_mut().ok_or_else(|| PtyError::SessionClosed {
            thread_id: thread_id.to_string(),
            terminal_id: terminal_id.to_string(),
        })?;
        writer
            .write_all(data)
            .and_then(|()| writer.flush())
            .map_err(|err| PtyError::Io {
                reason: err.to_string(),
            })?;
        session.touch();
        Ok(())
    }

    pub fn resize(
        &self,
        thread_id: &str,
        terminal_id: &str,
        cols: u16,
        rows: u16,
    ) -> Result<(), PtyError> {
        validate_dimensions(cols, rows)?;
        let session = self.lookup(thread_id, terminal_id)?;
        let guard = session.master.lock();
        let master = guard.as_ref().ok_or_else(|| PtyError::SessionClosed {
            thread_id: thread_id.to_string(),
            terminal_id: terminal_id.to_string(),
        })?;
        master
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|err| PtyError::ResizeFailed {
                reason: err.to_string(),
            })?;
        *session.cols.lock() = cols;
        *session.rows.lock() = rows;
        session.touch();
        Ok(())
    }

    pub fn close(&self, thread_id: &str, terminal_id: &str) -> Result<(), PtyError> {
        let key = TerminalSessionKey::new(thread_id, terminal_id);
        let (removed, _closing) = self.shared.update(|state, active| {
            state.closed.add(thread_id, terminal_id);
            (state.remove(&key, active), state.admission.clone())
        });
        if let Some(session) = removed {
            session.close_removed();
        }
        Ok(())
    }

    pub fn mark_thread_deleted(&self, thread_id: &str) {
        let mut to_kill = Vec::new();
        let _closing = self.shared.update(|state, active| {
            state.closed.mark_thread_deleted(thread_id);
            let keys: Vec<TerminalSessionKey> = state
                .sessions
                .keys()
                .filter(|k| k.thread_id == thread_id)
                .cloned()
                .collect();
            for key in keys {
                if let Some(session) = state.remove(&key, active) {
                    to_kill.push(session);
                }
            }
            state.admission.clone()
        });
        for session in to_kill {
            session.close_removed();
        }
    }

    pub fn get(&self, thread_id: &str, terminal_id: &str) -> Option<PtyHandle> {
        let key = TerminalSessionKey::new(thread_id, terminal_id);
        let state = self.shared.state.lock();
        state.sessions.get(&key).map(|s| s.handle())
    }

    pub fn history_snapshot(
        &self,
        thread_id: &str,
        terminal_id: &str,
    ) -> Result<Vec<u8>, PtyError> {
        let session = self.lookup(thread_id, terminal_id)?;
        let snapshot = session.history.lock().snapshot_bytes();
        Ok(snapshot)
    }

    pub fn subscribe_output(
        &self,
        thread_id: &str,
        terminal_id: &str,
    ) -> Result<broadcast::Receiver<Bytes>, PtyError> {
        let session = self.lookup(thread_id, terminal_id)?;
        Ok(session.subscribe())
    }

    pub fn subscribe_with_history(
        &self,
        thread_id: &str,
        terminal_id: &str,
    ) -> Result<(PtyHandle, Vec<u8>, broadcast::Receiver<Bytes>), PtyError> {
        let session = self.lookup(thread_id, terminal_id)?;
        // The reader publishes under this same lock, so the snapshot and cursor never overlap.
        let history = session.history.lock();
        Ok((
            session.handle(),
            history.snapshot_bytes(),
            session.subscribe(),
        ))
    }

    pub fn session_count(&self) -> usize {
        self.shared.state.lock().sessions.len()
    }

    pub fn active_count(&self) -> usize {
        *self.shared.active.borrow()
    }

    /// Reports live sessions across all clones, excluding retained history.
    /// Copy the value and release the watch borrow before changing the pool or awaiting.
    pub fn subscribe_active(&self) -> watch::Receiver<usize> {
        self.shared.active.subscribe()
    }

    fn lookup(&self, thread_id: &str, terminal_id: &str) -> Result<Arc<SessionInner>, PtyError> {
        let key = TerminalSessionKey::new(thread_id, terminal_id);
        self.shared
            .state
            .lock()
            .sessions
            .get(&key)
            .cloned()
            .ok_or_else(|| PtyError::SessionNotFound {
                thread_id: thread_id.to_string(),
                terminal_id: terminal_id.to_string(),
            })
    }
}

fn validate_terminal_id(terminal_id: &str) -> Result<(), PtyError> {
    if terminal_id.is_empty() || terminal_id.len() > MAX_TERMINAL_ID_LEN {
        return Err(PtyError::InvalidTerminalId {
            reason: format!(
                "terminal id length {} out of 1..={MAX_TERMINAL_ID_LEN}",
                terminal_id.len()
            ),
        });
    }
    Ok(())
}

fn validate_dimensions(cols: u16, rows: u16) -> Result<(), PtyError> {
    if cols == 0 || cols > MAX_TERMINAL_COLS || rows == 0 || rows > MAX_TERMINAL_ROWS {
        return Err(PtyError::InvalidDimensions { cols, rows });
    }
    Ok(())
}

struct Spawned {
    master: Master,
    child: Box<dyn Child + Send + Sync>,
    reader: Box<dyn Read + Send>,
    writer: Box<dyn Write + Send>,
}

#[cfg(not(windows))]
fn spawn_candidate(
    candidate: &ShellCandidate,
    config: &PtySessionConfig,
    env: &std::collections::BTreeMap<String, String>,
) -> Result<Spawned, String> {
    let size = PtySize {
        rows: config.rows,
        cols: config.cols,
        pixel_width: 0,
        pixel_height: 0,
    };
    let pair = native_pty_system()
        .openpty(size)
        .map_err(|e| e.to_string())?;
    let mut cmd = CommandBuilder::new(&candidate.shell);
    cmd.args(&candidate.args);
    cmd.env_clear();
    for (k, v) in env {
        cmd.env(k, v);
    }
    if let Some(cwd) = &config.cwd {
        cmd.cwd(cwd);
    }
    // Acquire both ends before spawning so a pipe failure cannot orphan a running child.
    let reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
    let writer = pair.master.take_writer().map_err(|e| e.to_string())?;
    let child = pair.slave.spawn_command(cmd).map_err(|e| e.to_string())?;
    Ok(Spawned {
        master: pair.master,
        child,
        reader,
        writer,
    })
}

fn spawn_session(
    key: TerminalSessionKey,
    config: &PtySessionConfig,
) -> Result<(Arc<SessionInner>, Box<dyn Read + Send>), PtyError> {
    let candidates = resolve_shell_candidates(
        config.configured_shell.as_deref(),
        config.requested_shell.as_deref(),
    );
    if candidates.is_empty() {
        return Err(PtyError::SpawnFailed {
            reason: "no shell candidates resolved".to_string(),
        });
    }

    let env = terminal_environment(&config.env_overrides);
    let mut last_err = String::from("no shell candidate attempted");

    for candidate in candidates {
        let Spawned {
            master,
            child,
            reader,
            writer,
        } = match spawn_candidate(&candidate, config, &env) {
            Ok(spawned) => spawned,
            Err(err) => {
                last_err = format!("{}: {err}", candidate.shell);
                continue;
            }
        };
        let (output_tx, _) = broadcast::channel(MAX_PENDING_CHUNKS);
        let pid = child.process_id();
        let inner = Arc::new(SessionInner {
            workers: Mutex::default(),
            #[cfg(windows)]
            killer: Mutex::new(Some(child.clone_killer())),
            key,
            pid,
            shell: candidate.shell,
            cols: Mutex::new(config.cols),
            rows: Mutex::new(config.rows),
            master: Mutex::new(Some(master)),
            writer: Mutex::new(Some(writer)),
            child: Mutex::new(Some(child)),
            history: Mutex::new(BoundedTerminalHistory::new(
                config.history_line_limit,
                config.history_byte_limit,
            )),
            alive: AtomicBool::new(true),
            exit_code: Mutex::new(None),
            last_active_ms: Mutex::new(now_unix_ms()),
            output_tx: Mutex::new(Some(output_tx)),
            output: Arc::default(),
        });
        return Ok((inner, reader));
    }

    Err(PtyError::SpawnFailed { reason: last_err })
}

#[path = "session_reader.rs"]
mod session_reader;
use session_reader::spawn_reader_thread;

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;

#[path = "shutdown.rs"]
mod shutdown;
