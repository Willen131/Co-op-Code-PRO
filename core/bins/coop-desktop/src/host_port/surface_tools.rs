use super::{IpcError, TABS, Value, wide};
use crate::preview_ipc::visible::Operation;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};

type Screenshot = (Operation, Vec<u16>);

fn screenshot_worker() -> Option<SyncSender<Screenshot>> {
    let (tx, rx) = sync_channel::<Screenshot>(1);
    std::thread::Builder::new().name("preview-png".into()).spawn(move || {
        for (operation, units) in rx {
            let result = String::from_utf16(&units).ok()
                .and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
            operation.finish(result);
        }
    }).ok()?;
    Some(tx)
}

unsafe extern "C" {
    fn coop_surface_cdp(
        id: *const u16,
        method: *const u16,
        params: *const u16,
        token: u64,
        reply: extern "C" fn(u64, *const u16, usize),
    ) -> i32;
}

struct Call {
    operation: Operation,
    guest: u32,
    method: &'static str,
}

thread_local! {
    static SCREENSHOTS: Option<SyncSender<Screenshot>> = screenshot_worker();
    static NEXT: Cell<u64> = const { Cell::new(0) };
    static CALLS: RefCell<HashMap<u64, Call>> = RefCell::default();
}

pub(super) fn start(operation: Operation, guest: u32) -> Result<Value, IpcError> {
    if CALLS.with_borrow(|calls| calls.len() >= 32) {
        return Err(IpcError::Host {
            channel: operation.channel,
            message: "Too many pending preview operations".into(),
        });
    }
    let pending = operation.pending();
    let (method, params) = operation.start();
    submit(Call { operation, guest, method }, params);
    Ok(pending)
}

fn submit(call: Call, params: Value) {
    let id = wide(&call.operation.tab);
    let method = wide(call.method);
    let args = wide(&params.to_string());
    let token = NEXT.get().wrapping_add(1);
    NEXT.set(token);
    CALLS.with_borrow_mut(|calls| calls.insert(token, call));
    // No Rust borrow survives a reentrant WebView2 call. A failed synchronous
    // start and a released COM handler may both try to consume this token.
    let hr = unsafe {
        coop_surface_cdp(id.as_ptr(), method.as_ptr(), args.as_ptr(), token, complete)
    };
    if hr < 0 {
        complete(token, std::ptr::null(), 0);
    }
}

extern "C" fn complete(token: u64, data: *const u16, len: usize) {
    let _ = std::panic::catch_unwind(|| {
        let Some(mut call) = CALLS.with_borrow_mut(|calls| calls.remove(&token)) else {
            return;
        };
        let current = TABS.with_borrow(|tabs| {
            tabs.get(&call.operation.tab).is_some_and(|tab| tab.guest == call.guest)
        });
        if !current || data.is_null() || !data.is_aligned() || !(1..32 * 1024 * 1024).contains(&len) {
            call.operation.finish(Value::Null);
            return;
        }
        // The handler owns this UTF-16 buffer only for the duration of the callback.
        let units = unsafe { std::slice::from_raw_parts(data, len) };
        if call.method == "Page.captureScreenshot" {
            SCREENSHOTS.with(|worker| {
                if let Some(tx) = worker {
                    if let Err(err) = tx.try_send((call.operation, units.to_vec())) {
                        let (TrySendError::Full((operation, _))
                            | TrySendError::Disconnected((operation, _))) = err;
                        operation.finish(Value::Null);
                    }
                } else {
                    call.operation.finish(Value::Null);
                }
            });
            return;
        }
        let result = String::from_utf16(units).ok()
            .and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
        if let Some((method, params)) = call.operation.next(call.method, &result) {
            call.method = method;
            submit(call, params);
        } else {
            call.operation.finish(result);
        }
    });
}
