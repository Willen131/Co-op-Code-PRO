//! Preview transports only accept media tickets or an authenticated client session.
use crate::{
    GatewayState,
    auth::{AuthenticatedSession, SessionInvalidationEvent, WebSocketTicketUse, unix_now_secs},
    http_auth_handlers::{gateway_err_response, request_origin_info},
};
use axum::{
    extract::{
        Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
mod browser;
mod configured;
mod controller;
mod desktop;
pub(crate) mod devices;
mod hosts;
mod rpc;
pub(crate) use browser::{Tab, Tabs};
pub(crate) use rpc::{dispatch, supports};
mod stream;
use std::{collections::HashMap, sync::Arc, time::Duration};
pub(crate) use stream::{stream, upload};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::{broadcast, watch},
};

#[cfg(test)]
mod tests;

type Params = HashMap<String, String>;
type Revocations = broadcast::Receiver<SessionInvalidationEvent>;

pub(crate) fn authenticate(
    auth: &crate::AuthService,
    headers: &HeaderMap,
    query: &Params,
    method: &str,
    path: &str,
    scope: &str,
) -> Result<AuthenticatedSession, Response> {
    let (origin, _) = request_origin_info(headers);
    let htu = format!("{origin}{path}");
    let now = unix_now_secs();
    let session = if let Some(ticket) = query.get("wsTicket") {
        let dpop = query
            .get("dpop")
            .map(String::as_str)
            .or_else(|| headers.get("dpop")?.to_str().ok());
        auth.verify_ws_ticket(ticket, WebSocketTicketUse::Media, dpop, method, &htu, now)
    } else {
        auth.authenticate_http_headers(headers, method, &htu, now)
    }
    .map_err(gateway_err_response)?;
    if session.is_mcp_client || !session.has_scope(scope) {
        return Err(StatusCode::FORBIDDEN.into_response());
    }
    Ok(session)
}

pub(crate) async fn invalidated(mut events: Revocations, session: AuthenticatedSession) {
    let ttl = session.expires_at.saturating_sub(unix_now_secs()).max(0) as u64;
    let revoked = async {
        while let Ok(event) = events.recv().await {
            match event {
                SessionInvalidationEvent::MobileDisabled if session.is_mobile_access => break,
                SessionInvalidationEvent::SessionRevoked { session_id, jkt }
                    if session_id == session.session_id
                        || (jkt.is_some() && jkt == session.jkt) =>
                {
                    break;
                }
                _ => {}
            }
        }
    };
    let _ = tokio::time::timeout(Duration::from_secs(ttl), revoked).await;
}

fn disabled() -> Response {
    (
        StatusCode::FORBIDDEN,
        [("x-coop-tunnel-disabled", "1")],
        "Preview tunnel disabled",
    )
        .into_response()
}

async fn dial(
    enabled: &watch::Receiver<bool>,
    port: u16,
    server_port: u16,
) -> Result<TcpStream, Response> {
    if !*enabled.borrow() {
        return Err(disabled());
    }
    let refused = [("x-coop-tunnel-port-refused", "1")];
    if server_port == 0 || port == server_port {
        return Err((
            StatusCode::FORBIDDEN,
            refused,
            "Cannot tunnel to this server",
        )
            .into_response());
    }
    for host in ["127.0.0.1", "::1"] {
        if let Ok(Ok(stream)) =
            tokio::time::timeout(Duration::from_secs(5), TcpStream::connect((host, port))).await
        {
            return Ok(stream);
        }
    }
    Err((StatusCode::NOT_FOUND, refused, "Loopback port unavailable").into_response())
}

pub(crate) async fn tunnel(
    State(state): State<Arc<GatewayState>>,
    Query(query): Query<Params>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let Some(port) = query
        .get("port")
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|&p| p > 0)
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let events = state.auth.subscribe_invalidation();
    let session = match authenticate(
        &state.auth,
        &headers,
        &query,
        "GET",
        "/api/preview/tunnel",
        "terminal:operate",
    ) {
        Ok(s) => s,
        Err(e) => return e,
    };
    let Some(settings) = state.ws_rpc.dispatcher.settings() else {
        return disabled();
    };
    let mut enabled = settings.preview_tunnel();
    let mut revoked = Box::pin(invalidated(events, session));
    // Each notification marks a transition. A quick off/on must also close the old socket.
    let initial = enabled.clone();
    let upstream = tokio::select! {
        biased;
        _=enabled.changed()=>return disabled(),
        _=&mut revoked=>return StatusCode::UNAUTHORIZED.into_response(),
        result=dial(&initial,port,state.server_port)=>match result{
            Ok(socket)=>socket,Err(e)=>return e
        }
    };
    ws.max_message_size(8 * 1024 * 1024)
        .on_upgrade(move |socket| async move {
            tokio::select! {
                biased;
                _=enabled.changed()=>{},
                _=revoked=>{},
                _=pump(socket,upstream)=>{}
            }
        })
}

async fn pump(socket: WebSocket, upstream: TcpStream) {
    let (mut sender, mut receiver) = socket.split();
    let (mut read, mut write) = upstream.into_split();
    let download = async {
        let mut data = [0u8; 65536];
        while let Ok(n) = read.read(&mut data).await {
            if n == 0
                || sender
                    .send(Message::Binary(data[..n].to_vec().into()))
                    .await
                    .is_err()
            {
                break;
            }
        }
    };
    let upload = async {
        while let Some(Ok(message)) = receiver.next().await {
            match message {
                Message::Binary(data) => {
                    if write.write_all(&data).await.is_err() {
                        break;
                    }
                }
                Message::Text(text) => {
                    if write.write_all(text.as_bytes()).await.is_err() {
                        break;
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
    };
    tokio::select! {_=upload=>{},_=download=>{}}
}
