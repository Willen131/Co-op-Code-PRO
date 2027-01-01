//! Non-blocking cold-boot orphan watermark, lazy per-thread fence, and deferred background sweep.
//! Pre-boot recovery never kills post-boot runs; zero full-table scans before ServerReady.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use coop_sqlite::{SqliteError, SqliteKernel};
use parking_lot::Mutex;
use rusqlite::Connection;

use super::sweep::run_fenced_sweep_cancellable;
use crate::event_sink::{CommitCommandResult, EventSink};

/// All 7 partial covering indexes required for zero-SCAN global orphan recovery.
pub const RECOVERY_PARTIAL_INDEXES: &[&str] = &[
    "idx_v2_recovery_runs",
    "idx_v2_recovery_run_attempts",
    "idx_v2_recovery_turn_items_compaction",
    "idx_v2_recovery_subagents_native",
    "idx_v2_recovery_outbox_transient",
    "idx_v2_recovery_provider_threads",
    "idx_v2_recovery_provider_sessions",
];

const OUTBOX_BOOT_INDEXES: &[&str] = &[
    "idx_outbox_active_cover",
    "orchestration_v2_effect_outbox_claim_idx",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootRecoveryMode {
    SynchronousIndexed,
    DeferredWatermark,
}

#[derive(Default)]
struct FenceSets {
    settled_threads: HashSet<String>,
    live_run_ids: HashSet<String>,
    live_effect_ids: HashSet<String>,
    live_provider_thread_ids: HashSet<String>,
    live_provider_session_ids: HashSet<String>,
}

pub(super) struct BootRecoveryFence {
    id: u64,
    boot_max_sequence: i64,
    pub(super) boot_max_outbox_rowid: i64,
    completed: AtomicBool,
    state: Mutex<FenceSets>,
    pub(super) publisher: Mutex<Weak<crate::event_sink::EventSink>>,
    done_notify: tokio::sync::Notify,
}

static NEXT_FENCE_ID: AtomicU64 = AtomicU64::new(1);
static ACTIVE_DEFERRED_FENCES: AtomicUsize = AtomicUsize::new(0);
static BOOT_FENCES: Mutex<Vec<(Weak<SqliteKernel>, Arc<BootRecoveryFence>)>> =
    Mutex::new(Vec::new());

impl BootRecoveryFence {
    fn new(boot_max_sequence: i64, boot_max_outbox_rowid: i64) -> Self {
        Self {
            id: NEXT_FENCE_ID.fetch_add(1, Ordering::Relaxed),
            boot_max_sequence,
            boot_max_outbox_rowid,
            completed: AtomicBool::new(false),
            state: Mutex::new(FenceSets::default()),
            publisher: Mutex::new(Weak::new()),
            done_notify: tokio::sync::Notify::new(),
        }
    }

    pub(super) fn boot_max_sequence(&self) -> i64 {
        self.boot_max_sequence
    }

    pub(super) fn is_completed(&self) -> bool {
        self.completed.load(Ordering::Acquire)
    }

    pub(super) fn mark_completed(&self) {
        if !self.completed.swap(true, Ordering::AcqRel) {
            ACTIVE_DEFERRED_FENCES.fetch_sub(1, Ordering::AcqRel);
            let mut list = BOOT_FENCES.lock();
            list.retain(|(weak, entry)| weak.strong_count() > 0 && entry.id != self.id);
            drop(list);
            self.done_notify.notify_waiters();
        }
    }

    pub(super) fn is_thread_settled(&self, tid: &str) -> bool {
        self.state.lock().settled_threads.contains(tid)
    }

    pub(super) fn mark_thread_settled(&self, tid: &str) {
        self.state.lock().settled_threads.insert(tid.to_owned());
    }

    pub(super) fn is_live_run(&self, run_id: &str) -> bool {
        self.state.lock().live_run_ids.contains(run_id)
    }

    pub(super) fn is_live_effect(&self, effect_id: &str) -> bool {
        self.state.lock().live_effect_ids.contains(effect_id)
    }

    pub(super) fn is_live_provider_thread(&self, pt_id: &str) -> bool {
        self.state.lock().live_provider_thread_ids.contains(pt_id)
    }

    pub(super) fn is_live_provider_session(&self, ps_id: &str) -> bool {
        self.state.lock().live_provider_session_ids.contains(ps_id)
    }

    pub(super) fn record_live_commit(&self, result: &CommitCommandResult, effects: Vec<String>) {
        if !result.committed || self.is_completed() {
            return;
        }
        let mut guard = self.state.lock();
        guard.live_effect_ids.extend(effects);
        for id in &result.cancelled_effect_ids {
            guard.live_effect_ids.remove(id);
        }
        for row in &result.events {
            let ev = &row.event;
            if let Some(run_id) = ev.base.run_id.as_deref() {
                guard.live_run_ids.insert(run_id.to_owned());
            }
            match ev.event_type.as_str() {
                "run.created" | "run.updated" => {
                    if let Some(id) = ev.payload["id"].as_str() {
                        guard.live_run_ids.insert(id.to_owned());
                    }
                }
                "provider-thread.updated" => {
                    if let Some(id) = ev.payload["id"].as_str() {
                        guard.live_provider_thread_ids.insert(id.to_owned());
                    }
                }
                "provider-session.updated" => {
                    if let Some(id) = ev.payload["id"].as_str() {
                        guard.live_provider_session_ids.insert(id.to_owned());
                    }
                }
                _ => {}
            }
        }
    }
}

impl Drop for BootRecoveryFence {
    fn drop(&mut self) {
        if !self.completed.swap(true, Ordering::AcqRel) {
            ACTIVE_DEFERRED_FENCES.fetch_sub(1, Ordering::AcqRel);
            self.done_notify.notify_waiters();
        }
    }
}

fn register_fence(kernel: &Arc<SqliteKernel>, fence: &Arc<BootRecoveryFence>) {
    let weak_new = Arc::downgrade(kernel);
    let mut replaced = Vec::new();
    {
        let mut list = BOOT_FENCES.lock();
        list.retain(|(weak, entry)| {
            if weak.strong_count() == 0 {
                return false;
            }
            if Weak::ptr_eq(weak, &weak_new) {
                replaced.push(Arc::clone(entry));
                return false;
            }
            true
        });
        list.push((weak_new, Arc::clone(fence)));
        ACTIVE_DEFERRED_FENCES.fetch_add(1, Ordering::AcqRel);
    }
    for old in replaced {
        old.mark_completed();
    }
}

pub(super) fn lookup_fence(kernel: &Arc<SqliteKernel>) -> Option<Arc<BootRecoveryFence>> {
    if ACTIVE_DEFERRED_FENCES.load(Ordering::Acquire) == 0 {
        return None;
    }
    let probe = Arc::downgrade(kernel);
    let mut list = BOOT_FENCES.lock();
    list.retain(|(weak, entry)| weak.strong_count() > 0 && !entry.is_completed());
    list.iter()
        .find(|(weak, _)| Weak::ptr_eq(weak, &probe))
        .map(|(_, entry)| Arc::clone(entry))
}

#[derive(Clone)]
pub struct BootRecoveryHandle {
    kernel: Arc<SqliteKernel>,
    fence: Option<Arc<BootRecoveryFence>>,
    mode: BootRecoveryMode,
    boot_max_sequence: i64,
    sync_settled_runs: usize,
}

impl BootRecoveryHandle {
    pub fn mode(&self) -> BootRecoveryMode {
        self.mode
    }

    pub fn boot_max_sequence(&self) -> i64 {
        self.boot_max_sequence
    }

    pub fn sync_settled_runs(&self) -> usize {
        self.sync_settled_runs
    }

    pub fn is_completed(&self) -> bool {
        self.fence.as_ref().is_none_or(|f| f.is_completed())
    }

    pub async fn wait_for_sweep(&self) {
        if let Some(fence) = &self.fence {
            let notified = fence.done_notify.notified();
            if !fence.is_completed() {
                notified.await;
            }
        }
    }

    pub fn run_deferred_sweep_now(&self) -> Result<usize, SqliteError> {
        let Some(fence) = &self.fence else {
            return Ok(0);
        };
        if fence.is_completed() {
            return Ok(0);
        }
        let cancel = AtomicBool::new(false);
        run_fenced_sweep_cancellable(&self.kernel, fence, &cancel)
    }

    pub fn spawn_deferred_sweep(
        &self,
        mut stop_rx: tokio::sync::watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<()> {
        let Some(fence) = self.fence.clone() else {
            return tokio::spawn(async {});
        };
        if fence.is_completed() {
            return tokio::spawn(async {});
        }
        let kernel = Arc::clone(&self.kernel);
        tokio::spawn(async move {
            let mut delay_ms = 100u64;
            loop {
                if *stop_rx.borrow() || fence.is_completed() {
                    return;
                }
                let ready = kernel.read(all_recovery_indexes_ready_db).unwrap_or(false);
                if ready || kernel.deferred_indexes_remaining() == 0 {
                    break;
                }
                tokio::select! {
                    changed = stop_rx.changed() => {
                        if changed.is_err() || *stop_rx.borrow() {
                            return;
                        }
                    }
                    () = tokio::time::sleep(Duration::from_millis(delay_ms)) => {
                        delay_ms = (delay_ms * 2).min(1_000);
                    }
                }
            }
            if *stop_rx.borrow() || fence.is_completed() {
                return;
            }
            let cancel = Arc::new(AtomicBool::new(false));
            let cancel_worker = Arc::clone(&cancel);
            let sweep_kernel = Arc::clone(&kernel);
            let sweep_fence = Arc::clone(&fence);
            let mut blocking = tokio::task::spawn_blocking(move || {
                run_fenced_sweep_cancellable(&sweep_kernel, &sweep_fence, &cancel_worker)
            });
            tokio::select! {
                res = &mut blocking => {
                    if let Ok(Err(err)) = res {
                        tracing::warn!(error = %err, "deferred orphan recovery sweep failed");
                    }
                }
                _ = stop_rx.changed() => {
                    cancel.store(true, Ordering::Release);
                    let _ = tokio::time::timeout(Duration::from_millis(100), blocking).await;
                }
            }
        })
    }
}

pub(super) fn all_recovery_indexes_ready_db(db: &Connection) -> Result<bool, SqliteError> {
    let quoted = RECOVERY_PARTIAL_INDEXES
        .iter()
        .map(|name| format!("'{name}'"))
        .collect::<Vec<_>>()
        .join(",");
    let count: usize = db.query_row(
        &format!("SELECT COUNT(*) FROM sqlite_schema WHERE type='index' AND name IN ({quoted})"),
        [],
        |r| r.get(0),
    )?;
    Ok(count == RECOVERY_PARTIAL_INDEXES.len()
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='index'
            AND name='orchestration_v2_projection_requests_recovery_idx')",
            [],
            |r| r.get::<_, bool>(0),
        )?)
}

fn outbox_boot_index_ready_db(db: &Connection) -> Result<bool, SqliteError> {
    let quoted = OUTBOX_BOOT_INDEXES
        .iter()
        .map(|name| format!("'{name}'"))
        .collect::<Vec<_>>()
        .join(",");
    let exists: bool = db.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='index' AND name IN ({quoted}))"
        ),
        [],
        |r| r.get(0),
    )?;
    Ok(exists)
}

pub(super) fn prepare_boot_recovery(
    kernel: &Arc<SqliteKernel>,
) -> Result<BootRecoveryHandle, SqliteError> {
    let (boot_max_sequence, boot_max_outbox_rowid, all_ready, has_outbox_idx) =
        kernel.read(|db| {
            let (seq, outbox): (i64, i64) = db.query_row(
                "SELECT (SELECT COALESCE(MAX(sequence), 0) FROM orchestration_events),
                    (SELECT COALESCE(MAX(rowid), 0) FROM orchestration_v2_effect_outbox)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            Ok((
                seq,
                outbox,
                all_recovery_indexes_ready_db(db)?,
                outbox_boot_index_ready_db(db)?,
            ))
        })?;
    if all_ready {
        let sync_settled_runs = EventSink::recover_orphaned_runs(kernel)?;
        return Ok(BootRecoveryHandle {
            kernel: Arc::clone(kernel),
            fence: None,
            mode: BootRecoveryMode::SynchronousIndexed,
            boot_max_sequence,
            sync_settled_runs,
        });
    }
    if has_outbox_idx {
        let dirty_outbox: bool = kernel.read(|db| {
            Ok(db.query_row(
                "SELECT EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox \
                 WHERE status IN ('pending','running'))",
                [],
                |r| r.get(0),
            )?)
        })?;
        if dirty_outbox {
            kernel.submit_write(|tx| {
                let now: String =
                    tx.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |r| {
                        r.get(0)
                    })?;
                super::steering::boot(tx, &now)?;
                super::recover_boot_outbox(tx, &now)
            })?;
        }
    }
    let fence = Arc::new(BootRecoveryFence::new(
        boot_max_sequence,
        boot_max_outbox_rowid,
    ));
    register_fence(kernel, &fence);
    Ok(BootRecoveryHandle {
        kernel: Arc::clone(kernel),
        fence: Some(fence),
        mode: BootRecoveryMode::DeferredWatermark,
        boot_max_sequence,
        sync_settled_runs: 0,
    })
}
