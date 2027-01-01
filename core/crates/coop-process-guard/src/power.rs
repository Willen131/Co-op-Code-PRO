//! Handle-based requests can move between Tokio threads. No display or away mode.
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};

const SYSTEM_REQUIRED: i32 = 1;
const EXECUTION_REQUIRED: i32 = 3;
const SIMPLE_STRING: u32 = 1;

// REASON_CONTEXT from winnt.h. Preserve the size and alignment of the detailed
// union member on both pointer widths, even when using only a simple reason.
#[repr(C)]
#[derive(Clone, Copy)]
struct DetailedReason {
    module: RawHandle,
    id: u32,
    count: u32,
    strings: *mut *mut u16,
}

#[repr(C)]
union Reason {
    simple: *mut u16,
    detailed: DetailedReason,
}

#[repr(C)]
struct ReasonContext {
    version: u32,
    flags: u32,
    reason: Reason,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn PowerCreateRequest(context: *const ReasonContext) -> RawHandle;
    fn PowerSetRequest(handle: RawHandle, kind: i32) -> i32;
    fn PowerClearRequest(handle: RawHandle, kind: i32) -> i32;
}

pub struct AgentPowerRequest {
    handle: OwnedHandle,
    execution: bool,
}

impl AgentPowerRequest {
    pub fn acquire() -> io::Result<Self> {
        let mut reason: Vec<u16> = "Co-op Code agent running"
            .encode_utf16()
            .chain([0])
            .collect();
        let context = ReasonContext {
            version: 0,
            flags: SIMPLE_STRING,
            reason: Reason {
                simple: reason.as_mut_ptr(),
            },
        };
        // SAFETY: The UTF-16 buffer is NUL terminated and lives through the call.
        let raw = unsafe { PowerCreateRequest(&context) };
        if raw.is_null() || raw == (-1isize as RawHandle) {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: PowerCreateRequest transferred a unique CloseHandle handle.
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        // SAFETY: Both calls borrow the live request. Older Windows versions
        // may only support SYSTEM_REQUIRED, which still prevents idle sleep.
        if unsafe { PowerSetRequest(raw, SYSTEM_REQUIRED) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let execution = unsafe { PowerSetRequest(raw, EXECUTION_REQUIRED) } != 0;
        Ok(Self { handle, execution })
    }
}

impl Drop for AgentPowerRequest {
    fn drop(&mut self) {
        let raw = self.handle.as_raw_handle();
        // SAFETY: Clear each successful request once before OwnedHandle closes.
        // Explicit sleep or OS power policy may already have ended it.
        unsafe {
            if self.execution {
                PowerClearRequest(raw, EXECUTION_REQUIRED);
            }
            PowerClearRequest(raw, SYSTEM_REQUIRED);
        }
    }
}

#[test]
fn real_request_can_be_released_by_a_different_worker() -> io::Result<()> {
    let request = AgentPowerRequest::acquire()?;
    std::thread::spawn(move || drop(request))
        .join()
        .map_err(|_| io::Error::other("power request release panicked"))
}
