use crate::{GroupCommitPolicy, SqliteError, SqlitePragmas as Limits};
use parking_lot::Mutex;
use rusqlite::{Connection, Savepoint, Transaction, TransactionBehavior};
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

type Outcome<T> = Result<T, SqliteError>;
pub type SavepointUnit = Box<dyn FnOnce(&Savepoint<'_>) -> Outcome<()> + Send>;

trait Job: Send {
    fn estimated_bytes(&self) -> usize;
    fn run(&mut self, tx: &mut Transaction<'_>) -> Outcome<()>;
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

    fn run(&mut self, tx: &mut Transaction<'_>) -> Outcome<()> {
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
        self.value = Some(result);
        Ok(())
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
    Compact(mpsc::Sender<Outcome<u32>>),
}

pub(crate) struct Writer {
    sender: Mutex<Option<SyncSender<Work>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
    id: thread::ThreadId,
}

impl Writer {
    pub fn start(db: Connection, defer_indexes: bool) -> Outcome<Self> {
        let (sender, queue) = mpsc::sync_channel(GroupCommitPolicy::default().max_queued);
        let handle = thread::Builder::new()
            .name("coop-sqlite-writer".into())
            .spawn(move || {
                // WAL readers can start while the single writer adds optional legacy indexes.
                if defer_indexes && let Err(error) = crate::migrations::covering_indexes(&db) {
                    eprintln!("SQLite covering indexes deferred until next open: {error}");
                }
                serve(db, queue);
            })?;
        Ok(Self {
            id: handle.thread().id(),
            thread: Mutex::new(Some(handle)),
            sender: Mutex::new(Some(sender)),
        })
    }

    fn enqueue(&self, jobs: Jobs) -> Outcome<()> {
        self.send(Work::Writes(jobs))
    }

    pub(crate) fn compact(&self) -> Outcome<u32> {
        let (reply, result) = mpsc::channel();
        self.send(Work::Compact(reply))?;
        result.recv().map_err(|_|SqliteError::ShuttingDown)?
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
        sender.send(jobs).map_err(|_| SqliteError::ShuttingDown)
    }

    pub fn is_current(&self) -> bool {
        self.id == thread::current().id()
    }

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
        self.sender.lock().take();
        if let Some(handle) = self.thread.lock().take() {
            handle
                .join()
                .map_err(|_| rejected("writer thread failed"))?;
        }
        Ok(())
    }
}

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

fn serve(mut db: Connection, queue: Receiver<Work>) {
    let mut maintenance = None;
    let policy = GroupCommitPolicy::default();
    let mut ready = Jobs::new();
    let mut dirty = false;
    let mut backoff_step = 0usize;
    loop {
        if ready.is_empty() {
            let next = if let Some(work)=maintenance.take() {
                work
            } else if dirty {
                match queue.recv_timeout(wal_backoff_delay(backoff_step)) {
                    Ok(jobs) => jobs,
                    Err(RecvTimeoutError::Timeout) => {
                        if passive_checkpoint(&db) {
                            dirty = false;
                            backoff_step = 0;
                        } else {
                            backoff_step = backoff_step
                                .saturating_add(1)
                                .min(Limits::WAL_IDLE_CHECKPOINT_BACKOFF_MS.len() - 1);
                        }
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            } else {
                let Ok(jobs) = queue.recv() else { break };
                jobs
            };
            match next {
                Work::Writes(jobs)=>ready=jobs,
                Work::Compact(reply)=>{
                    let result=crate::maintenance::compact(&mut db);
                    dirty = !passive_checkpoint(&db);
                    let _=reply.send(result);
                    continue;
                }
            }
        }
        if ready.is_empty() {
            continue;
        }
        let mut done = Vec::with_capacity(policy.max_units);
        let outcome = (|| -> Outcome<()> {
            // Only retry admission. A job may have non-repeatable effects once it starts.
            let mut delays = [8, 32].into_iter();
            let mut tx = loop {
                match db.transaction_with_behavior(TransactionBehavior::Immediate) {
                    Ok(tx) => break tx,
                    Err(err) if err.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy) => {
                        let Some(delay) = delays.next() else { return Err(err.into()) };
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
                        Work::Writes(jobs)=>ready=jobs,
                        work@Work::Compact(_)=>{maintenance=Some(work);break;}
                    }
                }
                let Some(next_bytes) = ready.front().map(|job| job.estimated_bytes()) else {
                    break;
                };
                if should_stop_batch(done.len(), batch_bytes, next_bytes, started.elapsed(), &policy)
                {
                    break;
                }
                let Some(mut job) = ready.pop_front() else {
                    break;
                };
                batch_bytes = batch_bytes.saturating_add(next_bytes);
                let status = job.run(&mut tx);
                done.push(job);
                status?;
            }
            tx.commit()?;
            Ok(())
        })();
        if done.is_empty() {
            done.extend(ready.drain(..));
        }
        if outcome.is_ok() {
            dirty = !maybe_checkpoint_on_frame_backlog(&db);
            backoff_step = 0;
        }
        for job in done {
            job.finish(outcome.clone());
        }
    }
    let _ = passive_checkpoint(&db);
}

fn maybe_checkpoint_on_frame_backlog(db: &Connection) -> bool {
    let Ok((log_frames, checkpointed_frames)) =
        db.query_row("PRAGMA wal_checkpoint(NOOP)", [], |r| {
            Ok((r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
        })
    else {
        return false;
    };
    if log_frames.saturating_sub(checkpointed_frames)
        >= i64::from(Limits::WAL_PASSIVE_CHECKPOINT_FRAMES)
    {
        return passive_checkpoint(db);
    }
    false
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

#[cfg(test)]
#[test]
fn passive_checkpoint_retries_after_reader_releases_snapshot() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::temp_dir().join(format!("coop-wal-{}.sqlite", std::process::id()));
    std::fs::File::create_new(&path)?;
    let db = Connection::open(&path)?;
    db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t(x); INSERT INTO t VALUES(1)")?;
    let reader = Connection::open(&path)?;
    reader.execute_batch("BEGIN; SELECT * FROM t")?;
    db.execute_batch("INSERT INTO t VALUES(2)")?;
    let incomplete = passive_checkpoint(&db);
    reader.execute_batch("ROLLBACK")?;
    let completed = passive_checkpoint(&db);
    drop(reader);
    drop(db);
    std::fs::remove_file(path)?;
    assert!(!incomplete);
    assert!(completed);
    Ok(())
}

#[cfg(test)]
#[test]
fn wal_backoff_and_group_commit_byte_budget() {
    assert_eq!(wal_backoff_delay(0), Duration::from_millis(250));
    assert_eq!(wal_backoff_delay(1), Duration::from_millis(500));
    assert_eq!(wal_backoff_delay(2), Duration::from_millis(1_000));
    assert_eq!(wal_backoff_delay(3), Duration::from_millis(2_000));
    assert_eq!(wal_backoff_delay(4), Duration::from_millis(5_000));
    assert_eq!(wal_backoff_delay(99), Duration::from_millis(5_000));

    let policy = GroupCommitPolicy::default();
    assert!(!should_stop_batch(0, 0, usize::MAX, Duration::ZERO, &policy));
    assert!(!should_stop_batch(1, 500_000, 548_576, Duration::ZERO, &policy));
    assert!(should_stop_batch(1, 500_000, 548_577, Duration::ZERO, &policy));
    assert!(should_stop_batch(1, 1, usize::MAX, Duration::ZERO, &policy));
    assert!(should_stop_batch(64, 0, 0, Duration::ZERO, &policy));
    assert!(should_stop_batch(1, 0, 0, Duration::from_millis(100), &policy));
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
