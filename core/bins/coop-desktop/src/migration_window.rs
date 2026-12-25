//! @layer L4
//! The startup thread owns the window; only byte counts cross the worker boundary.
use std::{ffi::c_void, io, path::Path, sync::mpsc, thread, time::Duration};

unsafe extern "C" {
    fn coop_migration_open() -> *mut c_void;
    fn coop_migration_update(window: *mut c_void, copied: u64, total: u64);
    fn coop_migration_close(window: *mut c_void);
}

struct Window(*mut c_void);
impl Drop for Window {
    fn drop(&mut self) {
        unsafe { coop_migration_close(self.0) };
    }
}

pub(super) fn run(source: &Path, target: &Path) -> io::Result<()> {
    let window = Window(unsafe { coop_migration_open() });
    thread::scope(|scope| {
        let (tx, rx) = mpsc::channel();
        let worker = scope.spawn(move || {
            coop_sqlite::owner_lock::migrate_profile_with_progress(source, target, &mut |n, total| {
                let _ = tx.send((n, total));
            })
        });
        let mut bytes = (0, 0);
        loop {
            match rx.recv_timeout(Duration::from_millis(32)) {
                Ok(value) => bytes = value,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            unsafe { coop_migration_update(window.0, bytes.0, bytes.1) };
        }
        worker.join().map_err(|_| io::Error::other("Migration worker stopped"))?
    })
}
