//! Count every live gateway transport for orphan retirement, including quiet
//! clients. Only non-quiet WebSockets enable the stdout heartbeat.
use super::*;
use axum::extract::{ConnectInfo, Request, connect_info::Connected};
use axum::middleware::Next;
use axum::response::Response;
use axum::serve::{IncomingStream, Listener};
use std::pin::Pin;
use std::sync::OnceLock;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

pub(super) struct Observed(pub TcpListener, pub watch::Sender<usize>, pub watch::Sender<usize>);

#[derive(Clone)]
pub(super) struct Peer {
    address: SocketAddr,
    lease: Arc<OnceLock<Lease>>,
    active: watch::Sender<usize>,
}

struct Lease(watch::Sender<usize>);

impl Lease {
    fn acquire(count: &watch::Sender<usize>) -> Self {
        count.send_modify(|n| *n += 1);
        Self(count.clone())
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.0.send_modify(|count| *count -= 1);
    }
}

// Hyper hands the IO to the WebSocket task after the HTTP service returns.
pub(super) struct Transport {
    socket: tokio::net::TcpStream,
    active: watch::Sender<usize>,
    _client: Lease,
    lease: Arc<OnceLock<Lease>>,
}

impl Listener for Observed {
    type Io = Transport;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Transport, SocketAddr) {
        let (socket, addr) = Listener::accept(&mut self.0).await;
        (Transport { socket, active: self.1.clone(), _client: Lease::acquire(&self.2), lease: Arc::default() }, addr)
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.0.local_addr()
    }
}

impl Connected<IncomingStream<'_, Observed>> for Peer {
    fn connect_info(stream: IncomingStream<'_, Observed>) -> Self {
        Self {
            address: *stream.remote_addr(),
            lease: Arc::clone(&stream.io().lease),
            active: stream.io().active.clone(),
        }
    }
}

impl AsyncRead for Transport {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_read(cx, buf)
    }
}

impl AsyncWrite for Transport {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.socket).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_shutdown(cx)
    }
}

pub(super) async fn observe(ConnectInfo(peer): ConnectInfo<Peer>, mut req: Request, next: Next) -> Response {
    req.extensions_mut().insert(ConnectInfo(peer.address));
    let monitor = req.uri().path() == "/ws" && !quiet_local(&req, peer.address);
    let response = next.run(req).await;
    if monitor && response.status() == axum::http::StatusCode::SWITCHING_PROTOCOLS {
        peer.lease.get_or_init(|| Lease::acquire(&peer.active));
    }
    response
}

fn quiet_local(req: &Request, peer: SocketAddr) -> bool {
    peer.ip().is_loopback()
        && req.uri().query().is_some_and(|q| q.split('&').any(|p| p == "quietLocal=1"))
        && req.headers().get("host").and_then(|h| h.to_str().ok())
            .and_then(|h| h.parse::<axum::http::uri::Authority>().ok())
            .is_some_and(|h| coop_server_gateway::is_loopback_hostname(h.host().trim_matches(['[', ']'])))
        && !req.headers().keys().any(|h| {
            h == "forwarded" || h.as_str().starts_with("x-forwarded-") || h == "x-real-ip"
        })
}

#[test]
fn quiet_is_local_and_unforwarded() -> Result<(), Box<dyn std::error::Error>> {
    let mut req = axum::http::Request::builder()
        .uri("/ws?quietLocal=1")
        .header("host", "127.0.0.1:4567")
        .body(axum::body::Body::empty())?;
    let local = "127.0.0.1:7777".parse()?;
    assert!(quiet_local(&req, local));
    assert!(!quiet_local(&req, "192.0.2.1:7777".parse()?));
    req.headers_mut().insert("x-forwarded-for", "192.0.2.1".parse()?);
    assert!(!quiet_local(&req, local));
    Ok(())
}

#[tokio::test]
async fn transport_lease_survives_upgrade_until_disconnect() -> Result<(), Box<dyn std::error::Error>> {
    use axum::extract::WebSocketUpgrade;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let addr = listener.local_addr()?;
    let (tx, mut rx) = watch::channel(0);
    let (clients, mut client_rx) = watch::channel(0);
    let app = axum::Router::new().route("/ws", axum::routing::get(
        |ConnectInfo(_): ConnectInfo<SocketAddr>, ws: WebSocketUpgrade| async {
            ws.on_upgrade(|mut socket| async move { let _ = socket.recv().await; })
        }
    )).layer(axum::middleware::from_fn(observe));
    let task = tokio::spawn(async move {
        axum::serve(Observed(listener, tx, clients), app.into_make_service_with_connect_info::<Peer>()).await
    });
    let plain = tokio::net::TcpStream::connect(addr).await?;
    let _ = tokio::time::timeout(Duration::from_secs(5), client_rx.wait_for(|n| *n == 1)).await??;
    assert_eq!(*rx.borrow(), 0);
    drop(plain);
    let _ = tokio::time::timeout(Duration::from_secs(5), client_rx.wait_for(|n| *n == 0)).await??;
    for (path, expected) in [("/ws?quietLocal=1", 0), ("/ws", 1)] {
        let mut client = tokio::net::TcpStream::connect(addr).await?;
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
             Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
        );
        client.write_all(request.as_bytes()).await?;
        let mut status = [0; 12];
        client.read_exact(&mut status).await?;
        assert_eq!(&status, b"HTTP/1.1 101");
        assert_eq!(*rx.borrow(), expected);
        assert_eq!(*client_rx.borrow(), 1);
        drop(client);
        let _ = tokio::time::timeout(Duration::from_secs(5), client_rx.wait_for(|n| *n == 0)).await??;
        let _ = tokio::time::timeout(Duration::from_secs(5), rx.wait_for(|n| *n == 0)).await??;
    }
    task.abort();
    Ok(())
}
