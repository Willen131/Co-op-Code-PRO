use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use coop_mcp::McpOAuthEngine;
use coop_server_gateway::auth::{AuthService, random_hex, scoped_cookie_name, unix_now_secs};
use coop_server_gateway::auth_schema::AUTH_ADMIN_CLIENT_SCOPES;
use coop_server_gateway::http_routes::GatewayRouter;
use coop_server_gateway::mobile_files::{MobileFilesConfig, MobileFilesService};
use coop_server_gateway::origin_guard::{OriginGuardConfig, ServerMode};
use coop_server_gateway::tailscale::TailscaleController;
use coop_server_gateway::ws_rpc::WsRpcHub;
use coop_server_gateway::ws_voice::{DefaultVoiceStreamBackend, DeviceHubProxy, VoiceWsState};
use coop_server_gateway::{GatewayState, LiveWsRpcConfig, LiveWsRpcDispatcher};
use coop_server_runtime::ServerSecretStore;
use coop_server_runtime::coop_pty::PtySessionPool;
use coop_sqlite::SqliteKernel;
use parking_lot::RwLock;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TestResult<Self> {
        let dir = std::env::temp_dir().join(format!("coop-ws-live-{tag}-{}", random_hex(8)));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct TestWsClient {
    stream: TcpStream,
    buf: Vec<u8>,
}

impl TestWsClient {
    async fn connect(addr: SocketAddr, path: &str, bearer: &str) -> TestResult<Self> {
        let mut stream = TcpStream::connect(addr).await?;
        let req = format!(
            "GET {path} HTTP/1.1\r\n\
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
                let header = String::from_utf8_lossy(&buf[..pos]);
                if !header.starts_with("HTTP/1.1 101") {
                    return Err(format!("expected 101, got: {header}").into());
                }
                buf.drain(..pos + 4);
                break;
            }
        }
        Ok(Self { stream, buf })
    }

    async fn send_json(&mut self, value: &Value) -> TestResult {
        let payload = serde_json::to_vec(value)?;
        let mask = [0x12u8, 0x34, 0x56, 0x78];
        let mut frame = Vec::with_capacity(payload.len() + 14);
        frame.push(0x81); // FIN + text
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
        for (idx, b) in payload.iter().enumerate() {
            frame.push(b ^ mask[idx & 3]);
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
        loop {
            self.ensure_bytes(2).await?;
            let opcode = self.buf[0] & 0x0F;
            let len_byte = self.buf[1] & 0x7F;
            let (hdr_len, payload_len) = if len_byte < 126 {
                (2usize, usize::from(len_byte))
            } else if len_byte == 126 {
                self.ensure_bytes(4).await?;
                (4, usize::from(u16::from_be_bytes([self.buf[2], self.buf[3]])))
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
        }
    }
}

async fn rpc_failure(ws: &mut TestWsClient, method: &str, payload: Value) -> TestResult<Value> {
    ws.send_json(&json!({
        "_tag":"Request", "id":method, "tag":method, "payload":payload, "headers":[],
    })).await?;
    let frame = tokio::time::timeout(Duration::from_secs(5), ws.recv_json()).await??;
    assert_eq!(frame["requestId"], method);
    assert_eq!(frame["exit"]["_tag"], "Failure", "{method}: {frame}");
    let cause = &frame["exit"]["cause"][0];
    assert_eq!(cause["_tag"], "Fail", "{method}: {cause}");
    Ok(cause["error"].clone())
}

async fn verify_file_rpc_errors(
    addr: SocketAddr, auth: &AuthService, admin: &str, cwd: &std::path::Path,
) -> TestResult {
    let connect = |token| TestWsClient::connect(addr, "/ws?orchestrationProtocol=2", token);
    let mut local = connect(admin).await?;
    std::fs::write(cwd.join("binary.bundle"), b"a\0b")?;
    for (path, failure) in [
        (".", "path_not_file"), ("binary.bundle", "binary_file"),
        ("../outside", "workspace_path_outside_root"), ("missing", "operation_failed"),
    ] {
        let error = rpc_failure(&mut local, "projects.readFile", json!({
            "cwd":cwd, "relativePath":path,
        })).await?;
        assert_eq!(error["_tag"], "ProjectReadFileError", "{error}");
        assert_eq!(error["failure"], failure, "{error}");
    }
    let (phone, _) = auth.issue_session(
        coop_contracts::MOBILE_ACCESS_SUBJECT, vec!["*".into()], "bearer-access-token",
        None, false, unix_now_secs(),
    )?;
    let mut mobile = connect(&phone).await?;
    for method in ["projects.readFile", "projects.listEntries", "filesystem.browse",
        "filesystem.getMetadata", "assets.createUrl"] {
        let err = rpc_failure(&mut mobile, method, json!({
            "cwd":cwd, "directoryPath":"", "relativePath":"binary.bundle",
            "resource":{"_tag":"media-file","threadId":"t","path":"binary.bundle"},
        })).await?;
        assert_eq!(err["_tag"], "EnvironmentAuthorizationError", "{method}: {err}");
        assert_eq!(err["requiredScope"], "filesystem:read", "{method}");
    }
    let (token, _) = auth.issue_session(
        "viewer", vec!["orchestration:read".into()], "bearer-access-token", None, false, unix_now_secs(),
    )?;
    let mut viewer = connect(&token).await?;
    for (method, scope) in [
        ("projects.writeFile", "filesystem:write"),
        ("orchestration.dispatchCommand", "orchestration:operate"),
        ("assets.createUrl", "filesystem:read"),
    ] {
        let err = rpc_failure(&mut viewer, method, json!({"resource":{"_tag":"media-file"}})).await?;
        assert_eq!(err["_tag"], "EnvironmentAuthorizationError");
        assert_eq!(err["requiredScope"], scope, "{method}");
    }
    Ok(())
}

#[tokio::test]
async fn live_ws_rpc_boot_streams_stay_open_and_match_contracts() -> TestResult {
    let dir = TempDir::new("boot")?;
    let workspace = TempDir::new("workspace")?;
    let themes = dir.0.join("userdata/themes");
    std::fs::create_dir_all(&themes)?;
    for name in ["forest", "light", "coop-code"] {
        std::fs::write(themes.join(format!("{name}.json")),
            r##"{"id":"injected","name":"Forest","appearance":"dark","canvas":"#123","accent":"#abcdef"}"##)?;
    }
    std::fs::write(themes.join("invalid.json"), r#"{"name":"No colors","appearance":"dark"}"#)?;
    let sqlite = Arc::new(SqliteKernel::open(&dir.0.join("statev2.sqlite"))?);
    let secrets = Arc::new(ServerSecretStore::new(dir.0.join("secrets"))?);
    let env_id = String::from("env-liveboot-01");
    let cookie_name = scoped_cookie_name(18099, Some(&env_id));
    let auth = Arc::new(AuthService::new(
        Arc::clone(&sqlite),
        secrets,
        cookie_name.clone(),
        None,
        None,
    )?);
    let scopes: Vec<String> = AUTH_ADMIN_CLIENT_SCOPES.iter().map(|s| (*s).to_owned()).collect();
    let (token, _) = auth.issue_session(
        "desktop-user",
        scopes,
        "bearer-access-token",
        None,
        false,
        unix_now_secs(),
    )?;
    let dispatcher = Arc::new(LiveWsRpcDispatcher::new(
        LiveWsRpcConfig {
            environment_id: env_id.clone(),
            home_dir: dir.0.clone(),
            cwd: dir.0.display().to_string(),
            server_mode: ServerMode::Desktop,
            bind_host: String::from("127.0.0.1"),
            cookie_name,
        },
        Arc::clone(&sqlite),
        PtySessionPool::default(),
    ).with_attachments(Arc::new(coop_server_gateway::attachments::AttachmentStore::open(&dir.0)?)));
    let shell = dispatcher.shell_store();
    let state = Arc::new(GatewayState {
        environment_id: env_id.clone(),
        server_port: 18099,
        origin_guard: Arc::new(RwLock::new(OriginGuardConfig {
            server_mode: ServerMode::Desktop,
            ..OriginGuardConfig::default()
        })),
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

    let mut ws = TestWsClient::connect(addr, "/ws?orchestrationProtocol=2", &token).await?;

    // 1. subscribeServerConfig with Effect v4 numeric id=0
    ws.send_json(&json!({
        "_tag": "Request",
        "id": 0,
        "tag": "subscribeServerConfig",
        "payload": { "environmentThemes": true, "usageLimitSources": true },
        "headers": [],
    }))
    .await?;
    let cfg_snap = ws.recv_json().await?;
    assert_eq!(cfg_snap["_tag"], "Chunk");
    assert_eq!(cfg_snap["requestId"], json!(0));
    assert_eq!(cfg_snap["values"][0]["type"], "snapshot");
    assert_eq!(cfg_snap["values"][0]["config"]["environment"]["environmentId"], env_id);
    assert!(cfg_snap["values"][0]["config"]["providers"].as_array().is_some_and(|a| a.len() == 11));
    assert_eq!(cfg_snap["values"][0]["config"]["settings"]["mcpToolLoadingMode"], "smart");
    let themes_ev = ws.recv_json().await?;
    assert_eq!(themes_ev["values"][0]["type"], "environmentThemesUpdated");
    assert_eq!(themes_ev["values"][0]["payload"]["themes"], json!([{"id":"forest","name":"Forest","appearance":"dark","canvas":"#123","accent":"#abcdef"}]));
    let sources_ev = ws.recv_json().await?;
    assert_eq!(sources_ev["values"][0]["type"], "usageLimitSourcesUpdated");

    // 2. subscribeServerLifecycle with numeric id=1
    ws.send_json(&json!({
        "_tag": "Request",
        "id": 1,
        "tag": "subscribeServerLifecycle",
        "payload": {},
        "headers": [],
    }))
    .await?;
    let welcome = ws.recv_json().await?;
    assert_eq!(welcome["_tag"], "Chunk");
    assert_eq!(welcome["requestId"], json!(1));
    assert_eq!(welcome["values"][0]["type"], "welcome");
    assert_eq!(welcome["values"][0]["payload"]["bootstrapStatus"], "complete");
    let ready = ws.recv_json().await?;
    assert_eq!(ready["values"][0]["type"], "ready");

    // 3. orchestration.subscribeShell with numeric id=2 -> snapshot + synchronized, stays open!
    ws.send_json(&json!({
        "_tag": "Request",
        "id": 2,
        "tag": "orchestration.subscribeShell",
        "payload": { "requestCompletionMarker": true },
        "headers": [],
    }))
    .await?;
    let shell_snap = ws.recv_json().await?;
    assert_eq!(shell_snap["requestId"], json!(2));
    assert_eq!(shell_snap["values"][0]["kind"], "snapshot");
    assert_eq!(shell_snap["values"][0]["snapshot"]["schemaVersion"], 2);
    let shell_sync = ws.recv_json().await?;
    assert_eq!(shell_sync["values"][0]["kind"], "synchronized");
    let log_id = shell_snap["values"][0]["snapshot"]["eventLogId"]
        .as_str().ok_or("missing shell event log id")?;
    assert_eq!(shell_sync["values"][0]["eventLogId"], log_id);
    ws.send_json(&json!({
        "_tag":"Request", "id":"resume", "tag":"orchestration.subscribeShell",
        "payload":{"afterSequence":shell_snap["values"][0]["snapshot"]["snapshotSequence"],
                   "eventLogId":log_id,"requestCompletionMarker":true},
        "headers":[],
    })).await?;
    let resumed = ws.recv_json().await?;
    assert_eq!(resumed["values"][0]["kind"], "synchronized");
    ws.send_json(&json!({"_tag":"Interrupt","requestId":"resume"})).await?;
    ws.send_json(&json!([
        {"_tag":"Request","id":"git","tag":"subscribeVcsStatus","payload":{},"headers":[]},
        {"_tag":"Interrupt","requestId":"git"},
        {"_tag":"Ping"}
    ])).await?;
    assert_eq!(ws.recv_json().await?["_tag"], "Pong");

    // Confirm NO premature Exit arrives on open subscriptions.
    assert!(
        tokio::time::timeout(Duration::from_millis(80), ws.recv_json())
            .await
            .is_err(),
        "open subscription streams must not emit immediate Exit"
    );

    // 4. server.updateSettings persists settings.json and pushes live settingsUpdated on id=0
    ws.send_json(&json!({
        "_tag": "Request",
        "id": 3,
        "tag": "server.updateSettings",
        "payload": { "patch": { "defaultAutoPull": true } },
        "headers": [],
    }))
    .await?;
    let mut got_update_exit = false;
    let mut got_settings_push = false;
    for _ in 0..2 {
        let frame = ws.recv_json().await?;
        if frame["_tag"] == "Exit" && frame["requestId"] == json!(3) {
            assert_eq!(frame["exit"]["_tag"], "Success");
            assert_eq!(frame["exit"]["value"]["defaultAutoPull"], true);
            got_update_exit = true;
        } else if frame["_tag"] == "Chunk" && frame["requestId"] == json!(0) {
            assert_eq!(frame["values"][0]["type"], "settingsUpdated");
            assert_eq!(frame["values"][0]["payload"]["settings"]["defaultAutoPull"], true);
            got_settings_push = true;
        }
    }
    assert!(got_update_exit && got_settings_push);
    let persisted: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.0.join("userdata/settings.json"))?)?;
    assert_eq!(persisted["defaultAutoPull"], true);

    // 5. projects.mutate + orchestration.dispatchCommand persist to SQLite & push on id=2
    ws.send_json(&json!({
        "_tag": "Request",
        "id": "proj-1",
        "tag": "projects.mutate",
        "payload": {
            "type": "project.create",
            "commandId": "cmd-1",
            "projectId": "proj_live_1",
            "title": "Demo Project",
            "workspaceRoot": workspace.0.display().to_string(),
        },
        "headers": [],
    }))
    .await?;
    let mut got_proj_exit = false;
    let mut got_proj_push = false;
    for _ in 0..2 {
        let frame = ws.recv_json().await?;
        if frame["_tag"] == "Exit" && frame["requestId"] == json!("proj-1") {
            assert_eq!(frame["exit"]["value"]["id"], "proj_live_1");
            got_proj_exit = true;
        } else if frame["_tag"] == "Chunk" && frame["requestId"] == json!(2) {
            assert_eq!(frame["values"][0]["kind"], "project.updated");
            got_proj_push = true;
        }
    }
    assert!(got_proj_exit && got_proj_push);
    // Exercise the phone's restricted RPC scopes after it is allowed to upgrade.
    *state.mobile_enabled.write() = true;
    verify_file_rpc_errors(addr, &auth, &token, &workspace.0).await?;
    *state.mobile_enabled.write() = false;
    auth.notify_mobile_disabled();

    // 6. GET /api/orchestration/shell returns schemaVersion=2 and persisted project
    let http = reqwest::Client::new();
    let shell_http: Value = http
        .get(format!("http://{addr}/api/orchestration/shell"))
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(shell_http["schemaVersion"], 2);
    assert_eq!(shell_http["projects"][0]["id"], "proj_live_1");
    assert!(shell_http["archivedThreads"].is_array());

    let mutation = json!({
        "type": "project.update", "commandId": "cmd-2",
        "projectId": "proj_live_1", "title": "Updated over HTTP",
        "defaultThreadEnvMode":"worktree", "autoPull":true,
        "defaultModelSelection":{"instanceId":"codex","model":"test-model"},
        "projectIcon":{"kind":"emoji","emoji":"\u{1f331}"},
        "faviconPath":"icon.png", "scripts":[]
    });
    let (reader, _) = auth.issue_session(
        "read-only", vec![], "bearer-access-token", None, false, unix_now_secs(),
    )?;
    ws.send_json(&json!({
        "_tag":"Request","id":"stop-missing","tag":"orchestration.forceStopThread","headers":[],
        "payload":{"threadId":"not-a-thread","runId":"not-an-active-run"}
    })).await?;
    assert_eq!(ws.recv_json().await?["exit"]["_tag"], "Failure");
    for (method, payload) in [
        ("vcs.removeWorktree", json!({})),
        ("orchestration.stopWorkflow", json!({})),
        ("attachments.delete", json!({})),
    ] {
        ws.send_json(&json!({"_tag":"Request","id":"no-op","tag":method,"headers":[],"payload":payload})).await?;
        assert_eq!(ws.recv_json().await?["exit"]["_tag"], "Failure", "{method}");
    }
    let diff = http.post(format!("http://{addr}/api/pull-requests/diff"))
        .bearer_auth(&token).json(&json!({})).send().await?;
    assert!(!diff.status().is_success());
    let denied = http.get(format!("http://{addr}/api/orchestration/shell"))
        .bearer_auth(&reader).send().await?;
    assert_eq!(denied.status(), reqwest::StatusCode::FORBIDDEN);
    let pairing = format!("http://{addr}/api/auth/pairing-token");
    let (restricted, _) = auth.issue_session(
        "cloud-connect", vec!["access:write".into(), "orchestration:read".into()],
        "bearer-access-token", None, false, unix_now_secs(),
    )?;
    let (issuer, _) = auth.issue_session(
        "issuer", vec!["access:write".into(), "orchestration:read".into()],
        "bearer-access-token", None, false, unix_now_secs(),
    )?;
    for (actor, request, expected) in [
        (&restricted, json!({"scopes":["orchestration:read"]}), 401),
        (&reader, json!({}), 403),
        (&issuer, json!({"scopes":["filesystem:write"]}), 403),
        (&issuer, json!({"scopes":["orchestration:read","orchestration:read"]}), 400),
        (&issuer, json!({"access":"full-access"}), 403),
        (&issuer, json!({"scopes":["orchestration:read"]}), 200),
    ] {
        let response = http.post(&pairing).bearer_auth(actor).json(&request).send().await?;
        assert_eq!(response.status().as_u16(), expected, "{request}");
    }
    let endpoint = format!("http://{addr}/api/projects/mutate");
    let rejected = http.post(&endpoint).bearer_auth(reader).json(&mutation).send().await?;
    assert_eq!(rejected.status(), reqwest::StatusCode::FORBIDDEN);
    let updated: Value = http.post(&endpoint).bearer_auth(&token).json(&mutation)
        .send().await?.error_for_status()?.json().await?;
    assert_eq!(updated["id"], "proj_live_1");
    assert_eq!(updated["title"], "Updated over HTTP");
    for field in ["defaultThreadEnvMode","autoPull","defaultModelSelection","projectIcon","faviconPath","scripts"] {
        assert_eq!(updated[field], mutation[field], "{field}");
    }
    let pushed = ws.recv_json().await?;
    assert_eq!(pushed["requestId"], json!(2));
    assert_eq!(pushed["values"][0]["project"]["title"], updated["title"]);
    let title = sqlite.read(|db| Ok(db.query_row(
        "SELECT title FROM projection_projects WHERE project_id = ?1",
        ["proj_live_1"], |row| row.get::<_, String>(0),
    )?))?;
    assert_eq!(title, "Updated over HTTP");

    ws.send_json(&json!({
        "_tag":"Request","id":"upload","tag":"attachments.createUploadUrl","headers":[],
        "payload":{"type":"file","name":"report.pdf","mimeType":"application/pdf","sizeBytes":3}
    })).await?;
    let url = ws.recv_json().await?;
    let upload = &url["exit"]["value"];
    let id = upload["attachmentId"].as_str().ok_or("missing attachmentId")?;
    let path = upload["relativeUrl"].as_str().ok_or("missing upload URL")?;
    let posted = http.post(format!("http://{addr}{path}")).body("abc").send().await?;
    assert_eq!(posted.status(), reqwest::StatusCode::NO_CONTENT);
    ws.send_json(&json!({
        "_tag":"Request","id":"read","tag":"assets.createUrl","headers":[],
        "payload":{"resource":{"_tag":"attachment","attachmentId":id}}
    })).await?;
    let signed = ws.recv_json().await?;
    let asset = signed["exit"]["value"]["relativeUrl"].as_str().ok_or("missing asset URL")?;
    let download = format!("http://{addr}{asset}");
    assert_eq!(http.get(&download).send().await?.bytes().await?.as_ref(), b"abc");
    ws.send_json(&json!({
        "_tag":"Request","id":"delete","tag":"attachments.delete","headers":[],
        "payload":{"attachmentId":id}
    })).await?;
    assert_eq!(ws.recv_json().await?["exit"]["_tag"], "Success");
    assert_eq!(http.get(&download).send().await?.status(), reqwest::StatusCode::NOT_FOUND);

    shell.dispatch_command(&json!({
        "type":"thread.create", "commandId":"create", "threadId":"threadA",
        "projectId":"proj_live_1", "title":"Message replay"
    }))?;
    let mut stream = TestWsClient::connect(addr, "/ws?orchestrationProtocol=2", &token).await?;
    stream.send_json(&json!({
        "_tag":"Request","id":4,"tag":"orchestration.subscribeThread","headers":[],
        "payload":{"threadId":"threadA","requestCompletionMarker":true}
    })).await?;
    let snapshot = stream.recv_json().await?;
    assert_eq!(snapshot["values"][0]["kind"], "snapshot");
    let mut sequence = snapshot["values"][0]["snapshotSequence"].as_u64().ok_or("snapshot")?;
    assert_eq!(stream.recv_json().await?["values"][0]["kind"], "synchronized");
    let command = json!({
        "type":"message.dispatch","threadId":"threadA","commandId":"send","messageId":"m1",
        "text":"hello","attachments":[],"dispatchMode":{"type":"start_immediately"}
    });
    let send = json!({"_tag":"Request","id":5,"tag":"orchestration.dispatchCommand",
        "payload":command,"headers":[]});
    stream.send_json(&send).await?;
    let mut message_seen = false;
    let mut receipt = None;
    let mut provider_seen = false;
    let mut start_failed_seen = false;
    let mut error_item_seen = false;
    while !(receipt.is_some() && message_seen && provider_seen && start_failed_seen && error_item_seen) {
        let frame = stream.recv_json().await?;
        if frame["requestId"] == 5 {
            assert_eq!(frame["exit"]["_tag"], "Success");
            receipt = frame["exit"]["value"]["sequence"].as_u64();
        } else {
            stream.send_json(&json!({"_tag":"Ack","requestId":4})).await?;
            let item = &frame["values"][0];
            assert_eq!(item["kind"], "event");
            let next = item["sequence"].as_u64().ok_or("event sequence")?;
            assert!(next > sequence);
            sequence = next;
            assert_eq!(item["event"]["threadId"], "threadA");
            if item["event"]["type"] == "provider-thread.updated" {
                assert_eq!(item["event"]["payload"]["appThreadId"], "threadA");
                provider_seen = true;
            }
            if item["event"]["type"] == "message.updated" {
                assert_eq!(item["event"]["payload"]["text"], "hello");
                message_seen = true;
            }
            if item["event"]["type"] == "run.updated"
                && item["event"]["payload"]["status"] == "failed"
            {
                start_failed_seen = true;
            }
            if item["event"]["type"] == "turn-item.updated"
                && item["event"]["payload"]["type"] == "error"
            {
                error_item_seen = true;
            }
        }
    }
    assert!(message_seen && provider_seen && start_failed_seen && error_item_seen);
    let receipt_seq = receipt.ok_or("missing receipt")?;
    assert!(sequence >= receipt_seq);
    stream.send_json(&send).await?;
    let replay_seq = loop {
        let frame = stream.recv_json().await?;
        if frame["requestId"] == 5 {
            break frame["exit"]["value"]["sequence"].as_u64();
        }
        stream.send_json(&json!({"_tag":"Ack","requestId":4})).await?;
    };
    assert_eq!(replay_seq, Some(receipt_seq));
    assert_eq!(shell.thread_projection("threadA")?["messages"].as_array().map(Vec::len), Some(1));
    Ok(())
}
