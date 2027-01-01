//! One stop decision for the desktop pump and its supervised tasks.

use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::Notify;

#[derive(Default)]
pub struct ShutdownCoordinator {
    stopping: AtomicBool,
    gate: Mutex<()>,
    wake: Notify,
}

impl ShutdownCoordinator {
    pub fn request_stop(&self) -> bool {
        let _guard = self.gate.lock();
        if self.stopping.swap(true, Ordering::AcqRel) {
            return false;
        }
        self.wake.notify_waiters();
        true
    }

    pub fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }

    pub async fn stopped(&self) {
        let notified = self.wake.notified();
        if !self.is_stopping() {
            notified.await;
        }
    }

    pub(crate) fn while_running<T>(&self, commit: impl FnOnce() -> T) -> Option<T> {
        let _guard = self.gate.lock();
        (!self.is_stopping()).then(commit)
    }
}
