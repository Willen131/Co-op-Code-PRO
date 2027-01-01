use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use axum::http::Method;
use coop_contracts::generated::http_routes::HTTP_ROUTES;
use coop_contracts::generated::ws_methods::ALL_WS_METHODS;
use coop_contracts::{
    FramePartJoiner, MOBILE_ACCESS_SUBJECT, MobileFileMode, MobileFileRequest,
    SOCKET_FRAME_PART_BYTES, SOCKET_HEARTBEAT_FRAME, decode_with_id_table,
    split_socket_frame_parts,
};
use coop_mcp::McpOAuthEngine;
use coop_server_gateway::auth::{
    AuthService, AuthenticatedSession, random_hex, scoped_cookie_name, unix_now_secs,
};
use coop_server_gateway::http_routes::{GATEWAY_ROUTE_TABLE, GatewayRouter};
use coop_server_gateway::mobile_files::{
    MOBILE_FILE_DEFAULT_CHUNK_BYTES, MobileFileResponse, MobileFileRoot, MobileFileStat,
    MobileFilesConfig, MobileFilesService, is_private_name,
};
use coop_server_gateway::origin_guard::OriginGuardConfig;
use coop_server_gateway::tailscale::{
    ServeRouteOwnership, TailscaleController, parse_mobile_serve_route, parse_tailscale_status,
};
use coop_server_gateway::ws_rpc::{
    DefaultWsRpcDispatcher, OutputWindowState, TERMINAL_OUTPUT_WINDOW_MAX_BYTES,
    WS_OUTPUT_WINDOW_MAX_CHUNKS, WsRpcHub, apply_record_id_table, check_rpc_permission,
    is_known_ws_method,
};
use coop_server_gateway::ws_voice::{
    DefaultVoiceStreamBackend, DeviceHubProxy, DeviceHubRouteKind, VoiceWsState,
    classify_device_hub_path, decode_pcm_f32_le, normalize_device_hub_path,
    sanitize_device_hub_query,
};
use coop_server_gateway::GatewayState;
use coop_server_runtime::ServerSecretStore;
use coop_sqlite::SqliteKernel;
use parking_lot::RwLock;
use serde_json::{Value, json};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TestResult<Self> {
        let dir = std::env::temp_dir().join(format!("coop-gw-wsm-{tag}-{}", random_hex(8)));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn all_42_plus_http_routes_and_all_221_ws_methods_are_covered() -> TestResult {
    assert!(GATEWAY_ROUTE_TABLE.len() >= 42);
    assert_eq!(ALL_WS_METHODS.len(), 221);
    for spec in HTTP_ROUTES {
        let axum_path = spec
            .path
            .split('/')
            .map(|seg| {
                if let Some(param) = seg.strip_prefix(':') {
                    format!("{{{param}}}")
                } else {
                    seg.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join("/");
        assert!(
            GATEWAY_ROUTE_TABLE
                .iter()
                .any(|(m, p)| *m == spec.method && *p == axum_path),
            "missing HTTP route {} {}",
            spec.method,
            spec.path
        );
    }
    for method in ALL_WS_METHODS {
        assert!(is_known_ws_method(method), "missing WS method `{method}`");
    }
    assert!(!is_known_ws_method("nonexistent.rpcMethod"));
    Ok(())
}

#[test]
fn ws_permissions_frame_parts_output_window_and_record_id_table() -> TestResult {
    let phone_session = AuthenticatedSession {
        session_id: String::from("sess_phone"),
        subject: String::from(MOBILE_ACCESS_SUBJECT),
        scopes: vec![String::from("orchestration:read"), String::from("orchestration:operate")],
        method: String::from("browser-session-cookie"),
        jkt: None,
        is_mobile_access: true,
        is_mcp_client: false,
        expires_at: unix_now_secs() + 3600,
        renewable: false,
    };
    assert!(check_rpc_permission("server.getUsageSummary", &phone_session).is_ok());
    assert!(check_rpc_permission("scheduledTasks.delete", &phone_session).is_err());

    let mcp_session = AuthenticatedSession {
        is_mcp_client: true,
        is_mobile_access: false,
        ..phone_session.clone()
    };
    assert!(check_rpc_permission("server.probe", &mcp_session).is_err());

    // 48 KiB frameParts splitting + synthetic Pong while buffering.
    let big = format!(r#"{{"_tag":"Request","id":"1","tag":"server.probe","payload":"{}"}}"#, "a".repeat(70_000));
    let parts = split_socket_frame_parts(&big, SOCKET_FRAME_PART_BYTES);
    assert!(parts.len() >= 2);
    let mut joiner = FramePartJoiner::new();
    let first = joiner.push(&parts[0]);
    assert_eq!(first, SOCKET_HEARTBEAT_FRAME);
    assert!(joiner.is_pending());
    let mut final_msg = String::new();
    for part in &parts[1..] {
        final_msg = joiner.push(part);
    }
    assert!(!joiner.is_pending());
    assert_eq!(final_msg, big);

    // 8-chunk + 64 KiB terminal output window ACK flow control.
    let mut win = OutputWindowState::new(false);
    for i in 0..10 {
        let out = win.enqueue_chunk(vec![json!({ "seq": i })]);
        if i < WS_OUTPUT_WINDOW_MAX_CHUNKS {
            assert!(out.is_some());
        } else {
            assert!(out.is_none());
        }
    }
    let (released, _) = win.on_ack();
    assert_eq!(released.len(), 1);

    let mut term_win = OutputWindowState::new(true);
    let large_chunk = vec![json!({ "data": "z".repeat(40_000) })];
    assert!(term_win.enqueue_chunk(large_chunk.clone()).is_some());
    assert!(term_win.in_flight_bytes() <= TERMINAL_OUTPUT_WINDOW_MAX_BYTES);
    assert!(term_win.enqueue_chunk(large_chunk).is_none());
    let (term_released, _) = term_win.on_ack();
    assert_eq!(term_released.len(), 1);

    // withRecordIdTable on ThreadStreamItem[snapshot].
    let raw_item = json!({
        "type": "snapshot",
        "idTable": true,
        "snapshot": {
            "thread": { "id": "t_1", "projectId": "p_1" },
            "messages": [{ "id": "m_1", "threadId": "t_1", "projectId": "p_1" }]
        }
    });
    let mut encoded = apply_record_id_table(&raw_item);
    assert!(encoded.get("ids").and_then(Value::as_array).is_some());
    decode_with_id_table(&mut encoded, Some("snapshot"))?;
    assert_eq!(encoded["snapshot"]["messages"][0]["threadId"], "t_1");
    Ok(())
}

#[test]
fn tailscale_serve_ownership_rejects_funnel_and_device_hub_sanitizes_paths() -> TestResult {
    let status_json = r#"{
        "BackendState": "Running",
        "Self": {
            "DNSName": "devbox.tail99.ts.net.",
            "TailscaleIPs": ["100.64.0.12", "fd7a:115c:a1e0::1"],
            "CapMap": { "https": [] },
            "UserID": 42
        },
        "CurrentTailnet": { "MagicDNSEnabled": true },
        "User": { "42": { "LoginName": "alice@example.com" } }
    }"#;
    let st = parse_tailscale_status(status_json)?;
    assert!(st.running);
    assert_eq!(st.dns_name.as_deref(), Some("devbox.tail99.ts.net"));
    assert_eq!(st.login_name.as_deref(), Some("alice@example.com"));

    let funnel_json = r#"{
        "AllowFunnel": { "devbox.tail99.ts.net:443": true },
        "Web": { "devbox.tail99.ts.net:443": { "Handlers": { "/": { "Proxy": "http://127.0.0.1:4200" } } } }
    }"#;
    assert_eq!(
        parse_mobile_serve_route(funnel_json, "devbox.tail99.ts.net", 4200)?,
        ServeRouteOwnership::Public
    );
    let ours_json = r#"{
        "Web": { "devbox.tail99.ts.net:443": { "Handlers": { "/": { "Proxy": "http://127.0.0.1:4200" } } } }
    }"#;
    assert_eq!(
        parse_mobile_serve_route(ours_json, "devbox.tail99.ts.net", 4200)?,
        ServeRouteOwnership::Ours
    );

    // Voice PCM validation via coop-ffi-speech.
    let pcm_bytes: Vec<u8> = [0.0f32, 0.25, -0.5, 0.75]
        .iter()
        .flat_map(|s| s.to_le_bytes())
        .collect();
    assert_eq!(decode_pcm_f32_le(&pcm_bytes)?.len(), 4);
    let out_of_range: Vec<u8> = 2.5f32.to_le_bytes().to_vec();
    assert!(decode_pcm_f32_le(&out_of_range).is_err());

    // DeviceHubProxy path normalization, allowlists & query stripping.
    assert!(normalize_device_hub_path("api/devices/%2f../etc/passwd").is_err());
    assert!(normalize_device_hub_path("api/devices/../secret").is_err());
    let norm = normalize_device_hub_path("api/devices/sim1/screenshot")?;
    assert_eq!(
        classify_device_hub_path(&norm, &Method::GET, false)?,
        DeviceHubRouteKind::ReadHttp
    );
    assert_eq!(
        classify_device_hub_path("/vendor/serve-sim/helper/ws", &Method::GET, true)?,
        DeviceHubRouteKind::OperateWs
    );
    assert_eq!(
        sanitize_device_hub_query(Some("wsTicket=secret&fps=30&hostId=h1")),
        "?fps=30"
    );
    Ok(())
}

#[tokio::test]
async fn mobile_files_256kib_chunk_streaming_and_toctou_rejection() -> TestResult {
    let dir = TempDir::new("mobile-files")?;
    let root_dir = dir.0.join("project");
    std::fs::create_dir_all(&root_dir)?;
    let sample_path = root_dir.join("bundle.bin");
    let total_len = 600 * 1024usize;
    let payload: Vec<u8> = (0..total_len).map(|i| (i % 251) as u8).collect();
    std::fs::write(&sample_path, &payload)?;

    assert!(is_private_name(".env"));
    assert!(is_private_name("id_rsa"));
    assert!(is_private_name("state.sqlite"));
    assert!(is_private_name("CON"));

    let svc = Arc::new(MobileFilesService::new(MobileFilesConfig {
        mode: MobileFileMode::Project,
        roots: vec![MobileFileRoot {
            name: String::from("project"),
            path: root_dir.clone(),
        }],
        excluded_dirs: Vec::new(),
    }));

    let stat_resp = svc
        .handle_request(MobileFileRequest::Stat {
            root: Some(String::from("project")),
            path: Some(String::from("bundle.bin")),
        })
        .await?;
    let MobileFileResponse::Json(stat_val) = stat_resp else {
        return Err("expected JSON response for stat".into());
    };
    let stat: MobileFileStat = serde_json::from_value(stat_val)?;
    assert_eq!(stat.size, u64::try_from(total_len)?);
    assert_eq!(stat.revision.split('.').count(), 5);

    // Stream full 600 KiB file in 256 KiB chunks.
    let mut reassembled = Vec::with_capacity(total_len);
    let mut offset = 0u64;
    let mut chunks_read = 0usize;
    while offset < stat.size {
        let resp = svc
            .handle_request(MobileFileRequest::Chunk {
                root: Some(String::from("project")),
                path: Some(String::from("bundle.bin")),
                offset,
                length: MOBILE_FILE_DEFAULT_CHUNK_BYTES,
                revision: stat.revision.clone(),
            })
            .await?;
        let MobileFileResponse::Bytes { bytes, .. } = resp else {
            return Err("expected bytes for chunk".into());
        };
        assert!(bytes.len() <= usize::try_from(MOBILE_FILE_DEFAULT_CHUNK_BYTES)?);
        offset += u64::try_from(bytes.len())?;
        reassembled.extend_from_slice(&bytes);
        chunks_read += 1;
    }
    assert_eq!(chunks_read, 3);
    assert_eq!(reassembled, payload);

    // Reject chunks exceeding 1 MiB cap.
    assert!(
        svc.handle_request(MobileFileRequest::Chunk {
            root: Some(String::from("project")),
            path: Some(String::from("bundle.bin")),
            offset: 0,
            length: 1_048_577,
            revision: stat.revision.clone(),
        })
        .await
        .is_err()
    );

    // TOCTOU verification: mutate file between pre-read check and post-read verification -> rejected!
    let toctou = svc.read_chunk_with_hook(
        Some("project"),
        Some("bundle.bin"),
        0,
        MOBILE_FILE_DEFAULT_CHUNK_BYTES,
        &stat.revision,
        Some(|path: &std::path::Path| {
            let _ = std::fs::write(path, b"mutated-mid-read-shorter");
        }),
    );
    assert!(toctou.is_err(), "TOCTOU mutation mid-read must fail verification");
    Ok(())
}

#[tokio::test]
async fn live_http_mobile_files_and_ws_protocol_v2_enforcement() -> TestResult {
    let dir = TempDir::new("live-mobile-ws")?;
    let root_dir = dir.0.join("shared");
    std::fs::create_dir_all(&root_dir)?;
    let data: Vec<u8> = (0..(300 * 1024usize)).map(|i| (i % 199) as u8).collect();
    std::fs::write(root_dir.join("clip.dat"), &data)?;

    let sqlite = Arc::new(SqliteKernel::open(&dir.0.join("state.sqlite"))?);
    let secrets = Arc::new(ServerSecretStore::new(dir.0.join("secrets"))?);
    let auth = Arc::new(AuthService::new(
        sqlite,
        secrets,
        scoped_cookie_name(18081, Some("live")),
        None,
        None,
    )?);
    let now = unix_now_secs();
    let (phone_tok, _) = auth.issue_session(
        MOBILE_ACCESS_SUBJECT,
        vec![String::from("orchestration:read"), String::from("orchestration:operate")],
        "browser-session-cookie",
        None,
        false,
        now,
    )?;

    let mobile_files = Arc::new(MobileFilesService::new(MobileFilesConfig {
        mode: MobileFileMode::Project,
        roots: vec![MobileFileRoot {
            name: String::from("shared"),
            path: root_dir,
        }],
        excluded_dirs: Vec::new(),
    }));
    let state = Arc::new(GatewayState {
        environment_id: String::from("env_live_1"),
        server_port: 18081,
        origin_guard: Arc::new(RwLock::new(OriginGuardConfig::default())),
        auth: Arc::clone(&auth),
        ws_rpc: Arc::new(WsRpcHub::new(
            Arc::clone(&auth),
            Arc::new(DefaultWsRpcDispatcher),
        )),
        ws_voice: Arc::new(VoiceWsState {
            auth: Arc::clone(&auth),
            backend: Arc::new(DefaultVoiceStreamBackend::default()),
        }),
        device_hub: Arc::new(DeviceHubProxy::new(Arc::clone(&auth), None)),
        mobile_files,
        tailscale: Arc::new(TailscaleController::system()),
        mcp_oauth: Arc::new(McpOAuthEngine::generate_random(true)),
        mcp_router: None,
        desktop_mobile_token: None,
        desktop_readiness_secret: None,
        mobile_enabled: Arc::new(RwLock::new(true)),
    });

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let router = GatewayRouter::build(state.clone());
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    let client = reqwest::Client::builder().no_proxy().build()?;
    let post = || {
        client
            .post(format!("http://{addr}/api/mobile/files"))
            .bearer_auth(&phone_tok)
    };
    let unpaired = post().json(&json!({"action":"roots"})).send().await?;
    assert_eq!(unpaired.status(), 403);
    {
        let mut guard = state.origin_guard.write();
        guard.desktop_mobile_access = true;
        guard.paired_mobile_origin = Some("https://pc.tail.ts.net".into());
        guard.paired_mobile_login = Some("alice@example.com".into());
    }
    let phone = || {
        post()
            .header("host", "pc.tail.ts.net")
            .header("origin", "https://pc.tail.ts.net")
            .header("x-forwarded-proto", "https")
            .header("tailscale-user-login", "alice@example.com")
    };
    let stat_resp = phone()
        .json(&json!({ "action": "stat", "root": "shared", "path": "clip.dat" }))
        .send()
        .await?;
    assert_eq!(stat_resp.status(), 200);
    let stat: MobileFileStat = stat_resp.json().await?;
    assert_eq!(stat.size, 300 * 1024);

    let chunk_resp = phone()
        .json(&json!({
            "action": "chunk",
            "root": "shared",
            "path": "clip.dat",
            "offset": 0,
            "length": MOBILE_FILE_DEFAULT_CHUNK_BYTES,
            "revision": stat.revision,
        }))
        .send()
        .await?;
    assert_eq!(chunk_resp.status(), 200);
    assert!(chunk_resp.headers().contains_key("x-coop-file-revision"));
    let chunk_bytes = chunk_resp.bytes().await?;
    assert_eq!(chunk_bytes.len(), 256 * 1024);
    assert_eq!(&chunk_bytes[..], &data[..256 * 1024]);

    // WS upgrade without orchestrationProtocol=2 returns 426 Upgrade Required.
    let ws_bad = client
        .get(format!("http://{addr}/ws?orchestrationProtocol=1"))
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
        .send()
        .await?;
    assert_eq!(ws_bad.status(), 426);
    Ok(())
}
