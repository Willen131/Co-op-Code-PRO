use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use coop_mcp::McpOAuthEngine;
use coop_server_runtime::ServerSecretStore;
use coop_sqlite::SqliteKernel;
use parking_lot::{Mutex, RwLock};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{Notify, mpsc};

use super::reads::{MAX_IN_FLIGHT_GENERAL_RPCS, RpcLane, classify_rpc_lane};
use super::{WsRpcDispatcher, WsRpcHub, WsRpcOutcome};
use crate::GatewayError;
use crate::auth::{
    AuthService, AuthenticatedSession, random_hex, scoped_cookie_name, unix_now_secs,
};
use crate::auth_schema::AUTH_ADMIN_CLIENT_SCOPES;
use crate::http_auth_handlers::GatewayState;
use crate::http_routes::GatewayRouter;
use crate::mobile_files::{MobileFilesConfig, MobileFilesService};
use crate::origin_guard::OriginGuardConfig;
use crate::tailscale::TailscaleController;
use crate::ws_voice::{DefaultVoiceStreamBackend, DeviceHubProxy, VoiceWsState};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;
const TEST_TIMEOUT: Duration = Duration::from_secs(5);

#[path = "tests/config.rs"]
mod config;
#[path = "tests/mobile.rs"]
mod mobile;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TestResult<Self> {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.tmp")
            .join(format!("coop-ws-hol-{tag}-{}", random_hex(8)));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct DropCounter {
    dropped: Arc<AtomicUsize>,
    notify: Arc<Notify>,
}

impl Drop for DropCounter {
    fn drop(&mut self) {
        self.dropped.fetch_add(1, Ordering::AcqRel);
        self.notify.notify_waiters();
    }
}

struct RawWsClient {
    stream: TcpStream,
    buf: Vec<u8>,
}

impl RawWsClient {
    async fn connect(addr: SocketAddr, bearer: &str) -> TestResult<Self> {
        Self::connect_mode(addr, bearer, false).await
    }

    async fn connect_mode(addr: SocketAddr, bearer: &str, parts: bool) -> TestResult<Self> {
        let mut stream = TcpStream::connect(addr).await?;
        let suffix = if parts { "&frameParts=1" } else { "" };
        let req = format!(
            "GET /ws?orchestrationProtocol=2{suffix} HTTP/1.1\r\n\
             Host: {addr}\r\n\
             Authorization: Bearer {bearer}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).await?;
        let mut buf = Vec::new();
        let mut tmp = [0u8; 1024];
        loop {
            let n = stream.read(&mut tmp).await?;
            if n == 0 {
                return Err("eof before ws handshake".into());
            }
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                buf.drain(..pos + 4);
                break;
            }
        }
        Ok(Self { stream, buf })
    }

    async fn send_json(&mut self, value: &Value) -> TestResult {
        let payload = serde_json::to_vec(value)?;
        self.send_text(&payload).await
    }

    async fn send_text(&mut self, payload: &[u8]) -> TestResult {
        let mask = [0x11u8, 0x22, 0x33, 0x44];
        let mut frame = Vec::with_capacity(payload.len() + 14);
        frame.push(0x81);
        if payload.len() < 126 {
            frame.push(0x80 | (payload.len() as u8));
        } else if payload.len() <= u16::MAX as usize {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        }
        frame.extend_from_slice(&mask);
        for (i, b) in payload.iter().enumerate() {
            frame.push(b ^ mask[i & 3]);
        }
        self.stream.write_all(&frame).await?;
        Ok(())
    }

    async fn ensure_bytes(&mut self, needed: usize) -> TestResult {
        let mut tmp = [0u8; 4096];
        while self.buf.len() < needed {
            let n = self.stream.read(&mut tmp).await?;
            if n == 0 {
                return Err("unexpected ws eof".into());
            }
            self.buf.extend_from_slice(&tmp[..n]);
        }
        Ok(())
    }

    async fn recv_json(&mut self) -> TestResult<Value> {
        tokio::time::timeout(TEST_TIMEOUT, async {
            loop {
                self.ensure_bytes(2).await?;
                let opcode = self.buf[0] & 0x0F;
                let len_byte = self.buf[1] & 0x7F;
                let (hdr_len, payload_len) = if len_byte < 126 {
                    (2usize, usize::from(len_byte))
                } else if len_byte == 126 {
                    self.ensure_bytes(4).await?;
                    (
                        4,
                        usize::from(u16::from_be_bytes([self.buf[2], self.buf[3]])),
                    )
                } else {
                    self.ensure_bytes(10).await?;
                    let mut arr = [0u8; 8];
                    arr.copy_from_slice(&self.buf[2..10]);
                    (10, usize::try_from(u64::from_be_bytes(arr))?)
                };
                self.ensure_bytes(hdr_len + payload_len).await?;
                let body = self.buf[hdr_len..hdr_len + payload_len].to_vec();
                self.buf.drain(..hdr_len + payload_len);
                if opcode == 0x1 {
                    return Ok(serde_json::from_slice(&body)?);
                }
                if opcode == 0x8 {
                    return Err("received close frame".into());
                }
            }
        })
        .await?
    }
}

struct BlockingTestDispatcher {
    entered_tx: mpsc::UnboundedSender<String>,
    release_slow: Arc<Notify>,
    dropped_slow: Arc<AtomicUsize>,
    dropped_notify: Arc<Notify>,
    terminal_writes: Arc<Mutex<Vec<String>>>,
    release_first_terminal: Arc<Notify>,
}

impl BlockingTestDispatcher {
    fn new() -> (Arc<Self>, mpsc::UnboundedReceiver<String>) {
        let (entered_tx, entered_rx) = mpsc::unbounded_channel();
        let disp = Arc::new(Self {
            entered_tx,
            release_slow: Arc::new(Notify::new()),
            dropped_slow: Arc::new(AtomicUsize::new(0)),
            dropped_notify: Arc::new(Notify::new()),
            terminal_writes: Arc::new(Mutex::new(Vec::new())),
            release_first_terminal: Arc::new(Notify::new()),
        });
        (disp, entered_rx)
    }

    async fn wait_dropped_at_least(&self, count: usize) -> TestResult {
        tokio::time::timeout(TEST_TIMEOUT, async {
            loop {
                let notified = self.dropped_notify.notified();
                if self.dropped_slow.load(Ordering::Acquire) >= count {
                    return;
                }
                notified.await;
            }
        })
        .await?;
        Ok(())
    }
}

impl WsRpcDispatcher for BlockingTestDispatcher {
    fn dispatch<'a>(
        &'a self,
        method: &'a str,
        payload: Value,
        _session: &'a AuthenticatedSession,
    ) -> Pin<Box<dyn Future<Output = Result<WsRpcOutcome, GatewayError>> + Send + 'a>> {
        Box::pin(async move {
            let is_slow = payload.get("slow").and_then(Value::as_bool) == Some(true);
            if payload["oversized"] == true {
                return Ok(WsRpcOutcome::Unary(Value::String(
                    "x".repeat(16 * 1024 * 1024),
                )));
            }
            if method == "terminal.attach" {
                let chunks = (0..10).map(|i| json!({ "seq": i })).collect();
                return Ok(WsRpcOutcome::Stream {
                    chunks,
                    is_terminal: false,
                });
            }
            if method == "terminal.write" {
                let data = payload["data"].as_str().unwrap_or("").to_owned();
                let _ = self.entered_tx.send(format!("terminal.write:{data}"));
                if is_slow {
                    self.release_first_terminal.notified().await;
                }
                self.terminal_writes.lock().push(data);
                return Ok(WsRpcOutcome::Unary(Value::Null));
            }
            if is_slow {
                let _guard = DropCounter {
                    dropped: Arc::clone(&self.dropped_slow),
                    notify: Arc::clone(&self.dropped_notify),
                };
                let _ = self.entered_tx.send(method.to_owned());
                self.release_slow.notified().await;
                return Ok(WsRpcOutcome::Unary(json!({ "method": method, "ok": true })));
            }
            Ok(WsRpcOutcome::Unary(json!({
                "method": method,
                "type": payload.get("type").cloned().unwrap_or(Value::Null),
                "ok": true,
            })))
        })
    }
}

async fn spawn_test_server(
    tag: &str,
    dispatcher: Arc<dyn WsRpcDispatcher>,
) -> TestResult<(TempDir, SocketAddr, Arc<GatewayState>, String, String)> {
    let dir = TempDir::new(tag)?;
    let sqlite = Arc::new(SqliteKernel::open(&dir.0.join("state.sqlite"))?);
    let secrets = Arc::new(ServerSecretStore::new(dir.0.join("secrets"))?);
    let auth = Arc::new(AuthService::new(
        sqlite,
        secrets,
        scoped_cookie_name(18111, Some(tag)),
        None,
        None,
    )?);
    let scopes: Vec<String> = AUTH_ADMIN_CLIENT_SCOPES
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    let (token, claims) = auth.issue_session(
        "test-user",
        scopes,
        "bearer-access-token",
        None,
        false,
        unix_now_secs(),
    )?;
    let state = Arc::new(GatewayState {
        environment_id: String::from("env_ws_hol"),
        server_port: 18111,
        origin_guard: Arc::new(RwLock::new(OriginGuardConfig::default())),
        auth: Arc::clone(&auth),
        ws_rpc: Arc::new(WsRpcHub::new(Arc::clone(&auth), dispatcher)),
        ws_voice: Arc::new(VoiceWsState {
            auth: Arc::clone(&auth),
            backend: Arc::new(DefaultVoiceStreamBackend::default()),
        }),
        device_hub: Arc::new(DeviceHubProxy::new(Arc::clone(&auth), None)),
        mobile_files: Arc::new(MobileFilesService::new(MobileFilesConfig::default())),
        tailscale: Arc::new(TailscaleController::system()),
        mcp_oauth: Arc::new(McpOAuthEngine::generate_random(true)),
        mcp_router: None,
        desktop_mobile_token: None,
        desktop_readiness_secret: None,
        mobile_enabled: Arc::new(RwLock::new(false)),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let router = GatewayRouter::build(Arc::clone(&state));
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    Ok((dir, addr, state, token, claims.sid))
}

#[test]
fn single_large_stream_frame_bypasses_only_the_pending_queue() -> TestResult {
    use crate::ws_rpc_window::{MAX_PENDING_STREAM_BYTES, SerializedStreamWindow};
    let mut window = SerializedStreamWindow::new(true);
    let size = MAX_PENDING_STREAM_BYTES + 1;
    let frame = window
        .enqueue_frame("x".repeat(size), None)?
        .ok_or("frame stalled")?;
    assert_eq!(frame.len(), size);
    assert!(matches!(
        window.enqueue_frame("y".repeat(size), None),
        Err(GatewayError::PayloadTooLarge {
            max_bytes: MAX_PENDING_STREAM_BYTES
        })
    ));
    assert!(window.enqueue_frame("tail".into(), None)?.is_none());
    assert_eq!(window.on_ack().0, ["tail"]);
    Ok(())
}

fn live_dispatcher(home: &TempDir) -> TestResult<crate::ws_rpc_live::LiveWsRpcDispatcher> {
    use crate::ws_rpc_live::{LiveWsRpcConfig, LiveWsRpcDispatcher};
    Ok(LiveWsRpcDispatcher::new(
        LiveWsRpcConfig {
            environment_id: "limit".into(),
            home_dir: home.0.clone(),
            cwd: home.0.display().to_string(),
            server_mode: crate::ServerMode::Desktop,
            bind_host: "127.0.0.1".into(),
            cookie_name: "limit".into(),
        },
        Arc::new(SqliteKernel::open(&home.0.join("live.sqlite"))?),
        Default::default(),
    ))
}

#[tokio::test]
async fn lag_refresh_failure_is_an_rpc_exit_and_keeps_the_socket_open() -> TestResult {
    let home = TempDir::new("shell-lag")?;
    let live = live_dispatcher(&home)?;
    let shell = live.shell_store();
    let (_dir, addr, _auth, token, _) = spawn_test_server("shell-lag", Arc::new(live)).await?;
    let mut client = RawWsClient::connect(addr, &token).await?;
    client
        .send_json(&json!({
            "_tag":"Request", "id":"shell", "tag":"orchestration.subscribeShell", "payload":{}
        }))
        .await?;
    for kind in ["snapshot", "synchronized"] {
        assert_eq!(client.recv_json().await?["values"][0]["kind"], kind);
    }
    // Keep the current-thread executor parked until the broadcast overflows
    // and its recovery read can no longer open the database.
    shell.dispatch_command(&json!({
        "type":"thread.create","commandId":"create","projectId":"p","threadId":"t","title":"first"
    }))?;
    for n in 0..256 {
        shell.dispatch_command(&json!({
            "type":"thread.metadata.update","commandId":format!("update-{n}"),
            "threadId":"t","title":format!("title-{n}")
        }))?;
    }
    shell.sqlite().shutdown()?;
    let exit = client.recv_json().await?;
    assert_eq!(exit["_tag"], "Exit");
    assert_eq!(exit["requestId"], "shell");
    assert_eq!(exit["exit"]["_tag"], "Failure");
    client.send_json(&json!({"_tag":"Ping"})).await?;
    assert_eq!(client.recv_json().await?["_tag"], "Pong");
    Ok(())
}

#[tokio::test]
async fn rpc_message_limit_covers_unsplit_and_reassembled_text() -> TestResult {
    let home = TempDir::new("wire-limit")?;
    let live = live_dispatcher(&home)?;
    let (_dir, addr, _auth, token, _) = spawn_test_server("wire-limit", Arc::new(live)).await?;
    let limit = 16 * 1024 * 1024;
    let mut ping = br#"{"_tag":"Ping"}"#.to_vec();
    ping.resize(limit, b' ');
    let mut plain = RawWsClient::connect(addr, &token).await?;
    plain.send_text(&ping).await?;
    assert_eq!(plain.recv_json().await?["_tag"], "Pong");
    // An oversized header alone must fail before allocating or reading its body.
    let mut header = vec![0x81, 0xff];
    header.extend_from_slice(&((limit + 1) as u64).to_be_bytes());
    header.extend_from_slice(&[1, 2, 3, 4]);
    plain.stream.write_all(&header).await?;
    let result = tokio::time::timeout(TEST_TIMEOUT, plain.stream.read_u8()).await?;
    assert!(
        matches!(result, Err(e) if matches!(e.kind(), std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset))
    );

    let mut split = RawWsClient::connect_mode(addr, &token, true).await?;
    let mut part = vec![0x1e];
    part.extend_from_slice(&ping[..limit / 2]);
    for extra in [0, 1] {
        split.send_text(&part).await?;
        assert_eq!(split.recv_json().await?["_tag"], "Pong");
        split.send_text(&ping[limit / 2 - extra..]).await?;
        let reply = split.recv_json().await?;
        assert_eq!(reply["_tag"], if extra == 0 { "Pong" } else { "Defect" });
    }
    Ok(())
}

#[test]
fn classify_rpc_lane_routes_urgent_stop_terminal_and_general_reads() {
    assert_eq!(
        classify_rpc_lane(
            "orchestration.dispatchCommand",
            &json!({ "type": "run.interrupt" })
        ),
        RpcLane::Urgent
    );
    assert_eq!(
        classify_rpc_lane(
            "orchestration.dispatchCommand",
            &json!({ "type": "thread.stop" })
        ),
        RpcLane::Urgent
    );
    assert_eq!(
        classify_rpc_lane(
            "orchestration.dispatchCommand",
            &json!({ "type": "subagent.stop" })
        ),
        RpcLane::Urgent
    );
    assert_eq!(
        classify_rpc_lane(
            "orchestration.dispatchCommand",
            &json!({ "type": "provider-session.detach" })
        ),
        RpcLane::Urgent
    );
    assert_eq!(
        classify_rpc_lane("orchestration.forceStopThread", &json!({})),
        RpcLane::Urgent
    );
    assert_eq!(
        classify_rpc_lane("server.probe", &json!({})),
        RpcLane::Urgent
    );
    assert_eq!(
        classify_rpc_lane("terminal.write", &json!({})),
        RpcLane::Terminal
    );
    assert_eq!(
        classify_rpc_lane("terminal.resize", &json!({})),
        RpcLane::Terminal
    );
    assert_eq!(
        classify_rpc_lane("orchestration.subscribeThread", &json!({})),
        RpcLane::General
    );
    assert_eq!(
        classify_rpc_lane("orchestration.subscribeShell", &json!({})),
        RpcLane::General
    );
    assert_eq!(
        classify_rpc_lane("orchestration.getTurnItem", &json!({})),
        RpcLane::General
    );
    assert_eq!(
        classify_rpc_lane("orchestration.searchThreads", &json!({})),
        RpcLane::General
    );
    assert_eq!(
        classify_rpc_lane(
            "orchestration.dispatchCommand",
            &json!({ "type": "message.dispatch" })
        ),
        RpcLane::General
    );
}

#[tokio::test]
async fn slow_db_rpcs_do_not_block_ping_ack_interrupt_or_urgent_stop() -> TestResult {
    let (disp, mut entered) = BlockingTestDispatcher::new();
    let (_dir, addr, _auth, token, _sid) = spawn_test_server("hol-unblock", disp.clone()).await?;
    let mut ws = RawWsClient::connect(addr, &token).await?;

    // Open a 10-chunk stream to fill the 8-chunk ACK window.
    ws.send_json(&json!({
        "_tag": "Request", "id": "stream-1", "tag": "terminal.attach", "payload": {}
    }))
    .await?;
    for expected_seq in 0..8 {
        let chunk = ws.recv_json().await?;
        assert_eq!(chunk["_tag"], "Chunk");
        assert_eq!(chunk["requestId"], "stream-1");
        assert_eq!(chunk["values"][0]["seq"], expected_seq);
    }

    // Fire 4 slow DB/write RPCs on the same socket.
    for (id, method, payload) in [
        (
            "slow-sub",
            "orchestration.subscribeThread",
            json!({ "slow": true }),
        ),
        (
            "slow-search",
            "orchestration.searchThreads",
            json!({ "slow": true }),
        ),
        (
            "slow-item",
            "orchestration.getTurnItem",
            json!({ "slow": true }),
        ),
        (
            "slow-cmd",
            "orchestration.dispatchCommand",
            json!({ "type": "message.dispatch", "slow": true }),
        ),
    ] {
        ws.send_json(&json!({ "_tag": "Request", "id": id, "tag": method, "payload": payload }))
            .await?;
    }
    for _ in 0..4 {
        tokio::time::timeout(TEST_TIMEOUT, entered.recv())
            .await?
            .ok_or("missing slow entry")?;
    }

    // While all 4 are blocked, Ping, Ack, Interrupt, and urgent stops must respond immediately.
    ws.send_json(&json!({ "_tag": "Ping" })).await?;
    assert_eq!(ws.recv_json().await?["_tag"], "Pong");

    ws.send_json(&json!({ "_tag": "Ack", "requestId": "stream-1" }))
        .await?;
    let next_chunk = ws.recv_json().await?;
    assert_eq!(next_chunk["requestId"], "stream-1");
    assert_eq!(next_chunk["values"][0]["seq"], 8);

    ws.send_json(&json!({
        "_tag": "Request", "id": "stop-1", "tag": "orchestration.dispatchCommand",
        "payload": { "type": "run.interrupt", "threadId": "t1" }
    }))
    .await?;
    let stop1 = ws.recv_json().await?;
    assert_eq!(stop1["requestId"], "stop-1");
    assert_eq!(stop1["exit"]["_tag"], "Success");

    ws.send_json(&json!({
        "_tag": "Request", "id": "stop-2", "tag": "orchestration.dispatchCommand",
        "payload": { "type": "thread.stop", "threadId": "t1" }
    }))
    .await?;
    let stop2 = ws.recv_json().await?;
    assert_eq!(stop2["requestId"], "stop-2");
    assert_eq!(stop2["exit"]["_tag"], "Success");

    // Interrupting slow-sub aborts its spawned task immediately.
    ws.send_json(&json!({ "_tag": "Interrupt", "requestId": "slow-sub" }))
        .await?;
    disp.wait_dropped_at_least(1).await?;

    // Release the remaining 3 slow RPCs and confirm slow-sub never emits a frame.
    disp.release_slow.notify_waiters();
    let mut completed = Vec::new();
    for _ in 0..3 {
        let frame = ws.recv_json().await?;
        assert_eq!(frame["_tag"], "Exit");
        let rid = frame["requestId"].as_str().ok_or("str id")?.to_owned();
        completed.push(rid);
    }
    completed.sort();
    assert_eq!(completed, vec!["slow-cmd", "slow-item", "slow-search"]);
    Ok(())
}

#[tokio::test]
async fn json_array_batch_unblocks_ping_and_urgent_stop_ahead_of_slow_reads() -> TestResult {
    let (disp, mut entered) = BlockingTestDispatcher::new();
    let (_dir, addr, _auth, token, _sid) = spawn_test_server("batch-hol", disp.clone()).await?;
    let mut ws = RawWsClient::connect(addr, &token).await?;

    ws.send_json(&json!([
        { "_tag": "Request", "id": "b-shell", "tag": "orchestration.subscribeShell", "payload": { "slow": true } },
        { "_tag": "Request", "id": "b-search", "tag": "orchestration.searchThreads", "payload": { "slow": true } },
        { "_tag": "Request", "id": "b-stop", "tag": "orchestration.dispatchCommand", "payload": { "type": "run.interrupt" } },
        { "_tag": "Ping" }
    ]))
    .await?;

    for _ in 0..2 {
        tokio::time::timeout(TEST_TIMEOUT, entered.recv())
            .await?
            .ok_or("missing batch slow entry")?;
    }

    let mut saw_pong = false;
    let mut saw_stop = false;
    for _ in 0..2 {
        let frame = ws.recv_json().await?;
        if frame["_tag"] == "Pong" {
            saw_pong = true;
        } else if frame["_tag"] == "Exit" && frame["requestId"] == "b-stop" {
            assert_eq!(frame["exit"]["_tag"], "Success");
            saw_stop = true;
        }
    }
    assert!(saw_pong && saw_stop);

    disp.release_slow.notify_waiters();
    let mut batch_done = Vec::new();
    for _ in 0..2 {
        let frame = ws.recv_json().await?;
        batch_done.push(frame["requestId"].as_str().ok_or("id")?.to_owned());
    }
    batch_done.sort();
    assert_eq!(batch_done, vec!["b-search", "b-shell"]);
    Ok(())
}

#[tokio::test]
async fn urgent_stop_succeeds_even_when_general_pool_is_saturated() -> TestResult {
    let (disp, mut entered) = BlockingTestDispatcher::new();
    let (_dir, addr, _auth, token, _sid) = spawn_test_server("urgent-cap", disp.clone()).await?;
    let mut ws = RawWsClient::connect(addr, &token).await?;

    for idx in 0..MAX_IN_FLIGHT_GENERAL_RPCS {
        ws.send_json(&json!({
            "_tag": "Request", "id": format!("g-{idx}"),
            "tag": "orchestration.searchThreads", "payload": { "slow": true }
        }))
        .await?;
    }
    for _ in 0..MAX_IN_FLIGHT_GENERAL_RPCS {
        tokio::time::timeout(TEST_TIMEOUT, entered.recv())
            .await?
            .ok_or("missing general saturation entry")?;
    }

    // One more general request hits the cap cleanly.
    ws.send_json(&json!({
        "_tag": "Request", "id": "g-overflow",
        "tag": "orchestration.searchThreads", "payload": { "slow": true }
    }))
    .await?;
    let busy = ws.recv_json().await?;
    assert_eq!(busy["requestId"], "g-overflow");
    assert_eq!(busy["exit"]["_tag"], "Failure");

    // Urgent run.interrupt still runs immediately on its isolated lane!
    ws.send_json(&json!({
        "_tag": "Request", "id": "u-stop",
        "tag": "orchestration.dispatchCommand", "payload": { "type": "run.interrupt" }
    }))
    .await?;
    let stop = ws.recv_json().await?;
    assert_eq!(stop["requestId"], "u-stop");
    assert_eq!(stop["exit"]["_tag"], "Success");

    drop(ws);
    disp.wait_dropped_at_least(MAX_IN_FLIGHT_GENERAL_RPCS)
        .await?;
    Ok(())
}

#[tokio::test]
async fn disconnect_and_session_invalidation_abort_all_spawned_tasks() -> TestResult {
    let (disp, mut entered) = BlockingTestDispatcher::new();
    let (_dir, addr, state, token, sid) = spawn_test_server("cancel-all", disp.clone()).await?;
    let mut ws = RawWsClient::connect(addr, &token).await?;

    for (id, tag) in [
        ("c-1", "orchestration.subscribeThread"),
        ("c-2", "orchestration.searchThreads"),
    ] {
        ws.send_json(
            &json!({ "_tag": "Request", "id": id, "tag": tag, "payload": { "slow": true } }),
        )
        .await?;
    }
    for _ in 0..2 {
        tokio::time::timeout(TEST_TIMEOUT, entered.recv())
            .await?
            .ok_or("missing entry")?;
    }
    state.auth.revoke_session(&sid, unix_now_secs())?;
    disp.wait_dropped_at_least(2).await?;
    Ok(())
}

#[tokio::test]
async fn terminal_writes_stay_in_fifo_order_without_blocking_ping() -> TestResult {
    let (disp, mut entered) = BlockingTestDispatcher::new();
    let (_dir, addr, _auth, token, _sid) = spawn_test_server("term-fifo", disp.clone()).await?;
    let mut ws = RawWsClient::connect(addr, &token).await?;

    ws.send_json(&json!([
        { "_tag": "Request", "id": "t-1", "tag": "terminal.write", "payload": { "data": "a", "slow": true } },
        { "_tag": "Request", "id": "t-2", "tag": "terminal.write", "payload": { "data": "b" } },
        { "_tag": "Request", "id": "t-3", "tag": "terminal.write", "payload": { "data": "c" } },
        { "_tag": "Ping" }
    ]))
    .await?;
    let first_entered = tokio::time::timeout(TEST_TIMEOUT, entered.recv())
        .await?
        .ok_or("missing first terminal write")?;
    assert_eq!(first_entered, "terminal.write:a");
    assert_eq!(ws.recv_json().await?["_tag"], "Pong");

    disp.release_first_terminal.notify_one();
    for expected_id in ["t-1", "t-2", "t-3"] {
        let frame = ws.recv_json().await?;
        assert_eq!(frame["requestId"], expected_id);
        assert_eq!(frame["exit"]["_tag"], "Success");
    }
    assert_eq!(*disp.terminal_writes.lock(), vec!["a", "b", "c"]);
    Ok(())
}

#[tokio::test]
async fn client_revocation_closes_the_sibling_dpop_socket_via_http() -> TestResult {
    use crate::auth::{WebSocketTicketUse, sign_dpop_proof};
    use futures_util::StreamExt;
    use tokio_tungstenite::{connect_async, tungstenite::Message};
    let home = TempDir::new("revoke")?;
    let (_dir, addr, state, token, _) =
        spawn_test_server("revoke", Arc::new(live_dispatcher(&home)?)).await?;
    let auth = &state.auth;
    let key = p256::ecdsa::SigningKey::random(&mut rand::rngs::OsRng);
    let now = unix_now_secs();
    let htu = format!("http://{addr}/ws");
    let (_, jkt) = sign_dpop_proof(&key, "first", "GET", &htu, now, None)?;
    let issue = || {
        auth.issue_session(
            "paired-client",
            vec!["orchestration:read".into()],
            "dpop-access-token",
            Some(jkt.clone()),
            true,
            now,
        )
    };
    let (_, selected) = issue()?;
    let (_, second) = issue()?;
    let sibling = auth.load_active_session_by_id(&second.sid, now)?;
    let (ticket, _) = auth.issue_ws_ticket(&sibling, WebSocketTicketUse::Rpc, now)?;
    let (proof, _) = sign_dpop_proof(&key, "open", "GET", &htu, now, Some(&ticket))?;
    let url = format!("ws://{addr}/ws?orchestrationProtocol=2&wsTicket={ticket}&dpop={proof}");
    let (mut ws, _) = connect_async(url).await?;
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()?
        .post(format!("http://{addr}/api/auth/clients/revoke"))
        .bearer_auth(token)
        .json(&json!({"id":selected.sid}))
        .send()
        .await?;
    assert_eq!(response.status(), 200);
    assert_eq!(response.json::<Value>().await?["revoked"], true);
    assert!(matches!(
        tokio::time::timeout(TEST_TIMEOUT, ws.next()).await?,
        Some(Ok(Message::Close(_)))
    ));
    assert!(auth.load_active_session_by_id(&second.sid, now).is_err());
    Ok(())
}

#[tokio::test]
async fn logout_only_invalidates_the_selected_session_on_a_shared_device() -> TestResult {
    use crate::auth::{SessionInvalidationEvent, WebSocketTicketUse};
    let (disp, _) = BlockingTestDispatcher::new();
    let (_dir, _, state, _, _) = spawn_test_server("device-isolation", disp).await?;
    let auth = &state.auth;
    let now = unix_now_secs();
    let issue = || {
        auth.issue_session(
            "user",
            vec!["orchestration:read".into()],
            "dpop-access-token",
            Some("same-device".into()),
            true,
            now,
        )
    };
    let (_, first) = issue()?;
    let (_, second) = issue()?;
    let sibling = auth.load_active_session_by_id(&second.sid, now)?;
    let mut events = auth.subscribe_invalidation();
    assert!(auth.revoke_session(&first.sid, now)?);
    let event = events.try_recv()?;
    assert_eq!(
        event,
        SessionInvalidationEvent::SessionRevoked {
            session_id: first.sid.clone(),
            jkt: None
        }
    );
    assert!(!event.invalidates(&sibling));
    assert!(!auth.revoke_session(&first.sid, now)?);
    assert!(matches!(
        events.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));
    assert!(auth.load_active_session_by_id(&first.sid, now).is_err());
    assert_eq!(auth.load_active_session_by_id(&second.sid, now)?, sibling);

    let mut stale = sibling;
    stale.jkt = None;
    let (ticket, _) = auth.issue_ws_ticket(&stale, WebSocketTicketUse::Rpc, now)?;
    assert!(
        auth.verify_ws_ticket(&ticket, WebSocketTicketUse::Rpc, None, "GET", "/ws", now)
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn stalled_tunnel_still_reads_ack_ping_interrupt_and_disconnect() -> TestResult {
    let (disp, mut entered) = BlockingTestDispatcher::new();
    let (_dir, addr, _, token, _) = spawn_test_server("stalled-output", disp.clone()).await?;
    let mut ws = RawWsClient::connect(addr, &token).await?;
    ws.send_json(&json!({"_tag":"Request", "id":"stream","tag":"terminal.attach","payload":{}}))
        .await?;
    for seq in 0..8 {
        assert_eq!(ws.recv_json().await?["values"][0]["seq"], seq);
    }
    for id in ["cancel", "disconnect"] {
        ws.send_json(
            &json!({"_tag":"Request","id":id,"tag":"orchestration.searchThreads",
            "payload":{"slow":true}}),
        )
        .await?;
        assert_eq!(
            tokio::time::timeout(TEST_TIMEOUT, entered.recv())
                .await?
                .as_deref(),
            Some("orchestration.searchThreads")
        );
    }

    // Read only the frame header. The writer holds the entire byte budget
    // until the tunnel drains. ACK releases another data frame behind it.
    ws.send_json(&json!({"_tag":"Request","id":"large","tag":"server.probe",
        "payload":{"oversized":true}}))
        .await?;
    tokio::time::timeout(TEST_TIMEOUT, ws.ensure_bytes(10)).await??;
    assert_eq!(ws.buf[1] & 0x7f, 127);
    ws.send_json(&json!([
        {"_tag":"Ack","requestId":"stream"},
        {"_tag":"Ping"},
        {"_tag":"Interrupt","requestId":"cancel"},
        {"_tag":"Request","id":"stop","tag":"orchestration.forceStopThread","payload":{"slow":true}}
    ]))
    .await?;
    assert_eq!(
        tokio::time::timeout(TEST_TIMEOUT, entered.recv())
            .await?
            .as_deref(),
        Some("orchestration.forceStopThread")
    );
    disp.wait_dropped_at_least(1).await?;
    assert_eq!(disp.dropped_slow.load(Ordering::Acquire), 1);
    drop(ws);
    disp.wait_dropped_at_least(3).await?;
    Ok(())
}
