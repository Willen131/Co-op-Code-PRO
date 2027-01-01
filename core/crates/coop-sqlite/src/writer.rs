mod deferred_index;
mod idle;
mod outbox;
mod projects;
mod retention;
mod wal_checkpoint;

use crate::{GroupCommitPolicy, SqliteError, SqlitePragmas as Limits};
pub use deferred_index::DeferredIndexPolicy;
use deferred_index::{DeferredIndexScheduler, InterruptState};
use idle::{IdleAction, IdleMaintenance};
use parking_lot::Mutex;
use projects::ProjectChanges;
use rusqlite::{Connection, Savepoint, Transaction, TransactionBehavior};
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
    mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use wal_checkpoint::{CheckpointGate, WalCheckpoint};

const SQLITE_THREAD_STACK_BYTES: usize = 8 * 1024 * 1024;

type Outcome<T> = Result<T, SqliteError>;
pub type SavepointUnit = Box<dyn FnOnce(&Savepoint<'_>) -> Outcome<()> + Send>;

trait Job: Send {
    fn estimated_bytes(&self) -> usize;
    fn run(&mut self, tx: &mut Transaction<'_>) -> Outcome<usize>;
    fn finish(self: Box<Self>, commit: Outcome<()>);
}

struct Pending<T, F> {
    estimated_bytes: usize,
    job: Option<F>,
    value: Option<Outcome<T>>,
    reply: mpsc::Sender<Outcome<T>>,
}

fn rejected(reason: &str) -> SqliteError {
    SqliteError::WriteRejected {
        reason: reason.to_owned(),
    }
}

impl<T, F> Job for Pending<T, F>
where
    F: FnOnce(&mut Transaction<'_>) -> Outcome<T> + Send,
    T: Send,
{
    fn estimated_bytes(&self) -> usize {
        self.estimated_bytes
    }

    fn run(&mut self, tx: &mut Transaction<'_>) -> Outcome<usize> {
        let job = self
            .job
            .take()
            .ok_or_else(|| rejected("job already executed"))?;
        tx.execute_batch("SAVEPOINT coop_unit")?;
        let result = match catch_unwind(AssertUnwindSafe(|| job(tx))) {
            Ok(value) => value,
            Err(_) => Err(rejected("writer callback panicked")),
        };
        if result.is_err() {
            tx.execute_batch("ROLLBACK TO coop_unit")?;
        }
        tx.execute_batch("RELEASE coop_unit")?;
        let bytes = if result.is_ok() {
            self.estimated_bytes
        } else {
            0
        };
        self.value = Some(result);
        Ok(bytes)
    }

    fn finish(self: Box<Self>, commit: Outcome<()>) {
        let Self { value, reply, .. } = *self;
        let result = commit.and_then(|()| value.ok_or_else(|| rejected("missing job result"))?);
        let _ = reply.send(result);
    }
}

type Jobs = VecDeque<Box<dyn Job>>;

fn pending<T, F>(estimated_bytes: usize, job: F) -> (Box<dyn Job>, Receiver<Outcome<T>>)
where
    F: FnOnce(&mut Transaction<'_>) -> Outcome<T> + Send + 'static,
    T: Send + 'static,
{
    let (reply, result) = mpsc::channel();
    (
        Box::new(Pending {
            estimated_bytes,
            job: Some(job),
            value: None,
            reply,
        }),
        result,
    )
}

enum Work {
    Writes(Jobs),
    FinishStartup(mpsc::Sender<()>),
    Compact(mpsc::Sender<Outcome<u32>>),
    FlushIndexes(mpsc::Sender<Outcome<usize>>),
}

pub(crate) struct Writer {
    projects: ProjectChanges,
    sender: Mutex<Option<SyncSender<Work>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
    interrupt: Arc<Mutex<InterruptState>>,
    checkpoint: Arc<CheckpointGate>,
    pending_indexes: Arc<AtomicUsize>,
    id: thread::ThreadId,
}

impl Writer {
    pub fn start(
        db: Connection,
        defer_indexes: bool,
        index_policy: DeferredIndexPolicy,
    ) -> Outcome<Self> {
        // Only the background connection may perform high-water checkpoints.
        db.pragma_update(None, "wal_autocheckpoint", 0)?;
        let (sender, queue) = mpsc::sync_channel(GroupCommitPolicy::default().max_queued);
        let initial_pending = if defer_indexes {
            crate::migrations::covering_index_statements().len()
        } else {
            0
        };
        let interrupt = Arc::new(Mutex::new(InterruptState {
            closing: false,
            building_index: false,
            preemptible: false,
            preempted: false,
            handle: db.get_interrupt_handle(),
        }));
        let pending_indexes = Arc::new(AtomicUsize::new(initial_pending));
        let worker_interrupt = Arc::clone(&interrupt);
        let worker_pending = Arc::clone(&pending_indexes);
        let checkpoint = Arc::new(CheckpointGate::default());
        let worker_checkpoint = Arc::clone(&checkpoint);
        let projects = ProjectChanges::observe(&db)?;
        let worker_projects = projects.clone();
        let handle = thread::Builder::new()
            .name("coop-sqlite-writer".into())
            .stack_size(SQLITE_THREAD_STACK_BYTES)
            .spawn(move || {
                serve(
                    db,
                    queue,
                    DeferredIndexScheduler::new(defer_indexes, index_policy, Instant::now()),
                    worker_projects,
                    worker_interrupt,
                    worker_pending,
                    worker_checkpoint,
                );
            })?;
        Ok(Self {
            projects,
            id: handle.thread().id(),
            thread: Mutex::new(Some(handle)),
            sender: Mutex::new(Some(sender)),
            interrupt,
            checkpoint,
            pending_indexes,
        })
    }

    pub fn project_generation(&self) -> u64 {
        self.projects.generation()
    }

    pub fn deferred_indexes_remaining(&self) -> usize {
        self.pending_indexes.load(Ordering::Acquire)
    }

    pub(crate) fn finish_startup(&self) -> Outcome<()> {
        let (reply, result) = mpsc::channel();
        self.send(Work::FinishStartup(reply))?;
        result.recv().map_err(|_| SqliteError::ShuttingDown)
    }

    pub fn flush_deferred_indexes(&self) -> Outcome<usize> {
        let (reply, result) = mpsc::channel();
        self.send(Work::FlushIndexes(reply))?;
        result.recv().map_err(|_| SqliteError::ShuttingDown)?
    }

    fn enqueue(&self, jobs: Jobs) -> Outcome<()> {
        self.send(Work::Writes(jobs))
    }

    pub(crate) fn compact(&self) -> Outcome<u32> {
        let (reply, result) = mpsc::channel();
        self.send(Work::Compact(reply))?;
        result.recv().map_err(|_| SqliteError::ShuttingDown)?
    }

    fn send(&self, jobs: Work) -> Outcome<()> {
        if self.is_current() {
            return Err(rejected("writer callback cannot submit nested work"));
        }
        let sender = self
            .sender
            .lock()
            .clone()
            .ok_or(SqliteError::ShuttingDown)?;
        self.checkpoint.submitted();
        self.preempt_index_build();
        let sent = sender.send(jobs).map_err(|_| SqliteError::ShuttingDown);
        if sent.is_ok() {
            self.preempt_index_build();
        } else {
            self.checkpoint.submission_failed();
        }
        sent
    }

    fn preempt_index_build(&self) {
        let mut state = self.interrupt.lock();
        if !state.closing && state.building_index && state.preemptible {
            state.preempted = true;
            state.handle.interrupt();
        }
    }

    pub fn is_current(&self) -> bool {
        self.id == thread::current().id()
    }

    #[cfg(test)]
    pub fn submit<T, F>(&self, job: F) -> Outcome<T>
    where
        F: FnOnce(&Transaction<'_>) -> Outcome<T> + Send + 'static,
        T: Send + 'static,
    {
        self.submit_sized(0, job)
    }

    pub fn submit_sized<T, F>(&self, estimated_bytes: usize, job: F) -> Outcome<T>
    where
        F: FnOnce(&Transaction<'_>) -> Outcome<T> + Send + 'static,
        T: Send + 'static,
    {
        let (work, result) = pending(estimated_bytes, move |tx| job(tx));
        self.enqueue(VecDeque::from([work]))?;
        result.recv().map_err(|_| SqliteError::ShuttingDown)?
    }

    pub fn batch(&self, units: Vec<SavepointUnit>) -> Outcome<Vec<Outcome<()>>> {
        let (jobs, results): (Jobs, Vec<_>) = units
            .into_iter()
            .map(|unit| {
                pending(0, move |tx| {
                    let sp = tx.savepoint()?;
                    let result = match catch_unwind(AssertUnwindSafe(|| unit(&sp))) {
                        Ok(value) => value,
                        Err(_) => Err(rejected("savepoint callback panicked")),
                    };
                    if result.is_ok() {
                        sp.commit()?;
                    } else {
                        sp.finish()?;
                    }
                    Ok(result)
                })
            })
            .unzip();
        self.enqueue(jobs)?;
        results
            .into_iter()
            .map(|result| result.recv().map_err(|_| SqliteError::ShuttingDown)?)
            .collect()
    }

    pub fn shutdown(&self) -> Outcome<()> {
        self.checkpoint.close();
        {
            let mut state = self.interrupt.lock();
            state.closing = true;
            if state.building_index {
                state.handle.interrupt();
            }
        }
        self.sender.lock().take();
        if let Some(handle) = self.thread.lock().take() {
            handle
                .join()
                .map_err(|_| rejected("writer thread failed"))?;
        }
        Ok(())
    }
}

#[cfg(test)]
fn wal_backoff_delay(step: usize) -> Duration {
    let schedule = Limits::WAL_IDLE_CHECKPOINT_BACKOFF_MS;
    let index = step.min(schedule.len() - 1);
    Duration::from_millis(schedule[index])
}

fn should_stop_batch(
    done_len: usize,
    batch_bytes: usize,
    next_bytes: usize,
    elapsed: Duration,
    policy: &GroupCommitPolicy,
) -> bool {
    if done_len >= policy.max_units {
        return true;
    }
    if done_len == 0 {
        return false;
    }
    if elapsed >= Duration::from_millis(policy.max_hold_ms) {
        return true;
    }
    match batch_bytes.checked_add(next_bytes) {
        Some(total) => total > policy.max_bytes,
        None => true,
    }
}

fn serve(
    mut db: Connection,
    queue: Receiver<Work>,
    mut scheduler: DeferredIndexScheduler,
    projects: ProjectChanges,
    interrupt: Arc<Mutex<InterruptState>>,
    pending_count: Arc<AtomicUsize>,
    checkpoint: Arc<CheckpointGate>,
) {
    let mut maintenance = None;
    let policy = GroupCommitPolicy::default();
    let mut ready = Jobs::new();
    let mut wal = WalCheckpoint::new(&db, checkpoint);
    let mut idle = IdleMaintenance::default();
    loop {
        if ready.is_empty() {
            let next = if let Some(work) = maintenance.take() {
                work
            } else {
                match queue.try_recv() {
                    Ok(work) => work,
                    Err(mpsc::TryRecvError::Disconnected) => break,
                    Err(mpsc::TryRecvError::Empty) => {
                        let closing = interrupt.lock().closing;
                        let idx_deadline = if closing {
                            None
                        } else {
                            scheduler.next_deadline(&db, &pending_count)
                        };
                        if !closing && pending_count.load(Ordering::Acquire) == 0 {
                            wal.idle(&db);
                        }
                        match idle.next(Instant::now(), idx_deadline, closing) {
                            IdleAction::Index => {
                                let _ = scheduler.step_background(&db, &interrupt, &pending_count);
                                wal.committed(&db, 0);
                                continue;
                            }
                            IdleAction::Maintain => {
                                let ready = pending_count.load(Ordering::Acquire) == 0;
                                idle.run(&mut db, ready);
                                if ready {
                                    wal.quiet(&db);
                                } else {
                                    wal.committed(&db, 0);
                                }
                                continue;
                            }
                            IdleAction::Wait(delay) => match queue.recv_timeout(delay) {
                                Ok(jobs) => jobs,
                                Err(RecvTimeoutError::Timeout) => continue,
                                Err(RecvTimeoutError::Disconnected) => break,
                            },
                            IdleAction::Park => match queue.recv() {
                                Ok(work) => work,
                                Err(_) => break,
                            },
                        }
                    }
                }
            };
            idle.record_activity();
            wal.received();
            match next {
                Work::Writes(jobs) => ready = jobs,
                Work::FinishStartup(reply) => {
                    let ready = pending_count.load(Ordering::Acquire) == 0;
                    idle.finish_startup(&mut db, ready);
                    // PASSIVE never waits for a reader. A pinned frame retains
                    // its checkpoint debt until the next real write.
                    if passive_checkpoint(&db) {
                        wal.truncated(&db);
                    }
                    let _ = reply.send(());
                    continue;
                }
                Work::Compact(reply) => {
                    let result = crate::maintenance::compact(&mut db);
                    scheduler.record_write(Instant::now());
                    if result.is_ok() {
                        wal.truncated(&db);
                    }
                    let _ = reply.send(result);
                    continue;
                }
                Work::FlushIndexes(reply) => {
                    let res = scheduler.flush_all(&db, &interrupt, &pending_count);
                    let _ = reply.send(res);
                    continue;
                }
            }
        }
        if ready.is_empty() {
            continue;
        }
        let mut done = Vec::with_capacity(policy.max_units);
        let mut estimated = 0usize;
        let outcome = (|| -> Outcome<()> {
            // Only retry admission. A job may have non-repeatable effects once it starts.
            let mut delays = [8, 32].into_iter();
            let mut tx = loop {
                match db.transaction_with_behavior(TransactionBehavior::Immediate) {
                    Ok(tx) => break tx,
                    Err(err)
                        if err.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy) =>
                    {
                        let Some(delay) = delays.next() else {
                            return Err(err.into());
                        };
                        thread::sleep(Duration::from_millis(delay));
                    }
                    Err(err) => return Err(err.into()),
                }
            };
            let started = Instant::now();
            let mut batch_bytes = 0usize;
            while done.len() < policy.max_units {
                if !done.is_empty()
                    && started.elapsed() >= Duration::from_millis(policy.max_hold_ms)
                {
                    break;
                }
                if ready.is_empty()
                    && let Ok(next) = queue.try_recv()
                {
                    match next {
                        Work::Writes(jobs) => {
                            wal.received();
                            ready = jobs;
                        }
                        work @ (Work::Compact(_) | Work::FlushIndexes(_) | Work::FinishStartup(_)) => {
                            maintenance = Some(work);
                            break;
                        }
                    }
                }
                let Some(next_bytes) = ready.front().map(|job| job.estimated_bytes()) else {
                    break;
                };
                if should_stop_batch(
                    done.len(),
                    batch_bytes,
                    next_bytes,
                    started.elapsed(),
                    &policy,
                ) {
                    break;
                }
                let Some(mut job) = ready.pop_front() else {
                    break;
                };
                batch_bytes = batch_bytes.saturating_add(next_bytes);
                let status = job.run(&mut tx);
                done.push(job);
                estimated = estimated.saturating_add(status?);
            }
            projects.commit(tx)?;
            Ok(())
        })();
        if done.is_empty() {
            done.extend(ready.drain(..));
        }
        if outcome.is_ok() {
            scheduler.record_write(Instant::now());
            wal.committed(&db, estimated);
        }
        for job in done {
            job.finish(outcome.clone());
        }
    }
}

fn passive_checkpoint(db: &Connection) -> bool {
    let result: rusqlite::Result<(i64, i64, i64)> =
        db.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        });
    result.is_ok_and(|(busy, log_frames, checkpointed_frames)| {
        busy == 0 && (log_frames <= 0 || checkpointed_frames >= log_frames)
    })
}

pub(crate) fn configure(db: &Connection) -> Outcome<()> {
    db.busy_timeout(Duration::from_millis(Limits::BUSY_TIMEOUT_MS.into()))?;
    let pages: i64 = db.query_row("PRAGMA page_count", [], |r| r.get(0))?;
    if pages == 0 {
        db.execute_batch("PRAGMA auto_vacuum=INCREMENTAL")?;
    }
    db.execute_batch(
        "PRAGMA foreign_keys=ON;
        PRAGMA journal_mode=WAL;
        PRAGMA synchronous=NORMAL;
        PRAGMA checkpoint_fullfsync=ON;
        PRAGMA temp_store=MEMORY;",
    )?;
    db.pragma_update(None, "journal_size_limit", Limits::JOURNAL_SIZE_LIMIT_BYTES)?;
    db.pragma_update(
        None,
        "wal_autocheckpoint",
        Limits::WAL_AUTOCHECKPOINT_FRAMES,
    )?;
    db.pragma_update(None, "cache_size", Limits::CACHE_SIZE_KIB)?;
    db.pragma_update(None, "mmap_size", Limits::MMAP_SIZE_BYTES)?;
    Ok(())
}

#[cfg(test)]
#[path = "writer_tests.rs"]
mod tests;
