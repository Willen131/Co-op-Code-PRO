//! @layer L3
//! @purpose `/ws` RPC transport: protocol v2, 64-socket cap, 48KiB `\u001e` frameParts, 20s Pong, 8-chunk/64KiB ACK window, `withRecordIdTable`, and 219-method routing
//! @invariants Rejects non-v2 protocol with 426, enforces 64 max sockets (503), checks `CLIENT_GUARDED_RPC_SCOPES` & `paired_phone_rpc_scope`, and closes on session invalidation
//! @public-surface ORCHESTRATION_PROTOCOL_VERSION, MAX_CONCURRENT_WS_CONNECTIONS, WS_HEARTBEAT_INTERVAL_SECS, WS_OUTPUT_WINDOW_MAX_CHUNKS, TERMINAL_OUTPUT_WINDOW_MAX_BYTES, WsRpcOutcome, WsRpcDispatcher, DefaultWsRpcDispatcher, OutputWindowState, WsRpcHub, WsUpgradeQuery, is_known_ws_method, check_rpc_permission, apply_record_id_table, handle_ws_upgrade

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::header::HOST;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use coop_contracts::{
    EffectExit, FramePartJoiner, RpcServerFrame, SOCKET_FRAME_PART_BYTES, SOCKET_HEARTBEAT_FRAME,
    split_socket_frame_parts,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, broadcast, mpsc};

use crate::GatewayError;
use crate::auth::{
    AuthService, AuthenticatedSession, SessionInvalidationEvent, WebSocketTicketUse, unix_now_secs,
};
pub use crate::ws_rpc_window::{
    DefaultWsRpcDispatcher, MAX_ACTIVE_STREAMS_PER_SOCKET, MAX_PENDING_STREAM_BYTES,
    ORCHESTRATION_PROTOCOL_VERSION, OutputWindowState, TERMINAL_OUTPUT_WINDOW_MAX_BYTES,
    WS_OUTPUT_WINDOW_MAX_CHUNKS, WsRpcDispatcher, WsRpcOutcome, apply_record_id_table,
    check_rpc_permission, is_known_ws_method,
};
use crate::ws_rpc_window::{
    LiveStreamMsg, SerializedStreamWindow, StreamEntry, apply_record_id_table_owned,
    encode_chunk_json, encode_exit_failure_json, encode_exit_success_json, request_id_key,
};

pub const MAX_CONCURRENT_WS_CONNECTIONS: usize = 64;
pub const WS_HEARTBEAT_INTERVAL_SECS: u64 = 20;
pub const ORCHESTRATION_PROTOCOL_HEADER: &str = "x-coop-orchestration-protocol";
const MAX_FRAME_PART_BUFFER_BYTES: usize = 16 * 1024 * 1024;

pub struct WsRpcHub {
    pub auth: Arc<AuthService>,
    pub dispatcher: Arc<dyn WsRpcDispatcher>,
    pub connection_semaphore: Arc<Semaphore>,
    pub heartbeat_interval: Duration,
}

impl WsRpcHub {
    pub fn new(auth: Arc<AuthService>, dispatcher: Arc<dyn WsRpcDispatcher>) -> Self {
        Self {
            auth,
            dispatcher,
            connection_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_WS_CONNECTIONS)),
            heartbeat_interval: Duration::from_secs(WS_HEARTBEAT_INTERVAL_SECS),
        }
    }

    pub fn active_connections(&self) -> usize {
        MAX_CONCURRENT_WS_CONNECTIONS
            .saturating_sub(self.connection_semaphore.available_permits())
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WsUpgradeQuery {
    pub quiet_local: Option<String>,
    pub orchestration_protocol: Option<String>,
    pub frame_parts: Option<String>,
    pub ws_ticket: Option<String>,
    pub dpop: Option<String>,
}

#[path = "ws_upgrade.rs"]
mod upgrade;
#[path = "ws_reads.rs"]
mod reads;
use upgrade::{parse_protocol_version, parse_frame_parts_enabled, build_ws_htu};

/// Axum handler for `GET /ws`: checks protocol v2 (426), auth (401), and 64-socket cap (503).
pub async fn handle_ws_upgrade(
    State(hub): State<Arc<WsRpcHub>>,
    mobile: Option<axum::Extension<Arc<crate::MobileFilesService>>>,
    Query(query): Query<WsUpgradeQuery>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if parse_protocol_version(&query, &headers) != Some(ORCHESTRATION_PROTOCOL_VERSION) {
        return (
            StatusCode::UPGRADE_REQUIRED,
            "orchestrationProtocol=2 is required",
        )
            .into_response();
    }
    let now = unix_now_secs();
    let htu = build_ws_htu(&headers);
    let session = if let Some(ticket) = query.ws_ticket.as_deref() {
        let dpop = query
            .dpop
            .as_deref()
            .or_else(|| headers.get("dpop").and_then(|v| v.to_str().ok()));
        match hub
            .auth
            .verify_ws_ticket(ticket, WebSocketTicketUse::Rpc, dpop, "GET", &htu, now)
        {
            Ok(s) => s,
            Err(err) => return (StatusCode::UNAUTHORIZED, err.to_string()).into_response(),
        }
    } else {
        match hub.auth.authenticate_http_headers(&headers, "GET", &htu, now) {
            Ok(s) => s,
            Err(err) => return (StatusCode::UNAUTHORIZED, err.to_string()).into_response(),
        }
    };
    if session.is_mcp_client {
        return (StatusCode::FORBIDDEN, "mcp-client tokens are forbidden on /ws").into_response();
    }
    let Ok(permit) = hub.connection_semaphore.clone().try_acquire_owned() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "max concurrent websocket connections (64) reached",
        )
            .into_response();
    };
    let frame_parts = parse_frame_parts_enabled(&query);
    let invalidation_rx = hub.auth.subscribe_invalidation();
    let heartbeat = if upgrade::quiet_local(&query, &headers) && !session.is_mobile_access {
        Duration::ZERO
    } else { hub.heartbeat_interval };
    let dispatcher = Arc::clone(&hub.dispatcher);
    ws.on_upgrade(move |socket| async move {
        let _online = mobile.filter(|_| session.is_mobile_access)
            .map(|files| files.track_mobile_session(&session.session_id));
        run_ws_session(
            socket,
            permit,
            session,
            frame_parts,
            heartbeat,
            dispatcher,
            invalidation_rx,
        ).await
    })
}

struct WsSessionWriter {
    socket: WebSocket,
    heartbeat_interval: Duration,
    idle_deadline: tokio::time::Instant,
}

impl WsSessionWriter {
    fn new(socket: WebSocket, heartbeat_interval: Duration) -> Self {
        Self {
            socket,
            heartbeat_interval,
            idle_deadline: tokio::time::Instant::now() + heartbeat_interval,
        }
    }

    fn mark_outbound_write(&mut self) {
        self.idle_deadline = tokio::time::Instant::now() + self.heartbeat_interval;
    }

    async fn send_server_frame(&mut self, frame: &RpcServerFrame, frame_parts: bool) -> bool {
        let Ok(text) = serde_json::to_string(frame) else {
            return false;
        };
        self.send_raw_text(&text, frame_parts).await
    }

    async fn send_raw_text(&mut self, text: &str, frame_parts: bool) -> bool {
        self.mark_outbound_write();
        if !frame_parts || text.len() <= SOCKET_FRAME_PART_BYTES {
            let ok = self.socket.send(Message::Text(text.into())).await.is_ok();
            if ok {
                self.mark_outbound_write();
            }
            return ok;
        }
        for part in split_socket_frame_parts(text, SOCKET_FRAME_PART_BYTES) {
            self.mark_outbound_write();
            if self.socket.send(Message::Text(part.into())).await.is_err() {
                return false;
            }
            self.mark_outbound_write();
        }
        true
    }

    async fn send_pong(&mut self, payload: axum::body::Bytes) -> bool {
        self.mark_outbound_write();
        let ok = self.socket.send(Message::Pong(payload)).await.is_ok();
        if ok {
            self.mark_outbound_write();
        }
        ok
    }

    async fn send_exit_ok(&mut self, id: &Value, val: Option<Value>, frame_parts: bool) -> bool {
        match encode_exit_success_json(id, val) {
            Some(text) => self.send_raw_text(&text, frame_parts).await,
            None => false,
        }
    }

    async fn send_exit_err(&mut self, id: &Value, code: &str, msg: &str, frame_parts: bool) -> bool {
        match encode_exit_failure_json(id, code, msg) {
            Some(text) => self.send_raw_text(&text, frame_parts).await,
            None => false,
        }
    }
}

async fn run_ws_session(
    socket: WebSocket,
    _permit: OwnedSemaphorePermit,
    session: AuthenticatedSession,
    frame_parts: bool,
    heartbeat_interval: Duration,
    dispatcher: Arc<dyn WsRpcDispatcher>,
    mut invalidation_rx: broadcast::Receiver<SessionInvalidationEvent>,
) {
    let mut joiner = FramePartJoiner::new();
    let mut pending_frame_bytes = 0usize;
    let mut streams: HashMap<String, StreamEntry> = HashMap::new();
    let (live_tx, mut live_rx) = mpsc::channel::<(String, LiveStreamMsg)>(WS_OUTPUT_WINDOW_MAX_CHUNKS);
    let mut writer = WsSessionWriter::new(socket, heartbeat_interval);
    let mut pending = reads::PendingReads::default();

    loop {
        let sleep = tokio::time::sleep_until(writer.idle_deadline);
        tokio::pin!(sleep);

        tokio::select! {
            () = &mut sleep, if !heartbeat_interval.is_zero() => {
                if !writer.send_raw_text(SOCKET_HEARTBEAT_FRAME, false).await {
                    break;
                }
            }
            Some(result) = pending.next() => {
                let Ok((key, id, result)) = result else { break };
                if !send_outcome(&mut writer, key, id, result, frame_parts, &mut streams, &live_tx).await { break; }
            }
            inv = invalidation_rx.recv() => {
                if let Ok(event) = inv && matches_session_invalidation(&session, &event) {
                    let _ = writer.socket.send(Message::Close(None)).await;
                    break;
                }
            }
            Some((key, msg)) = live_rx.recv() => {
                if !handle_live_stream_msg(&mut writer, &mut streams, &key, msg, frame_parts).await {
                    break;
                }
            }
            incoming = writer.socket.recv() => {
                let Some(Ok(msg)) = incoming else {
                    break;
                };
                match msg {
                    Message::Close(_) => break,
                    Message::Ping(payload) => {
                        if !writer.send_pong(payload).await {
                            break;
                        }
                    }
                    Message::Pong(_) | Message::Binary(_) => {}
                    Message::Text(text) => {
                        let owned_wire;
                        let wire: &str = if frame_parts {
                            let next_len = pending_frame_bytes.saturating_add(text.len());
                            if next_len > MAX_FRAME_PART_BUFFER_BYTES {
                                let _ = writer
                                    .send_server_frame(
                                        &RpcServerFrame::Defect {
                                            defect: json!({ "message": "frame parts buffer exceeded 16 MiB" }),
                                        },
                                        false,
                                    )
                                    .await;
                                break;
                            }
                            let joined = joiner.push(text.as_str());
                            if joiner.is_pending() {
                                pending_frame_bytes = next_len;
                                if !writer.send_raw_text(&joined, false).await {
                                    break;
                                }
                                continue;
                            }
                            pending_frame_bytes = 0;
                            owned_wire = joined;
                            owned_wire.as_str()
                        } else {
                            text.as_str()
                        };
                        let keep_open = handle_client_wire_frame(
                            &mut writer, wire, &session, frame_parts, &dispatcher, &mut streams, &live_tx, &mut pending,
                        ).await;
                        if !keep_open {
                            break;
                        }
                    }
                }
            }
        }
    }
}

fn matches_session_invalidation(
    session: &AuthenticatedSession,
    event: &SessionInvalidationEvent,
) -> bool {
    match event {
        SessionInvalidationEvent::MobileDisabled => session.is_mobile_access,
        SessionInvalidationEvent::SessionRevoked { session_id, jkt } => {
            session.session_id == *session_id
                || (session.jkt.is_some() && session.jkt == *jkt)
        }
    }
}

async fn handle_live_stream_msg(
    writer: &mut WsSessionWriter,
    streams: &mut HashMap<String, StreamEntry>,
    key: &str,
    msg: LiveStreamMsg,
    frame_parts: bool,
) -> bool {
    let mut remove = false;
    let mut overflow_exit: Option<String> = None;
    if let Some(entry) = streams.get_mut(key) {
        match msg {
            LiveStreamMsg::Chunk(chunk) => {
                let encoded = apply_record_id_table_owned(chunk);
                let Some(wire_text) = encode_chunk_json(&entry.wire_id, encoded) else {
                    return false;
                };
                match entry.window.enqueue_frame(Arc::from(wire_text)) {
                    Ok(Some(ready)) => {
                        if !writer.send_raw_text(&ready, frame_parts).await {
                            return false;
                        }
                    }
                    Ok(None) => {}
                    Err(err) => {
                        overflow_exit =
                            encode_exit_failure_json(&entry.wire_id, "RpcError", &err.to_string());
                        remove = true;
                    }
                }
            }
            LiveStreamMsg::End => {
                entry.ended = true;
                if entry.window.set_exit(EffectExit::success_void()).is_some() {
                    let Some(exit_json) = encode_exit_success_json(&entry.wire_id, None) else {
                        return false;
                    };
                    if !writer.send_raw_text(&exit_json, frame_parts).await {
                        return false;
                    }
                    remove = true;
                }
            }
        }
    }
    if remove {
        streams.remove(key);
    }
    if let Some(exit_json) = overflow_exit {
        return writer.send_raw_text(&exit_json, frame_parts).await;
    }
    true
}

#[allow(clippy::too_many_arguments)]
async fn handle_client_wire_frame(
    writer: &mut WsSessionWriter,
    wire: &str,
    session: &AuthenticatedSession,
    frame_parts: bool,
    dispatcher: &Arc<dyn WsRpcDispatcher>,
    streams: &mut HashMap<String, StreamEntry>,
    live_tx: &mpsc::Sender<(String, LiveStreamMsg)>,
    pending: &mut reads::PendingReads,
) -> bool {
    let Ok(parsed) = serde_json::from_str::<Value>(wire) else {
        return writer
            .send_server_frame(
                &RpcServerFrame::Defect {
                    defect: json!({ "message": "malformed RPC client frame" }),
                },
                frame_parts,
            )
            .await;
    };
    let frames = match parsed {
        Value::Array(arr) => arr,
        other => vec![other],
    };
    for frame in frames {
        match pending.handle(&frame, dispatcher, session) {
            reads::Action::Handled => continue,
            reads::Action::Busy => {
                if !writer.send_exit_err(&frame["id"], "RpcError", "read queue full", frame_parts).await { return false; }
                continue;
            }
            reads::Action::Ordered => {}
        }
        if !handle_single_client_frame(
            writer, frame, session, frame_parts, dispatcher, streams, live_tx,
        )
        .await
        {
            return false;
        }
    }
    true
}

async fn handle_single_client_frame(
    writer: &mut WsSessionWriter,
    frame: Value,
    session: &AuthenticatedSession,
    frame_parts: bool,
    dispatcher: &Arc<dyn WsRpcDispatcher>,
    streams: &mut HashMap<String, StreamEntry>,
    live_tx: &mpsc::Sender<(String, LiveStreamMsg)>,
) -> bool {
    let Some(tag) = frame.get("_tag").and_then(Value::as_str) else {
        return writer
            .send_server_frame(
                &RpcServerFrame::Defect {
                    defect: json!({ "message": "malformed RPC client frame" }),
                },
                frame_parts,
            )
            .await;
    };
    match tag {
        "Ping" => writer.send_server_frame(&RpcServerFrame::Pong, false).await,
        "Eof" => false,
        "Interrupt" => {
            if let Some(key) = frame.get("requestId").and_then(request_id_key) {
                streams.remove(&key);
            }
            true
        }
        "Ack" => {
            let Some(key) = frame.get("requestId").and_then(request_id_key) else {
                return true;
            };
            let mut finished = false;
            if let Some(entry) = streams.get_mut(&key) {
                let (frames, exit) = entry.window.on_ack();
                for wire_json in frames {
                    if !writer.send_raw_text(&wire_json, frame_parts).await {
                        return false;
                    }
                }
                if exit.is_some() {
                    let Some(exit_json) = encode_exit_success_json(&entry.wire_id, None) else {
                        return false;
                    };
                    if !writer.send_raw_text(&exit_json, frame_parts).await {
                        return false;
                    }
                    finished = true;
                } else {
                    finished = (!entry.is_live || entry.ended) && entry.window.is_finished();
                }
            }
            if finished {
                streams.remove(&key);
            }
            true
        }
        "Request" => {
            let Some(wire_id) = frame.get("id").cloned() else {
                return true;
            };
            let Some(key) = request_id_key(&wire_id) else {
                return true;
            };
            let Some(method) = frame.get("tag").and_then(Value::as_str).map(str::to_owned) else {
                return true;
            };
            let payload = frame.get("payload").cloned().unwrap_or(Value::Null);
            handle_rpc_request(
                writer, key, wire_id, method, payload, session, frame_parts, dispatcher, streams,
                live_tx,
            )
            .await
        }
        _ => true,
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_rpc_request(
    writer: &mut WsSessionWriter,
    key: String,
    wire_id: Value,
    method: String,
    payload: Value,
    session: &AuthenticatedSession,
    frame_parts: bool,
    dispatcher: &Arc<dyn WsRpcDispatcher>,
    streams: &mut HashMap<String, StreamEntry>,
    live_tx: &mpsc::Sender<(String, LiveStreamMsg)>,
) -> bool {
    if let Err(err) = check_rpc_permission(&method, session) {
        let code = match err {
            GatewayError::UnknownMethod { .. } => "UnknownMethod",
            GatewayError::Forbidden { .. } => "Forbidden",
            _ => "Unauthorized",
        };
        return writer.send_exit_err(&wire_id, code, &err.to_string(), frame_parts).await;
    }
    let result = dispatcher.dispatch(&method, payload, session).await;
    send_outcome(writer, key, wire_id, result, frame_parts, streams, live_tx).await
}

async fn send_outcome(
    writer: &mut WsSessionWriter, key: String, wire_id: Value,
    result: Result<WsRpcOutcome, GatewayError>, frame_parts: bool,
    streams: &mut HashMap<String, StreamEntry>, live_tx: &mpsc::Sender<(String, LiveStreamMsg)>,
) -> bool {
    match result {
        Err(err) => writer.send_exit_err(&wire_id, "RpcError", &err.to_string(), frame_parts).await,
        Ok(WsRpcOutcome::Unary(val)) => {
            writer.send_exit_ok(&wire_id, Some(apply_record_id_table_owned(val)), frame_parts).await
        }
        Ok(WsRpcOutcome::UnaryVoid) => writer.send_exit_ok(&wire_id, None, frame_parts).await,
        Ok(WsRpcOutcome::Stream { chunks, is_terminal }) => {
            enqueue_stream_response(writer, key, wire_id, chunks, is_terminal, None, frame_parts, streams, live_tx).await
        }
        Ok(WsRpcOutcome::LiveStream { initial_chunks, rx, is_terminal }) => {
            enqueue_stream_response(writer, key, wire_id, initial_chunks, is_terminal, Some(rx), frame_parts, streams, live_tx).await
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn enqueue_stream_response(
    writer: &mut WsSessionWriter,
    key: String,
    wire_id: Value,
    chunks: Vec<Value>,
    is_terminal: bool,
    live_rx: Option<mpsc::Receiver<Value>>,
    frame_parts: bool,
    streams: &mut HashMap<String, StreamEntry>,
    live_tx: &mpsc::Sender<(String, LiveStreamMsg)>,
) -> bool {
    if !streams.contains_key(&key) && streams.len() >= MAX_ACTIVE_STREAMS_PER_SOCKET {
        return writer
            .send_exit_err(&wire_id, "RpcError", "max active streams per socket (64) reached", frame_parts)
            .await;
    }
    let mut win = SerializedStreamWindow::new(is_terminal);
    for chunk in chunks {
        let Some(wire_text) = encode_chunk_json(&wire_id, apply_record_id_table_owned(chunk)) else {
            return false;
        };
        match win.enqueue_frame(Arc::from(wire_text)) {
            Ok(Some(ready)) => {
                if !writer.send_raw_text(&ready, frame_parts).await {
                    return false;
                }
            }
            Ok(None) => {}
            Err(err) => return writer.send_exit_err(&wire_id, "RpcError", &err.to_string(), frame_parts).await,
        }
    }
    let Some(mut rx) = live_rx else {
        if win.set_exit(EffectExit::success_void()).is_some() {
            return writer.send_exit_ok(&wire_id, None, frame_parts).await;
        }
        streams.insert(key, StreamEntry { wire_id, window: win, is_live: false, ended: true, pump: None });
        return true;
    };
    let (forward_tx, forward_key) = (live_tx.clone(), key.clone());
    let pump = tokio::spawn(async move {
        while let Some(chunk) = rx.recv().await {
            if forward_tx.send((forward_key.clone(), LiveStreamMsg::Chunk(chunk))).await.is_err() {
                return;
            }
        }
        let _ = forward_tx.send((forward_key, LiveStreamMsg::End)).await;
    });
    streams.insert(key, StreamEntry { wire_id, window: win, is_live: true, ended: false, pump: Some(pump) });
    true
}
