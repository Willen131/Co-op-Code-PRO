//! `/ws` RPC transport: protocol v2, 64-socket cap, 48KiB `\u001e` frameParts, 20s Pong, 8-chunk/64KiB ACK window, `withRecordIdTable`, and 221-method routing
//! Rejects non-v2 protocol with 426, enforces 64 max sockets (503), checks `CLIENT_GUARDED_RPC_SCOPES` & `paired_phone_rpc_scope`, and closes on session invalidation

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::header::HOST;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use coop_contracts::{FramePartJoiner, RpcServerFrame};
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};

use crate::GatewayError;
use crate::auth::{
    AuthService, AuthenticatedSession, SessionGuard, WebSocketTicketUse, unix_now_secs,
};
pub use crate::ws_rpc_window::{
    DefaultWsRpcDispatcher, MAX_ACTIVE_STREAMS_PER_SOCKET, MAX_PENDING_STREAM_BYTES,
    ORCHESTRATION_PROTOCOL_VERSION, OutputWindowState, TERMINAL_OUTPUT_WINDOW_MAX_BYTES,
    WS_OUTPUT_WINDOW_MAX_CHUNKS, WsRpcDispatcher, WsRpcOutcome, apply_record_id_table,
    check_rpc_permission, is_known_ws_method,
};
use crate::ws_rpc_window::{LiveStreamMsg, StreamEntry, encode_exit_success_json, request_id_key};

pub const MAX_CONCURRENT_WS_CONNECTIONS: usize = 64;
pub const WS_HEARTBEAT_INTERVAL_SECS: u64 = 20;
pub const ORCHESTRATION_PROTOCOL_HEADER: &str = "x-coop-orchestration-protocol";
const MAX_RPC_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
// Internal only. The live dispatcher transports chunks as JSON values.
pub(crate) const RESYNC_FAILED: &str = "coop.internal.snapshotRefreshFailed";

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
        MAX_CONCURRENT_WS_CONNECTIONS.saturating_sub(self.connection_semaphore.available_permits())
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WsUpgradeQuery {
    pub gzip_parts: Option<String>,
    pub quiet_local: Option<String>,
    pub orchestration_protocol: Option<String>,
    pub frame_parts: Option<String>,
    pub ws_ticket: Option<String>,
    pub dpop: Option<String>,
}

#[path = "ws_reads.rs"]
mod reads;
#[cfg(test)]
#[path = "ws_rpc/tests.rs"]
mod tests;
#[path = "ws_upgrade.rs"]
mod upgrade;
#[path = "ws_rpc/writer.rs"]
mod writer;
use upgrade::{build_ws_htu, parse_frame_parts_enabled, parse_protocol_version};
use writer::WsSessionWriter;
mod output;
use output::{handle_live_stream_msg, send_outcome};

/// Axum handler for `GET /ws`: checks protocol v2 (426), auth (401), and 64-socket cap (503).
pub async fn handle_ws_upgrade(
    State(hub): State<Arc<WsRpcHub>>,
    Query(query): Query<WsUpgradeQuery>,
    extensions: axum::http::Extensions,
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
    let auth = Arc::clone(&hub.auth);
    // Install the receiver before database verification so a concurrent
    // revocation cannot fall between authentication and subscription.
    let invalidation_rx = auth.subscribe_invalidation();
    let frame_parts = parse_frame_parts_enabled(&query);
    let remote = crate::compression::remote(&extensions, &headers);
    let quiet = !remote && upgrade::quiet_local(&query, &headers);
    let gzip = remote && frame_parts && query.gzip_parts.as_deref() == Some("1");
    let session = match tokio::task::spawn_blocking(move || {
        let now = unix_now_secs();
        let htu = build_ws_htu(&headers);
        if let Some(ticket) = query.ws_ticket.as_deref() {
            let dpop = query
                .dpop
                .as_deref()
                .or_else(|| headers.get("dpop").and_then(|v| v.to_str().ok()));
            auth.verify_ws_ticket(ticket, WebSocketTicketUse::Rpc, dpop, "GET", &htu, now)
        } else {
            auth.authenticate_http_headers(&headers, "GET", &htu, now)
        }
    })
    .await
    {
        Ok(Ok(session)) => session,
        Ok(Err(err)) => return (StatusCode::UNAUTHORIZED, err.to_string()).into_response(),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    if session.is_mcp_client {
        return (
            StatusCode::FORBIDDEN,
            "mcp-client tokens are forbidden on /ws",
        )
            .into_response();
    }
    let gateway = extensions.get::<Arc<crate::GatewayState>>();
    let Some(access) = SessionGuard::authorize(session, gateway, invalidation_rx) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Ok(permit) = hub.connection_semaphore.clone().try_acquire_owned() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "max concurrent websocket connections (64) reached",
        )
            .into_response();
    };
    let heartbeat = if quiet && !access.session.is_mobile_access {
        Duration::ZERO
    } else {
        hub.heartbeat_interval
    };
    let dispatcher = Arc::clone(&hub.dispatcher);
    let mobile = gateway
        .filter(|_| access.session.is_mobile_access)
        .map(|state| Arc::clone(&state.mobile_files));
    let ws = ws
        .max_frame_size(MAX_RPC_MESSAGE_BYTES)
        .max_message_size(MAX_RPC_MESSAGE_BYTES);
    ws.on_upgrade(move |socket| async move {
        let _online = mobile.map(|files| files.track_mobile_session(&access.session.session_id));
        run_ws_session(
            socket,
            permit,
            access,
            (frame_parts, gzip),
            heartbeat,
            dispatcher,
        )
        .await
    })
}

async fn run_ws_session(
    socket: WebSocket,
    _permit: OwnedSemaphorePermit,
    mut access: SessionGuard,
    (frame_parts, gzip): (bool, bool),
    heartbeat_interval: Duration,
    dispatcher: Arc<dyn WsRpcDispatcher>,
) {
    let mut joiner = FramePartJoiner::new();
    let mut pending_frame_bytes = 0usize;
    let mut streams: HashMap<String, StreamEntry> = HashMap::new();
    let (live_tx, mut live_rx) =
        mpsc::channel::<(String, LiveStreamMsg)>(WS_OUTPUT_WINDOW_MAX_CHUNKS);
    let (ws_tx, mut ws_rx) = socket.split();
    let mut writer = WsSessionWriter::spawn(
        ws_tx, heartbeat_interval, gzip, access.session.is_mobile_access,
    );
    let mut pending = reads::PendingRpcs::default();
    let mut flush_on_exit = false;

    loop {
        let drain_data = !writer.has_staged_data();
        tokio::select! {
            biased;
            () = access.invalidated() => {
                writer.request_close();
                break;
            }
            open = writer.progress() => {
                if !open { break; }
            }
            incoming = ws_rx.next() => {
                let Some(Ok(msg)) = incoming else {
                    break;
                };
                match msg {
                    Message::Close(_) => break,
                    Message::Ping(payload) => {
                        if !writer.send_control(Message::Pong(payload)) {
                            break;
                        }
                    }
                    Message::Pong(_) | Message::Binary(_) => {}
                    Message::Text(text) => {
                        let owned_wire;
                        let wire: &str = if frame_parts {
                            let part = text.strip_prefix(coop_contracts::SOCKET_FRAME_PART_PREFIX);
                            let next_len = pending_frame_bytes.saturating_add(part.map_or(text.len(), str::len));
                            if next_len > MAX_RPC_MESSAGE_BYTES {
                                let _ = writer
                                    .send_server_frame(
                                        &RpcServerFrame::Defect {
                                            defect: json!({ "message": "frame parts buffer exceeded 16 MiB" }),
                                        },
                                        false,
                                    );
                                flush_on_exit = true;
                                break;
                            }
                            let joined = joiner.push(text.as_str());
                            if part.is_some() {
                                pending_frame_bytes = next_len;
                                if !writer.send_control(Message::Text(joined.into())) {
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
                            &mut writer, wire, &mut access, frame_parts, &dispatcher, &mut streams, &mut pending,
                        );
                        if !keep_open {
                            break;
                        }
                    }
                }
            }
            Some(result) = pending.next(), if drain_data && !pending.is_empty() => {
                let Ok((key, id, result)) = result else { break };
                if !send_outcome(&mut writer, key, id, result, frame_parts, &mut streams, &live_tx) {
                    break;
                }
            }
            Some((key, msg)) = live_rx.recv(), if drain_data => {
                if matches!(&msg, LiveStreamMsg::Chunk(Value::String(s)) if s == RESYNC_FAILED) {
                    let error = GatewayError::ServiceUnavailable {
                        reason: "Subscription snapshot refresh failed".into(),
                    };
                    if let Some(entry) = streams.remove(&key)
                        && !writer.send_exit_err(&entry.wire_id, &error, frame_parts)
                    {
                        break;
                    }
                    continue;
                }
                if !handle_live_stream_msg(&mut writer, &mut streams, &key, msg, frame_parts) {
                    break;
                }
            }
        }
    }

    drop(pending);
    drop(streams);
    writer.finish(flush_on_exit).await;
}

fn handle_client_wire_frame(
    writer: &mut WsSessionWriter,
    wire: &str,
    access: &mut SessionGuard,
    frame_parts: bool,
    dispatcher: &Arc<dyn WsRpcDispatcher>,
    streams: &mut HashMap<String, StreamEntry>,
    pending: &mut reads::PendingRpcs,
) -> bool {
    let Ok(parsed) = serde_json::from_str::<Value>(wire) else {
        return writer.send_server_frame(
            &RpcServerFrame::Defect {
                defect: json!({ "message": "malformed RPC client frame" }),
            },
            frame_parts,
        );
    };
    let frames = match parsed {
        Value::Array(arr) => arr,
        other => vec![other],
    };
    for frame in frames {
        // A single message can contain a long batch of RPCs.
        if !access.active() {
            writer.request_close();
            return false;
        }
        if !handle_single_client_frame(
            writer,
            frame,
            &access.session,
            frame_parts,
            dispatcher,
            streams,
            pending,
        ) {
            return false;
        }
    }
    true
}

fn handle_single_client_frame(
    writer: &mut WsSessionWriter,
    mut frame: Value,
    session: &AuthenticatedSession,
    frame_parts: bool,
    dispatcher: &Arc<dyn WsRpcDispatcher>,
    streams: &mut HashMap<String, StreamEntry>,
    pending: &mut reads::PendingRpcs,
) -> bool {
    let Some(tag) = frame.get("_tag").and_then(Value::as_str) else {
        return writer.send_server_frame(
            &RpcServerFrame::Defect {
                defect: json!({ "message": "malformed RPC client frame" }),
            },
            frame_parts,
        );
    };
    match tag {
        "Ping" => writer.send_control(Message::Text(coop_contracts::SOCKET_HEARTBEAT_FRAME.into())),
        "Eof" => false,
        "Interrupt" => {
            if let Some(key) = frame.get("requestId").and_then(request_id_key) {
                pending.cancel(&key);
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
                    if !writer.send_raw_text(wire_json, frame_parts) {
                        return false;
                    }
                }
                if exit.is_some() {
                    let Some(exit_json) = encode_exit_success_json(&entry.wire_id, None) else {
                        return false;
                    };
                    if !writer.send_raw_text(exit_json, frame_parts) {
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
            let payload = frame.get_mut("payload").map_or(Value::Null, Value::take);
            handle_rpc_request(
                writer,
                (key, wire_id),
                (method, payload),
                session,
                frame_parts,
                dispatcher,
                pending,
            )
        }
        _ => true,
    }
}

fn handle_rpc_request(
    writer: &mut WsSessionWriter,
    (key, wire_id): (String, Value),
    (method, payload): (String, Value),
    session: &AuthenticatedSession,
    frame_parts: bool,
    dispatcher: &Arc<dyn WsRpcDispatcher>,
    pending: &mut reads::PendingRpcs,
) -> bool {
    if let Err(err) = check_rpc_permission(&method, session) {
        let err = crate::rpc_permissions::rpc_error(&method, err);
        return writer.send_exit_err(&wire_id, &err, frame_parts);
    }
    match pending.spawn_request(key, wire_id.clone(), method, payload, dispatcher, session) {
        reads::SpawnOutcome::Spawned => true,
        reads::SpawnOutcome::Busy => {
            let err = GatewayError::RateLimited {
                reason: "request queue full".into(),
            };
            writer.send_exit_err(&wire_id, &err, frame_parts)
        }
    }
}
