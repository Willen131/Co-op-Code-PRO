//! Keep the latest window state across renderer replacement and outbound backpressure.
use super::{HostOutboundEvent, LiveDesktopHostPort, WINDOW_HIDDEN_STATE_CHANNEL};
use parking_lot::Mutex;
use serde_json::Value;
use std::sync::{Arc, OnceLock};
use tokio::{runtime::Handle, sync::mpsc};

#[derive(Default)]
pub(super) struct WindowVisibility {
    pub(super) runtime: OnceLock<Handle>,
    state: Arc<Mutex<Delivery>>,
}

#[derive(Default)]
struct Delivery {
    hidden: Option<bool>,
    queued: Option<bool>,
    ready: bool,
    waiting: bool,
}

impl Delivery {
    fn pending(&self) -> Option<bool> {
        self.hidden
            .filter(|_| self.ready && self.hidden != self.queued)
    }

    fn send(&mut self, permit: mpsc::Permit<'_, HostOutboundEvent>, hidden: bool) {
        permit.send(HostOutboundEvent {
            channel: WINDOW_HIDDEN_STATE_CHANNEL.into(),
            payload: Value::Bool(hidden),
        });
        self.queued = Some(hidden);
    }
}

impl WindowVisibility {
    pub(super) fn reset_renderer(&self) {
        let mut state = self.state.lock();
        state.ready = false;
        state.queued = None;
    }
}

impl LiveDesktopHostPort {
    pub fn set_window_visible(&self, visible: bool) {
        self.visibility.state.lock().hidden = Some(!visible);
        self.flush_visibility();
        #[cfg(windows)]
        self.set_cef_window_visible(visible);
    }

    pub(super) fn visibility_ready(&self) {
        self.visibility.state.lock().ready = true;
        self.flush_visibility();
    }

    fn flush_visibility(&self) {
        let Some(tx) = self.outbound_tx.lock().clone() else {
            return;
        };
        let mut state = self.visibility.state.lock();
        let Some(hidden) = state.pending() else {
            return;
        };
        if state.waiting {
            return;
        }
        match tx.try_reserve() {
            Ok(permit) => {
                state.send(permit, hidden);
                drop(state);
                self.window_actions.read().notify_outbound();
                return;
            }
            Err(mpsc::error::TrySendError::Closed(_)) => return,
            Err(mpsc::error::TrySendError::Full(_)) => {}
        }
        // The STA runs outside a Tokio context. The resident loop supplies its
        // handle at startup even when the preview sidecar is disabled.
        let Some(runtime) = self
            .visibility
            .runtime
            .get()
            .cloned()
            .or_else(|| Handle::try_current().ok())
        else {
            return;
        };
        state.waiting = true;
        let delivery = self.visibility.state.clone();
        let actions = self.window_actions.read().clone();
        runtime.spawn(async move {
            // Reserve only one slot. A newer change or a renderer reset can
            // supersede the pending value while the queue is full.
            let permit = tx.reserve().await;
            let mut state = delivery.lock();
            state.waiting = false;
            if let (Ok(permit), Some(hidden)) = (permit, state.pending()) {
                state.send(permit, hidden);
                drop(state);
                actions.notify_outbound();
            }
        });
    }
}

#[cfg(test)]
#[path = "visibility_tests.rs"]
mod tests;
