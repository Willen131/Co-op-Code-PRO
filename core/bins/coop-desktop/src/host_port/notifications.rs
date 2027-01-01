//! Desktop notification routing. Only the host's captured destination can be activated.
use super::{HostOutboundEvent, LiveDesktopHostPort, WindowActionSink};
use crate::ipc_router::IpcError;
use coop_contracts::generated::ipc_channels::{
    DISMISS_THREAD_NOTIFICATION_CHANNEL, THREAD_NOTIFICATION_ACTIVATED_CHANNEL,
    THREAD_NOTIFICATION_FAILED_CHANNEL,
};
use coop_ffi_desktop_os::{ThreadToast, dismiss_thread_toast, show_thread_toast};
use parking_lot::Mutex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{path::Path, sync::Arc};

const MAX_ROUTE_BYTES: usize = 256;
const MAX_TEXT_BYTES: usize = 16 * 1024;

struct Target {
    environment: String,
    thread: String,
}

impl Target {
    fn id(value: &Value) -> Option<String> {
        let text = value.as_str()?;
        let base = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-');
        (text.len() <= MAX_ROUTE_BYTES
            && base(*text.as_bytes().first()?)
            && text.bytes().all(|c| base(c) || matches!(c, b'.' | b':')))
        .then(|| text.to_owned())
    }

    fn parse(payload: &Value) -> Option<Self> {
        Some(Self {
            environment: Self::id(&payload["environmentId"])?,
            thread: Self::id(&payload["threadId"])?,
        })
    }

    fn tag(&self, home: &Path) -> String {
        // The Windows notification history is shared by every profile using this AUMID.
        let digest = Sha256::new()
            .chain_update(home.as_os_str().as_encoded_bytes())
            .chain_update([0])
            .chain_update(&self.environment)
            .chain_update([0])
            .chain_update(&self.thread)
            .finalize();
        format!("{digest:x}")[..16].to_owned()
    }

    fn payload(&self) -> Value {
        json!({"environmentId": self.environment, "threadId": self.thread})
    }
}

#[derive(Default)]
pub(super) struct Activations {
    pending: Mutex<Option<Value>>,
}

impl Activations {
    fn callback(
        self: &Arc<Self>,
        target: Target,
        actions: Arc<dyn WindowActionSink>,
    ) -> Arc<dyn Fn() + Send + Sync> {
        let weak = Arc::downgrade(self);
        Arc::new(move || {
            let Some(active) = weak.upgrade() else { return };
            // Closing to tray destroys the renderer. A later click supersedes any
            // previous navigation while the new renderer loads its first snapshot.
            *active.pending.lock() = Some(target.payload());
            actions.reveal_window();
        })
    }
}

impl LiveDesktopHostPort {
    pub fn with_native_notifications(mut self, enabled: bool) -> Self {
        self.notifications = enabled.then(Arc::default);
        self
    }

    pub(crate) fn take_thread_activation(&self) -> Option<HostOutboundEvent> {
        let active = self.notifications.as_ref()?;
        let mut pending = active.pending.lock();
        pending.as_ref()?;
        let renderer = self.startup.lock();
        // Remote-only workspaces mount the web-link listener without a local project snapshot.
        if !renderer.activation_ready && !renderer.web_link_ready {
            return None;
        }
        Some(HostOutboundEvent {
            channel: THREAD_NOTIFICATION_ACTIVATED_CHANNEL.into(),
            payload: pending.take()?,
        })
    }

    fn failure_callback(
        &self,
        target: &Target,
        delivery_id: String,
    ) -> Option<Arc<dyn Fn() + Send + Sync>> {
        let tx = self.outbound_tx.lock().as_ref()?.downgrade();
        let actions = self.window_actions.read().clone();
        let mut payload = target.payload();
        payload["deliveryId"] = Value::String(delivery_id);
        Some(Arc::new(move || {
            let Some(tx) = tx.upgrade() else { return };
            let event = HostOutboundEvent {
                channel: THREAD_NOTIFICATION_FAILED_CHANNEL.into(),
                payload: payload.clone(),
            };
            if tx.try_send(event).is_err() {
                tracing::warn!("Desktop event queue unavailable for notification fallback");
            }
            actions.notify_outbound();
        }))
    }

    pub(super) fn thread_notification(
        &self,
        channel: &str,
        payload: &Value,
    ) -> Result<Value, IpcError> {
        let invalid = || IpcError::InvalidPayload {
            channel: channel.into(),
            reason: "Invalid thread notification".into(),
        };
        let target = Target::parse(payload).ok_or_else(invalid)?;
        let delivery = self.notifications.as_ref().zip(self.home_dir());
        if channel == DISMISS_THREAD_NOTIFICATION_CHANNEL {
            if let Some((_, home)) = delivery {
                dismiss_thread_toast(&target.tag(home)).map_err(|err| IpcError::DesktopOs {
                    channel: channel.into(),
                    message: err.to_string(),
                })?;
            }
            return Ok(Value::Null);
        }
        let text = |key: &str, required: bool| {
            payload[key]
                .as_str()
                .filter(|s| s.len() <= MAX_TEXT_BYTES && (!required || !s.trim().is_empty()))
                .map(str::to_owned)
                .ok_or_else(invalid)
        };
        let title = text("title", true)?;
        let body = text("body", false)?;
        let source = text("source", false)?;
        let open_label = text("openLabel", true)?;
        let delivery_id = Target::id(&payload["deliveryId"]).ok_or_else(invalid)?;
        let Some((active, home)) = delivery else {
            return Ok(Value::Bool(false));
        };
        let Some(failed) = self.failure_callback(&target, delivery_id) else {
            return Ok(Value::Bool(false));
        };
        let toast = ThreadToast {
            tag: target.tag(home),
            title,
            body,
            source,
            open_label,
        };
        let callback = active.callback(target, self.window_actions.read().clone());
        let shown = show_thread_toast(toast, callback, failed)
            .inspect_err(|err| tracing::debug!(%err, "Requesting web notification fallback"))
            .is_ok();
        Ok(Value::Bool(shown))
    }
}

#[cfg(test)]
mod tests;
