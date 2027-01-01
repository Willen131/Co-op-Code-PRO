//! Report verified SQLite work during startup without a timer.
//! No progress for busy retries, idle waits or routine queries after boot.

use parking_lot::Mutex;
use rusqlite::Connection;
use std::path::Path;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread::{self, ThreadId};

// Amortize notifications over a VM instruction batch. A progress handler must
// never query the connection it is observing or interrupt the operation.
const INSTRUCTIONS_PER_CHECK: i32 = 100_000;

#[derive(Clone, Default)]
pub(crate) struct Progress(Option<Arc<dyn Fn(&'static str) + Send + Sync>>);

impl Progress {
    pub fn new(report: impl Fn(&'static str) + Send + Sync + 'static) -> Self {
        Self(Some(Arc::new(report)))
    }

    pub fn advanced(&self, stage: &'static str) {
        if let Some(report) = &self.0 {
            report(stage);
        }
    }

    /// The first schema access can rebuild a very large WAL index inside
    /// SQLite's pager before the VM runs its first instruction batch.
    pub fn wal_detected(&self, path: &Path, threshold: u64) {
        if self.0.is_none() {
            return;
        }
        let mut wal = path.as_os_str().to_owned();
        wal.push("-wal");
        if std::fs::metadata(wal).is_ok_and(|file| file.len() >= threshold) {
            self.advanced("sqlite_wal");
        }
    }

    pub fn watch(&self, db: &Connection, stage: &'static str) {
        if self.0.is_some() {
            let monitor = self.clone();
            db.progress_handler(
                INSTRUCTIONS_PER_CHECK,
                Some(move || {
                    monitor.advanced(stage);
                    false
                }),
            );
        }
    }

    pub fn detach(&self, db: &Connection) {
        if self.0.is_some() {
            db.progress_handler(0, None::<fn() -> bool>);
        }
    }

    pub fn observe<T>(&self, db: &Connection, operation: impl FnOnce() -> T) -> T {
        struct Hook<'a>(&'a Progress, &'a Connection);
        impl Drop for Hook<'_> {
            fn drop(&mut self) {
                self.0.detach(self.1);
            }
        }
        self.watch(db, "sqlite_recovery");
        let _hook = Hook(self, db);
        operation()
    }
}

/// Only jobs submitted by the synchronous recovery caller may renew the
/// startup deadline. Background indexing on the same writer cannot renew it.
#[derive(Default)]
pub(crate) struct Recovery {
    active: AtomicBool,
    owner: Mutex<Option<(ThreadId, Progress)>>,
}

impl Recovery {
    pub fn scope<T>(&self, progress: Progress, operation: impl FnOnce() -> T) -> T {
        struct Scope<'a>(&'a Recovery);
        impl Drop for Scope<'_> {
            fn drop(&mut self) {
                self.0.active.store(false, Ordering::Release);
                self.0.owner.lock().take();
            }
        }
        let mut owner = self.owner.lock();
        if owner.is_some() {
            drop(owner);
            return operation();
        }
        *owner = Some((thread::current().id(), progress));
        self.active.store(true, Ordering::Release);
        drop(owner);
        let _scope = Scope(self);
        operation()
    }

    pub fn current(&self) -> Option<Progress> {
        if !self.active.load(Ordering::Acquire) {
            return None;
        }
        self.owner
            .lock()
            .as_ref()
            .filter(|(id, _)| *id == thread::current().id())
            .map(|(_, progress)| progress.clone())
    }
}
