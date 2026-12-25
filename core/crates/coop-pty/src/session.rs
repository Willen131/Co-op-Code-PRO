//! `portable-pty` backed session pool with `ClosedTerminals` tombstones.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use parking_lot::Mutex;
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

pub use crate::closed::{ClosedTerminals, DEFAULT_CLOSED_RING_CAPACITY, TerminalSessionKey};
use crate::PtyError;
use crate::history::{
    BoundedTerminalHistory, DEFAULT_HISTORY_BYTE_LIMIT, DEFAULT_HISTORY_LINE_LIMIT,
    VtHistorySanitizer,
};
use crate::live_output::{LiveOutput, OUTPUT_RESERVE_TIMEOUT, READER_BUFFER_BYTES, ReserveOutcome};
use crate::shell_resolver::{resolve_shell_candidates, sanitize_terminal_env};
use crate::window::MAX_PENDING_CHUNKS;

pub const DEFAULT_OPEN_COLS: u16 = 120;
pub const DEFAULT_OPEN_ROWS: u16 = 30;
pub const MAX_TERMINAL_COLS: u16 = 1_000;
pub const MAX_TERMINAL_ROWS: u16 = 500;
pub const MAX_TERMINAL_ID_LEN: usize = 128;
pub const MAX_WRITE_BYTES: usize = 65_536;
pub const DEFAULT_MAX_RETAINED_INACTIVE_SESSIONS: usize = 128;
const EXIT_REAP_GRACE: Duration = Duration::from_millis(200);
const EXIT_REAP_POLL: Duration = Duration::from_millis(10);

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
    key: TerminalSessionKey,
    pid: Option<u32>,
    shell: String,
    cols: Mutex<u16>,
    rows: Mutex<u16>,
    master: Mutex<Option<Box<dyn MasterPty + Send>>>,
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
        self.output_tx.lock().as_ref().map_or_else(
            || broadcast::channel(1).1,
            broadcast::Sender::subscribe,
        )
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

    fn kill_and_release(&self) {
        self.output.close(&self.alive);
        self.output_tx.lock().take();
        #[cfg(windows)]
        {
            if let Some(mut killer) = self.killer.lock().take() {
                let _ = killer.kill();
            }
            let writer = self.writer.lock().take();
            let master = self.master.lock().take();
            let child = self.child.lock().take();
            if let Some(code) = release_handles(writer, master, child, Duration::ZERO) {
                let mut exit_guard = self.exit_code.lock();
                if exit_guard.is_none() {
                    *exit_guard = Some(code);
                }
            }
        }
        #[cfg(not(windows))]
        {
            // Terminate child before acquiring self.writer so a full PTY buffer blocking
            // write_all wakes with EIO and releases the writer lock instead of deadlocking.
            let child = self.child.lock().take();
            if let Some(code) = terminate_and_reap_child(child) {
                let mut exit_guard = self.exit_code.lock();
                if exit_guard.is_none() {
                    *exit_guard = Some(code);
                }
            }
            let writer = self.writer.lock().take();
            let master = self.master.lock().take();
            drop(writer);
            drop(master);
        }
    }

    fn reap_and_release_after_eof(&self) {
        let writer = self.writer.lock().take();
        let master = self.master.lock().take();
        #[cfg(windows)]
        if let Some(mut killer) = self.killer.lock().take() {
            let _ = killer.kill();
        }
        let child = self.child.lock().take();
        if let Some(code) = release_handles(writer, master, child, EXIT_REAP_GRACE) {
            *self.exit_code.lock() = Some(code);
        }
        self.touch();
        self.output.close(&self.alive);
        self.output_tx.lock().take();
    }
}

#[cfg(any(not(windows), test))]
fn terminate_and_reap_child(mut child: Option<Box<dyn Child + Send + Sync>>) -> Option<u32> {
    let mut c = child.take()?;
    if let Ok(Some(status)) = c.try_wait() {
        return Some(status.exit_code());
    }
    if let Err(_err) = c.kill() {
        // Child may already have exited between try_wait and kill.
    }
    c.wait().ok().map(|status| status.exit_code())
}

fn release_handles(
    writer: Option<Box<dyn Write + Send>>,
    master: Option<Box<dyn MasterPty + Send>>,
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

struct SpawnGuard {
    master: Option<Box<dyn MasterPty + Send>>,
    child: Option<Box<dyn Child + Send + Sync>>,
}

impl Drop for SpawnGuard {
    fn drop(&mut self) {
        if self.master.is_some() || self.child.is_some() {
            release_handles(None, self.master.take(), self.child.take(), Duration::ZERO);
        }
    }
}

struct PoolState {
    sessions: HashMap<TerminalSessionKey, Arc<SessionInner>>,
    closed: ClosedTerminals,
    max_retained_inactive: usize,
}

impl PoolState {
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

/// Thread-safe `portable-pty` session pool enforcing closed tombstones and inactive retention.
#[derive(Clone)]
pub struct PtySessionPool {
    state: Arc<Mutex<PoolState>>,
}

impl Default for PtySessionPool {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_RETAINED_INACTIVE_SESSIONS)
    }
}

impl PtySessionPool {
    pub fn new(max_retained_inactive: usize) -> Self {
        Self {
            state: Arc::new(Mutex::new(PoolState {
                sessions: HashMap::new(),
                closed: ClosedTerminals::default(),
                max_retained_inactive: max_retained_inactive.max(1),
            })),
        }
    }

    pub fn is_closed_tombstone(&self, thread_id: &str, terminal_id: &str) -> bool {
        self.state.lock().closed.has(thread_id, terminal_id)
    }

    pub fn reopen(&self, thread_id: &str, terminal_id: &str, config: PtySessionConfig) -> Result<PtyHandle, PtyError> {
        self.state.lock().closed.reopen(thread_id, terminal_id);
        self.open(thread_id, terminal_id, config)
    }

    pub fn open(&self, thread_id: &str, terminal_id: &str, config: PtySessionConfig) -> Result<PtyHandle, PtyError> {
        validate_terminal_id(terminal_id)?;
        validate_dimensions(config.cols, config.rows)?;
        let key = TerminalSessionKey::new(thread_id, terminal_id);
        {
            let state = self.state.lock();
            if state.closed.has(thread_id, terminal_id) {
                return Err(PtyError::ClosedTombstone {
                    thread_id: thread_id.to_string(),
                    terminal_id: terminal_id.to_string(),
                });
            }
            if let Some(existing) = state.sessions.get(&key) {
                return Ok(existing.handle());
            }
        }

        let (session, reader) = spawn_session(key.clone(), &config)?;
        let handle = session.handle();
        let mut state = self.state.lock();
        if state.closed.has(thread_id, terminal_id) {
            drop(state);
            drop(reader);
            session.kill_and_release();
            return Err(PtyError::ClosedTombstone {
                thread_id: thread_id.to_string(),
                terminal_id: terminal_id.to_string(),
            });
        }
        if let Some(existing) = state.sessions.get(&key) {
            let existing_handle = existing.handle();
            drop(state);
            drop(reader);
            session.kill_and_release();
            return Ok(existing_handle);
        }
        state.sessions.insert(key.clone(), Arc::clone(&session));
        let evicted = state.evict_inactive();
        drop(state);
        for old in evicted {
            old.kill_and_release();
        }
        if let Err(err) = spawn_reader_thread(Arc::clone(&self.state), Arc::clone(&session), reader) {
            let mut state = self.state.lock();
            if state
                .sessions
                .get(&key)
                .is_some_and(|current| Arc::ptr_eq(current, &session))
            {
                state.sessions.remove(&key);
            }
            drop(state);
            session.kill_and_release();
            return Err(err);
        }
        Ok(handle)
    }

    pub fn write_input(&self, thread_id: &str, terminal_id: &str, data: &[u8]) -> Result<(), PtyError> {
        if data.is_empty() || data.len() > MAX_WRITE_BYTES {
            return Err(PtyError::InvalidWrite { len: data.len() });
        }
        let session = self.lookup(thread_id, terminal_id)?;
        let mut guard = session.writer.lock();
        let writer = guard.as_mut().ok_or_else(|| PtyError::SessionClosed {
            thread_id: thread_id.to_string(),
            terminal_id: terminal_id.to_string(),
        })?;
        writer.write_all(data).and_then(|()| writer.flush()).map_err(|err| PtyError::Io {
            reason: err.to_string(),
        })?;
        session.touch();
        Ok(())
    }

    pub fn resize(&self, thread_id: &str, terminal_id: &str, cols: u16, rows: u16) -> Result<(), PtyError> {
        validate_dimensions(cols, rows)?;
        let session = self.lookup(thread_id, terminal_id)?;
        let guard = session.master.lock();
        let master = guard.as_ref().ok_or_else(|| PtyError::SessionClosed {
            thread_id: thread_id.to_string(),
            terminal_id: terminal_id.to_string(),
        })?;
        master
            .resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })
            .map_err(|err| PtyError::ResizeFailed { reason: err.to_string() })?;
        *session.cols.lock() = cols;
        *session.rows.lock() = rows;
        session.touch();
        Ok(())
    }

    pub fn close(&self, thread_id: &str, terminal_id: &str) -> Result<(), PtyError> {
        let key = TerminalSessionKey::new(thread_id, terminal_id);
        let removed = {
            let mut state = self.state.lock();
            state.closed.add(thread_id, terminal_id);
            state.sessions.remove(&key)
        };
        if let Some(session) = removed {
            session.kill_and_release();
        }
        Ok(())
    }

    pub fn mark_thread_deleted(&self, thread_id: &str) {
        let mut to_kill = Vec::new();
        {
            let mut state = self.state.lock();
            state.closed.mark_thread_deleted(thread_id);
            let keys: Vec<TerminalSessionKey> = state
                .sessions
                .keys()
                .filter(|k| k.thread_id == thread_id)
                .cloned()
                .collect();
            for key in keys {
                if let Some(session) = state.sessions.remove(&key) {
                    to_kill.push(session);
                }
            }
        }
        for session in to_kill {
            session.kill_and_release();
        }
    }

    pub fn get(&self, thread_id: &str, terminal_id: &str) -> Option<PtyHandle> {
        let key = TerminalSessionKey::new(thread_id, terminal_id);
        self.state.lock().sessions.get(&key).map(|s| s.handle())
    }

    pub fn history_snapshot(&self, thread_id: &str, terminal_id: &str) -> Result<Vec<u8>, PtyError> {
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
        Ok((session.handle(), history.snapshot_bytes(), session.subscribe()))
    }

    pub fn session_count(&self) -> usize {
        self.state.lock().sessions.len()
    }

    pub fn active_count(&self) -> usize {
        self.state
            .lock()
            .sessions
            .values()
            .filter(|s| s.alive.load(Ordering::Acquire))
            .count()
    }

    fn lookup(&self, thread_id: &str, terminal_id: &str) -> Result<Arc<SessionInner>, PtyError> {
        let key = TerminalSessionKey::new(thread_id, terminal_id);
        self.state.lock().sessions.get(&key).cloned().ok_or_else(|| PtyError::SessionNotFound {
            thread_id: thread_id.to_string(),
            terminal_id: terminal_id.to_string(),
        })
    }
}

fn validate_terminal_id(terminal_id: &str) -> Result<(), PtyError> {
    if terminal_id.is_empty() || terminal_id.len() > MAX_TERMINAL_ID_LEN {
        return Err(PtyError::InvalidTerminalId {
            reason: format!("terminal id length {} out of 1..={MAX_TERMINAL_ID_LEN}", terminal_id.len()),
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

fn spawn_session(
    key: TerminalSessionKey,
    config: &PtySessionConfig,
) -> Result<(Arc<SessionInner>, Box<dyn Read + Send>), PtyError> {
    let candidates = resolve_shell_candidates(
        config.configured_shell.as_deref(),
        config.requested_shell.as_deref(),
    );
    if candidates.is_empty() {
        return Err(PtyError::SpawnFailed { reason: "no shell candidates resolved".to_string() });
    }

    let mut env = sanitize_terminal_env(std::env::vars());
    env.entry("TERM".to_string()).or_insert_with(|| "xterm-256color".to_string());
    env.entry("COLORTERM".to_string()).or_insert_with(|| "truecolor".to_string());
    env.insert("TERM_PROGRAM".to_string(), "coop".to_string());
    for (k, v) in &config.env_overrides {
        env.insert(k.clone(), v.clone());
    }

    let pty_system = native_pty_system();
    let size = PtySize { rows: config.rows, cols: config.cols, pixel_width: 0, pixel_height: 0 };
    let mut last_err = String::from("no shell candidate attempted");

    for candidate in candidates {
        let pair = match pty_system.openpty(size) {
            Ok(pair) => pair,
            Err(err) => { last_err = err.to_string(); continue; }
        };
        let mut cmd = CommandBuilder::new(&candidate.shell);
        cmd.args(&candidate.args);
        cmd.env_clear();
        for (k, v) in &env { cmd.env(k, v); }
        if let Some(cwd) = &config.cwd { cmd.cwd(cwd); }
        let child = match pair.slave.spawn_command(cmd) {
            Ok(child) => child,
            Err(err) => { last_err = format!("{}: {err}", candidate.shell); continue; }
        };
        drop(pair.slave);
        let mut guard = SpawnGuard {
            master: Some(pair.master),
            child: Some(child),
        };
        let Some(master_ref) = guard.master.as_ref() else {
            return Err(PtyError::SpawnFailed { reason: "missing pty master handle".to_string() });
        };
        let reader = master_ref.try_clone_reader().map_err(|err| PtyError::SpawnFailed { reason: err.to_string() })?;
        let writer = master_ref.take_writer().map_err(|err| PtyError::SpawnFailed { reason: err.to_string() })?;
        // portable-pty enables INHERIT_CURSOR. A headless open has no renderer to answer the DSR.
        #[cfg(windows)]
        let writer = {
            let mut writer = writer;
            writer.write_all(b"\x1b[1;1R").map_err(|err| PtyError::SpawnFailed {
                reason: err.to_string(),
            })?;
            writer
        };
        let (output_tx, _) = broadcast::channel(MAX_PENDING_CHUNKS);
        let master = guard.master.take();
        let child = guard.child.take();
        let pid = child.as_ref().and_then(|c| c.process_id());
        let inner = Arc::new(SessionInner {
            #[cfg(windows)]
            killer: Mutex::new(child.as_ref().map(|child| child.clone_killer())),
            key, pid, shell: candidate.shell, cols: Mutex::new(config.cols), rows: Mutex::new(config.rows),
            master: Mutex::new(master), writer: Mutex::new(Some(writer)), child: Mutex::new(child),
            history: Mutex::new(BoundedTerminalHistory::new(config.history_line_limit, config.history_byte_limit)),
            alive: AtomicBool::new(true), exit_code: Mutex::new(None), last_active_ms: Mutex::new(now_unix_ms()),
            output_tx: Mutex::new(Some(output_tx)), output: Arc::default(),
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
