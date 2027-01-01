//! Ordered outbound WebSocket writer task with `frameParts` splitting, heartbeats, and clean shutdown
//! Single writer preserves per-stream frame ordering and prevents `frameParts` interleaving

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use coop_contracts::{
    RpcServerFrame, SOCKET_FRAME_PART_BYTES, SOCKET_HEARTBEAT_FRAME, socket_frame_parts,
};
use futures_util::SinkExt;
use futures_util::stream::SplitSink;
use serde_json::Value;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot};

use crate::ws_rpc_window::{encode_exit_failure_json, encode_exit_success_json};

const OUTBOUND_CHANNEL_CAPACITY: usize = 256;
const OUTBOUND_BYTES: u32 = 16 * 1024 * 1024;
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
const SHUTDOWN_FLUSH_TIMEOUT: Duration = Duration::from_secs(2);

struct TextFrame {
    text: String,
    frame_parts: bool,
}

struct OutboundFrame {
    frame: TextFrame,
    budget: OwnedSemaphorePermit,
}

pub(super) struct WsSessionWriter {
    mobile: bool,
    bytes: Arc<Semaphore>,
    outbound_tx: Option<mpsc::Sender<OutboundFrame>>,
    control_tx: mpsc::Sender<Message>,
    staged: VecDeque<TextFrame>,
    staged_bytes: usize,
    close_tx: Option<oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl WsSessionWriter {
    pub(super) fn spawn(
        ws_tx: SplitSink<WebSocket, Message>,
        heartbeat_interval: Duration,
        gzip: bool,
        mobile: bool,
    ) -> Self {
        let (outbound_tx, outbound_rx) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);
        let (control_tx, control_rx) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);
        let (close_tx, close_rx) = oneshot::channel();
        let task = tokio::spawn(run_writer_loop(
            ws_tx,
            outbound_rx,
            control_rx,
            close_rx,
            heartbeat_interval,
            gzip,
        ));
        Self {
            mobile,
            bytes: Arc::new(Semaphore::new(OUTBOUND_BYTES as usize)),
            outbound_tx: Some(outbound_tx),
            control_tx,
            staged: VecDeque::new(),
            staged_bytes: 0,
            close_tx: Some(close_tx),
            task: Some(task),
        }
    }

    pub(super) fn prepare_payload(&self, value: Value) -> Value {
        crate::ws_rpc_window::apply_record_id_table_owned(crate::mobile_projection::for_client(
            value, self.mobile,
        ))
    }

    pub(super) fn has_staged_data(&self) -> bool {
        !self.staged.is_empty()
    }

    // Only this select branch may wait for data capacity. Until both permits
    // are held the frame stays in place, even if an inbound frame wins.
    pub(super) async fn progress(&mut self) -> bool {
        let Some(tx) = &self.outbound_tx else {
            return false;
        };
        let Some(next) = self.staged.front() else {
            tx.closed().await;
            return false;
        };
        let cost = next.text.len().min(OUTBOUND_BYTES as usize) as u32;
        let budget = tokio::select! {
            () = tx.closed() => return false,
            permit = self.bytes.clone().acquire_many_owned(cost) => permit,
        };
        let Ok(budget) = budget else { return false };
        let Ok(slot) = tx.reserve().await else {
            return false;
        };
        let Some(frame) = self.staged.pop_front() else {
            return false;
        };
        self.staged_bytes -= frame.text.len();
        slot.send(OutboundFrame { frame, budget });
        true
    }

    pub(super) fn send_server_frame(&mut self, frame: &RpcServerFrame, frame_parts: bool) -> bool {
        let Ok(text) = serde_json::to_string(frame) else {
            return false;
        };
        self.send_raw_text(text, frame_parts)
    }

    pub(super) fn send_raw_text(&mut self, text: String, frame_parts: bool) -> bool {
        // The session pauses RPC completions and stream reads while staged.
        // Bound additional output from a batch or inbound ACKs on a stalled link.
        // One frame can exceed the byte budget and travels alone. Account
        // for its bounded tail separately so an Exit can still follow it.
        let total = self.staged_bytes.saturating_add(text.len());
        let head_bytes = self
            .staged
            .front()
            .map_or(text.len(), |head| head.text.len());
        if self.staged.len() >= OUTBOUND_CHANNEL_CAPACITY
            || total.saturating_sub(head_bytes) > OUTBOUND_BYTES as usize
        {
            return false;
        }
        self.staged_bytes = total;
        self.staged.push_back(TextFrame { text, frame_parts });
        true
    }

    pub(super) fn send_control(&self, msg: Message) -> bool {
        self.control_tx.try_send(msg).is_ok()
    }

    pub(super) fn send_exit_ok(
        &mut self,
        id: &Value,
        val: Option<Value>,
        frame_parts: bool,
    ) -> bool {
        match encode_exit_success_json(id, val) {
            Some(text) => self.send_raw_text(text, frame_parts),
            None => false,
        }
    }

    pub(super) fn send_exit_err(
        &mut self,
        id: &Value,
        error: &crate::GatewayError,
        frame_parts: bool,
    ) -> bool {
        match encode_exit_failure_json(id, error) {
            Some(text) => self.send_raw_text(text, frame_parts),
            None => false,
        }
    }

    pub(super) fn request_close(&mut self) {
        // Revocation preempts queued data, even when the data lane is full.
        self.staged.clear();
        self.staged_bytes = 0;
        if let Some(tx) = self.close_tx.take() {
            let _ = tx.send(());
        }
    }

    pub(super) async fn finish(mut self, flush: bool) {
        if flush || self.close_tx.is_none() {
            let drain = async {
                while self.has_staged_data() && self.progress().await {}
                self.outbound_tx.take();
                if let Some(task) = &mut self.task {
                    let _ = task.await;
                }
            };
            if tokio::time::timeout(SHUTDOWN_FLUSH_TIMEOUT, drain)
                .await
                .is_ok()
            {
                self.task.take();
                return;
            }
        }
        if let Some(task) = self.task.take() {
            task.abort();
            let _ = task.await;
        }
    }
}

impl Drop for WsSessionWriter {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

async fn send_message(ws_tx: &mut SplitSink<WebSocket, Message>, msg: Message) -> bool {
    matches!(
        tokio::time::timeout(WRITE_TIMEOUT, ws_tx.send(msg)).await,
        Ok(Ok(()))
    )
}

async fn write_part(ws_tx: &mut SplitSink<WebSocket, Message>, part: String, gzip: bool) -> bool {
    if gzip
        && part.len() >= 1024
        && let Some(encoded) = crate::compression::encode(part.clone()).await
    {
        return send_message(ws_tx, Message::Binary(encoded.into())).await;
    }
    send_message(ws_tx, Message::Text(part.into())).await
}

async fn write_text(
    ws_tx: &mut SplitSink<WebSocket, Message>,
    text: String,
    frame_parts: bool,
    gzip: bool,
) -> bool {
    if !frame_parts || text.len() <= SOCKET_FRAME_PART_BYTES {
        return write_part(ws_tx, text, gzip).await;
    }
    for part in socket_frame_parts(&text, SOCKET_FRAME_PART_BYTES) {
        if !write_part(ws_tx, part, gzip).await {
            return false;
        }
    }
    true
}

async fn run_writer_loop(
    mut ws_tx: SplitSink<WebSocket, Message>,
    mut outbound_rx: mpsc::Receiver<OutboundFrame>,
    mut control_rx: mpsc::Receiver<Message>,
    mut close_rx: oneshot::Receiver<()>,
    heartbeat_interval: Duration,
    gzip: bool,
) {
    let mut idle_deadline = tokio::time::Instant::now() + heartbeat_interval;
    loop {
        let write = async {
            tokio::select! {
                biased;
                // Never insert a text Pong between parts of a logical frame.
                Some(control) = control_rx.recv() => send_message(&mut ws_tx, control).await,
                next = outbound_rx.recv() => {
                    let Some(OutboundFrame { frame, budget }) = next else {
                        return false;
                    };
                    let sent = write_text(&mut ws_tx, frame.text, frame.frame_parts, gzip).await;
                    drop(budget);
                    sent
                }
                () = tokio::time::sleep_until(idle_deadline), if !heartbeat_interval.is_zero() => {
                    send_message(&mut ws_tx, Message::Text(SOCKET_HEARTBEAT_FRAME.into())).await
                }
            }
        };
        // Interrupt a multipart snapshot even if a write is blocked.
        tokio::select! {
            biased;
            result = &mut close_rx => {
                if result.is_ok() {
                    let _ = ws_tx.send(Message::Close(None)).await;
                }
                break;
            }
            open = write => if !open { break; }
        }
        idle_deadline = tokio::time::Instant::now() + heartbeat_interval;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt;

    #[tokio::test]
    async fn stalled_data_keeps_control_capacity_and_resumes_in_order()
    -> Result<(), Box<dyn std::error::Error>> {
        let (tx, mut rx) = mpsc::channel(1);
        let (control_tx, mut controls) = mpsc::channel(1);
        let (close_tx, mut close_rx) = oneshot::channel();
        let mut writer = WsSessionWriter {
            mobile: false,
            bytes: Arc::new(Semaphore::new(3)),
            outbound_tx: Some(tx),
            control_tx,
            staged: VecDeque::new(),
            staged_bytes: 0,
            close_tx: Some(close_tx),
            task: None,
        };
        assert!(writer.send_raw_text("one".into(), false));
        assert!(writer.progress().await);
        assert!(writer.send_raw_text("two".into(), true));
        assert!(writer.progress().now_or_never().is_none());
        assert!(writer.send_control(Message::Text(SOCKET_HEARTBEAT_FRAME.into())));
        assert_eq!(
            controls.try_recv()?,
            Message::Text(SOCKET_HEARTBEAT_FRAME.into())
        );
        let first = rx.try_recv()?;
        assert_eq!(first.frame.text, "one");
        assert!(writer.progress().now_or_never().is_none());
        drop(first);
        assert!(writer.progress().await);
        assert_eq!(rx.try_recv()?.frame.text, "two");
        assert!(!writer.has_staged_data());
        for _ in 0..OUTBOUND_CHANNEL_CAPACITY {
            assert!(writer.send_raw_text("x".into(), false));
        }
        assert!(!writer.send_raw_text("overflow".into(), false));
        writer.request_close();
        close_rx.try_recv()?;
        assert!(!writer.has_staged_data());
        Ok(())
    }
}
