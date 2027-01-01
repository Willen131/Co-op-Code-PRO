//! Windowless Windows power notifications for workers with wall-clock deadlines.
use parking_lot::Mutex;
use std::{
    collections::BTreeMap,
    ffi::c_void,
    io,
    sync::{
        Arc, Weak,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::sync::Notify;

const DEVICE_NOTIFY_CALLBACK: u32 = 2;
const PBT_APMRESUMESUSPEND: u32 = 7;
const PBT_APMRESUMEAUTOMATIC: u32 = 18;
const ERROR_EXCEPTION_IN_SERVICE: u32 = 1064;

#[repr(C)]
struct SubscribeParameters {
    callback: extern "system" fn(*mut c_void, u32, *mut c_void) -> u32,
    context: *mut c_void,
}

#[link(name = "powrprof")]
unsafe extern "system" {
    fn PowerRegisterSuspendResumeNotification(
        flags: u32,
        recipient: *const SubscribeParameters,
        handle: *mut *mut c_void,
    ) -> u32;
    fn PowerUnregisterSuspendResumeNotification(handle: *mut c_void) -> u32;
}

// Windows may deliver a callback concurrently with cancellation. The opaque
// context is a unique integer, never a pointer into the subscribing task.
static NEXT_ID: AtomicUsize = AtomicUsize::new(1);
static WAITERS: Mutex<BTreeMap<usize, Weak<Notify>>> = Mutex::new(BTreeMap::new());

extern "system" fn receive(context: *mut c_void, kind: u32, _: *mut c_void) -> u32 {
    if !matches!(kind, PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND) {
        return 0;
    }
    std::panic::catch_unwind(|| {
        let wake = WAITERS.lock().get(&context.addr()).and_then(Weak::upgrade);
        if let Some(wake) = wake {
            wake.notify_one();
        }
        0
    })
    .unwrap_or(ERROR_EXCEPTION_IN_SERVICE)
}

/// A registration owns a system notification handle until dropped.
pub struct PowerResume {
    id: usize,
    handle: usize,
}

impl PowerResume {
    pub fn subscribe(wake: &Arc<Notify>) -> io::Result<Self> {
        let id = NEXT_ID
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| io::Error::other("power notification IDs exhausted"))?;
        WAITERS.lock().insert(id, Arc::downgrade(wake));
        let params = SubscribeParameters {
            callback: receive,
            context: std::ptr::without_provenance_mut(id),
        };
        let mut handle = std::ptr::null_mut();
        // SAFETY: powerbase.h reads DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS during
        // registration. The callback has static lifetime and only uses the ID.
        let status = unsafe {
            PowerRegisterSuspendResumeNotification(DEVICE_NOTIFY_CALLBACK, &params, &mut handle)
        };
        if status != 0 {
            WAITERS.lock().remove(&id);
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        Ok(Self {
            id,
            handle: handle.expose_provenance(),
        })
    }
}

impl Drop for PowerResume {
    fn drop(&mut self) {
        WAITERS.lock().remove(&self.id);
        // SAFETY: only this owner releases the opaque registration handle.
        // No registry lock is held while Windows drains in-flight callbacks.
        unsafe {
            PowerUnregisterSuspendResumeNotification(std::ptr::with_exposed_provenance_mut(
                self.handle,
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn notified(wake: &Notify) -> bool {
        tokio::select! {
            biased;
            _ = wake.notified() => true,
            _ = std::future::ready(()) => false,
        }
    }

    #[tokio::test]
    async fn resume_only_wakes_registered_workers_and_late_callbacks_are_safe() -> io::Result<()> {
        let wake = Arc::new(Notify::new());
        let other = Arc::new(Notify::new());
        let guard = PowerResume::subscribe(&wake)?;
        let _second = PowerResume::subscribe(&other)?;
        let context = std::ptr::without_provenance_mut(guard.id);
        let event = |kind| receive(context, kind, std::ptr::null_mut());
        assert_eq!(event(4), 0); // PBT_APMSUSPEND
        assert!(!notified(&wake).await);
        for kind in [PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND] {
            assert_eq!(event(kind), 0);
            assert!(notified(&wake).await);
            assert!(!notified(&other).await);
        }
        drop(guard);
        assert_eq!(event(PBT_APMRESUMEAUTOMATIC), 0);
        assert!(!notified(&wake).await);
        Ok(())
    }
}
