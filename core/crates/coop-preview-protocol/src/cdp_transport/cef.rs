//! Stdio transport for the guarded CEF process. A frame transfers its handle to exactly one consumer.
use super::{
    Arc, CdpPipeFramer, Duration, Receiver, Reply, TransportError, Value, broadcast, command_frame,
    parse,
};

use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::mpsc,
    task::JoinHandle,
};

/// The sink must consume the duplicated OS handle even if a frame is stale.
pub type SurfaceSink = Arc<dyn Fn(&Value) + Send + Sync>;

#[derive(Clone)]
pub struct CefControl {
    tx: mpsc::Sender<(u64, Vec<u8>)>,
    receiver: Receiver,
}

pub struct CefIo {
    reader: JoinHandle<()>,
    writer: JoinHandle<()>,
    receiver: Receiver,
}

impl Drop for CefIo {
    fn drop(&mut self) {
        self.receiver.disconnect();
        self.writer.abort();
        // Drain the remaining complete frames through EOF to release any transferred handles.
    }
}

impl CefIo {
    pub fn close_input(&self) {
        self.receiver.disconnect();
        self.writer.abort();
    }
    pub async fn drained(&mut self) {
        let _ = (&mut self.reader).await;
    }
}

impl CefControl {
    pub fn attach(
        mut input: impl AsyncWrite + Unpin + Send + 'static,
        mut output: impl AsyncRead + Unpin + Send + 'static,
        frames: Option<SurfaceSink>,
    ) -> (Self, CefIo) {
        let receiver = Receiver::default();
        let (tx, mut rx) = mpsc::channel::<(u64, Vec<u8>)>(8);
        let sink = receiver.clone();
        let writer = tokio::spawn(async move {
            while let Some((id, frame)) = rx.recv().await {
                if !sink.0.lock().pending.contains_key(&id) {
                    continue;
                }
                if input.write_all(&frame).await.is_err() {
                    break;
                }
            }
            sink.disconnect();
        });
        let sink = receiver.clone();
        let abort_writer = writer.abort_handle();
        let reader = tokio::spawn(async move {
            let mut codec = CdpPipeFramer::default();
            let mut bytes = [0u8; 16384];
            while let Ok(n) = output.read(&mut bytes).await {
                if n == 0 {
                    break;
                }
                let mut valid = true;
                let framed = codec.push(&bytes[..n], |s| {
                    let Ok(event) = parse(s) else {
                        valid = false;
                        return;
                    };
                    if event["method"] == "Coop.osrSurfaceFrame" {
                        if let Some(consume) = frames.as_ref().filter(|_| !sink.0.lock().closed) {
                            consume(&event);
                        } else {
                            release(&event["params"]);
                        }
                    } else if sink.message(event).is_err() {
                        valid = false;
                    }
                });
                if !valid || framed.is_err() {
                    break;
                }
            }
            sink.disconnect();
            abort_writer.abort();
        });
        (
            Self {
                tx,
                receiver: receiver.clone(),
            },
            CefIo {
                reader,
                writer,
                receiver,
            },
        )
    }
    pub async fn call(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Reply {
        use mpsc::error::TrySendError;
        self.receiver
            .call(session, method, params, timeout, |id, params| {
                self.tx
                    .try_send((id, command_frame(id, session, method, params)?))
                    .map_err(|e| match e {
                        TrySendError::Full(_) => TransportError::Busy,
                        TrySendError::Closed(_) => TransportError::Closed,
                    })
            })
            .await
    }
    pub fn events(
        &self,
        session: Option<&str>,
    ) -> Result<broadcast::Receiver<Arc<Value>>, TransportError> {
        self.receiver.events(session)
    }
}

fn release(params: &Value) {
    #[cfg(windows)]
    if params["synthetic"] != true && params["duplicated"] == true {
        use std::os::windows::io::{FromRawHandle, OwnedHandle};
        let key = match params["kind"].as_str() {
            Some("software") => "shmHandle",
            Some("dxgi") => "sharedHandle",
            _ => return,
        };
        if let Some(raw) = super::parse_win32_handle(&params[key]) {
            // SAFETY: the sidecar transferred this duplicate to the host and no sink consumed it.
            drop(unsafe { OwnedHandle::from_raw_handle(raw as usize as _) });
        }
    }
    #[cfg(not(windows))]
    let _ = params;
}
