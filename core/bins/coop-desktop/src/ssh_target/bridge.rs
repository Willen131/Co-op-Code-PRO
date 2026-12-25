//! @layer L4
//! @purpose Off-STA worker lanes isolating SSH/WSL, CEF preview, and extension download/import I/O.
//! @invariants Bounded channels; slow SSH never blocks CEF preview or extension downloads; joins workers on Drop.
//! @public-surface RemoteBridge, WorkerLane

use crate::ipc_router::{DesktopIpcRouter, IpcSenderContext};
use crate::web_message::{encode_reply_err, encode_reply_ok};
use serde_json::Value;
use std::sync::Weak;
use std::thread::JoinHandle;
use tokio::sync::mpsc;

type View = (u64, u16);
type Request = (View, String, u64, String, Value);

#[derive(Clone, Copy)]
pub(crate) enum WorkerLane {
    Remote,
    Preview,
    Extension,
}

pub(super) struct RemoteBridge {
    remote_tx: Option<mpsc::Sender<Request>>,
    preview_tx: Option<mpsc::Sender<Request>>,
    extension_tx: Option<mpsc::Sender<Request>>,
    rx: mpsc::Receiver<(View, String)>,
    workers: Vec<JoinHandle<()>>,
}

fn spawn_lane(
    name: &str,
    router: Weak<DesktopIpcRouter>,
    reply: mpsc::Sender<(View, String)>,
) -> (Option<mpsc::Sender<Request>>, Option<JoinHandle<()>>) {
    let (tx, mut requests) = mpsc::channel::<Request>(32);
    let handle = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            while let Some((view, origin, id, channel, payload)) = requests.blocking_recv() {
                let Some(router) = router.upgrade() else {
                    break;
                };
                let sender = IpcSenderContext::main_frame(origin);
                let result = match router.dispatch_invoke(&sender, &channel, &payload) {
                    Ok(value) => encode_reply_ok(id, value),
                    Err(e) => encode_reply_err(id, &e.to_string()),
                };
                if reply.blocking_send((view, result)).is_err() {
                    break;
                }
                super::signal_ui_wake();
            }
        })
        .ok();
    if handle.is_some() {
        (Some(tx), handle)
    } else {
        (None, None)
    }
}

impl RemoteBridge {
    pub(super) fn start(router: Weak<DesktopIpcRouter>) -> Self {
        let (reply, rx) = mpsc::channel(64);
        let mut workers = Vec::with_capacity(3);
        let (remote_tx, w1) = spawn_lane("desktop-remote-ipc", router.clone(), reply.clone());
        let (preview_tx, w2) = spawn_lane("desktop-preview-ipc", router.clone(), reply.clone());
        let (extension_tx, w3) = spawn_lane("desktop-ext-ipc", router, reply);
        workers.extend([w1, w2, w3].into_iter().flatten());
        Self { remote_tx, preview_tx, extension_tx, rx, workers }
    }

    pub(super) fn submit(
        &self,
        lane: WorkerLane,
        view: View,
        origin: &str,
        id: u64,
        channel: &str,
        payload: Value,
    ) -> Result<(), &'static str> {
        let tx = match lane {
            WorkerLane::Remote => self.remote_tx.as_ref(),
            WorkerLane::Preview => self.preview_tx.as_ref(),
            WorkerLane::Extension => self.extension_tx.as_ref(),
        }
        .ok_or("Background command queue unavailable.")?;
        tx.try_send((view, origin.into(), id, channel.into(), payload))
            .map_err(|_| "Background command queue is full.")
    }

    pub(super) fn try_recv(&mut self) -> Option<(View, String)> {
        self.rx.try_recv().ok()
    }
}

impl Drop for RemoteBridge {
    fn drop(&mut self) {
        self.remote_tx.take();
        self.preview_tx.take();
        self.extension_tx.take();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}
