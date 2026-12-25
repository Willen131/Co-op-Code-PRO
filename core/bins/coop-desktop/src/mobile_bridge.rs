//! @layer L4
//! @purpose Deliver mobile commands off the UI thread in submission order.
//! @invariants Bound both queues and associate replies with their originating view and gateway.

use serde_json::Value;
use tokio::sync::mpsc;

use crate::mobile_access_ipc::{desktop_mobile_access_token, send_mobile_access};
use crate::web_message::{encode_reply_err, encode_reply_ok};

type View = (u64, u16);

pub(super) struct MobileBridge {
    tx: mpsc::Sender<(View, u64, Value)>,
    rx: mpsc::Receiver<(View, String)>,
    worker: tokio::task::JoinHandle<()>,
}

impl MobileBridge {
    pub(super) fn start(rt: &tokio::runtime::Runtime, secret: &str) -> Self {
        let token = desktop_mobile_access_token(secret);
        let (tx, mut work) = mpsc::channel::<(View, u64, Value)>(8);
        let (replies, rx) = mpsc::channel(8);
        let worker = rt.spawn(async move {
            while let Some((view, id, payload)) = work.recv().await {
                let reply = match token.as_deref() {
                    Some(token) => match send_mobile_access(view.1, token, &payload).await {
                        Ok(state) => encode_reply_ok(id, state),
                        Err(err) => encode_reply_err(id, &err),
                    },
                    None => encode_reply_err(id, "mobile service unavailable"),
                };
                if replies.send((view, reply)).await.is_err() {
                    break;
                }
                super::signal_ui_wake();
            }
        });
        Self { tx, rx, worker }
    }

    pub(super) fn submit(&self, view: View, id: u64, payload: Value) -> Result<(), &'static str> {
        self.tx.try_send((view, id, payload)).map_err(|_| "mobile command queue unavailable")
    }

    pub(super) fn try_recv(&mut self) -> Option<(View, String)> {
        self.rx.try_recv().ok()
    }
}

impl Drop for MobileBridge {
    fn drop(&mut self) {
        self.worker.abort();
    }
}
