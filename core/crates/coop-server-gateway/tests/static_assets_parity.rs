use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use axum::http::StatusCode;
use coop_mcp::McpOAuthEngine;
use coop_server_gateway::auth::{AuthService, scoped_cookie_name};
use coop_server_gateway::http_routes::GatewayRouter;
use coop_server_gateway::mobile_files::{MobileFilesConfig, MobileFilesService};
use coop_server_gateway::origin_guard::OriginGuardConfig;
use coop_server_gateway::static_assets::{
    AssetPathError, has_static_asset_extension, infer_mime_type, normalize_asset_path,
};
use coop_server_gateway::tailscale::TailscaleController;
use coop_server_gateway::ws_rpc::{DefaultWsRpcDispatcher, WsRpcHub};
use coop_server_gateway::ws_voice::{DefaultVoiceStreamBackend, DeviceHubProxy, VoiceWsState};
use coop_server_gateway::{GatewayState, random_hex};
use coop_server_runtime::ServerSecretStore;
use coop_sqlite::SqliteKernel;
use parking_lot::RwLock;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TestResult<Self> {
        let dir = std::env::temp_dir().join(format!("coop-static-{tag}-{}", random_hex(8)));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn build_state(dir: &std::path::Path) -> TestResult<Arc<GatewayState>> {
    let sqlite = Arc::new(SqliteKernel::open(&dir.join("state.sqlite"))?);
    let secrets = Arc::new(ServerSecretStore::new(dir.join("secrets"))?);
    let auth = Arc::new(AuthService::new(
        sqlite,
        secrets,
        scoped_cookie_name(18081, Some("static")),
        None,
        None,
    )?);
    let ws_rpc = Arc::new(WsRpcHub::new(
        Arc::clone(&auth),
        Arc::new(DefaultWsRpcDispatcher),
    ));
    let ws_voice = Arc::new(VoiceWsState {
        auth: Arc::clone(&auth),
        backend: Arc::new(DefaultVoiceStreamBackend::default()),
    });
    Ok(Arc::new(GatewayState {
        environment_id: String::from("env_static_test"),
        server_port: 18081,
        origin_guard: Arc::new(RwLock::new(OriginGuardConfig::default())),
        auth,
        ws_rpc,
        ws_voice,
        device_hub: Arc::new(DeviceHubProxy::new(Arc::new(AuthService::new(
            Arc::new(SqliteKernel::open(&dir.join("state2.sqlite"))?),
            Arc::new(ServerSecretStore::new(dir.join("secrets2"))?),
            scoped_cookie_name(18082, Some("static")),
            None,
            None,
        )?), None)),
        mobile_files: Arc::new(MobileFilesService::new(MobileFilesConfig::default())),
        tailscale: Arc::new(TailscaleController::system()),
        mcp_oauth: Arc::new(McpOAuthEngine::generate_random(true)),
        mcp_router: None,
        desktop_mobile_token: None,
        desktop_readiness_secret: None,
        mobile_enabled: Arc::new(RwLock::new(false)),
    }))
}

fn sample_bytes(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8).collect()
}

async fn send_raw_get(addr: SocketAddr, target: &str) -> TestResult<String> {
    let mut stream = TcpStream::connect(addr).await?;
    let req = format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n", addr.port());
    stream.write_all(req.as_bytes()).await?;
    let mut buf = String::new();
    stream.read_to_string(&mut buf).await?;
    Ok(buf)
}

#[test]
fn mime_normalization_and_extension_classification() {
    assert_eq!(infer_mime_type("/pkg/engine.wasm"), "application/wasm");
    assert_eq!(infer_mime_type("/pkg/a.js"), "text/javascript; charset=utf-8");
    assert_eq!(infer_mime_type("/pkg/a.mjs"), "text/javascript; charset=utf-8");
    assert_eq!(infer_mime_type("/pkg/a.css"), "text/css; charset=utf-8");
    assert_eq!(infer_mime_type("/pkg/a.map"), "application/json; charset=utf-8");
    assert_eq!(infer_mime_type("/pkg/a.webmanifest"), "application/json; charset=utf-8");
    assert_eq!(infer_mime_type("/pkg/a.mp4"), "video/mp4");
    assert_eq!(infer_mime_type("/pkg/a.mp3"), "audio/mpeg");
    assert_eq!(infer_mime_type("/pkg/a.pdf"), "application/pdf");
    assert_eq!(infer_mime_type("/pkg/a.unknown"), "application/octet-stream");

    assert!(has_static_asset_extension("/assets/app.js"));
    assert!(has_static_asset_extension("/assets/noext"));
    assert!(has_static_asset_extension("/foo.wasm"));
    assert!(has_static_asset_extension("/baz.js.map"));
    assert!(!has_static_asset_extension("/threads/42"));
    assert!(!has_static_asset_extension("/settings/general"));

    assert_eq!(normalize_asset_path("/"), Ok(String::from("/index.html")));
    assert_eq!(normalize_asset_path("/a.wasm?v=1#x"), Ok(String::from("/a.wasm")));
    assert_eq!(normalize_asset_path("/%2e%2e/etc/passwd"), Err(AssetPathError::TraversalRejected));
    assert_eq!(normalize_asset_path("/assets/..%2fsecret"), Err(AssetPathError::TraversalRejected));
    assert_eq!(normalize_asset_path("/C:/Windows/win.ini"), Err(AssetPathError::TraversalRejected));
    assert_eq!(normalize_asset_path("/a\\b.js"), Err(AssetPathError::TraversalRejected));
    assert_eq!(normalize_asset_path("/a%00.js"), Err(AssetPathError::TraversalRejected));
}

#[tokio::test]
async fn gateway_serves_wasm_range_206_416_strict_404_spa_and_blocks_traversal() -> TestResult {
    let dir = TempDir::new("e2e")?;
    let assets_dir = dir.0.join("web");
    std::fs::create_dir_all(assets_dir.join("assets"))?;
    let index_html = b"<!doctype html><html><body>coop-spa</body></html>";
    let wasm_bytes = b"\0asm\x01\0\0\0";
    let media_bytes = sample_bytes(512);
    std::fs::write(assets_dir.join("index.html"), index_html)?;
    std::fs::write(assets_dir.join("engine.wasm"), wasm_bytes)?;
    std::fs::write(assets_dir.join("video.mp4"), &media_bytes)?;
    std::fs::write(assets_dir.join("audio.mp3"), &media_bytes)?;
    std::fs::write(assets_dir.join("doc.pdf"), &media_bytes)?;

    let state = build_state(&dir.0)?;
    let router = GatewayRouter::build_with_static_assets(state, Some(assets_dir.clone()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let wasm_resp = client.get(format!("{base}/engine.wasm")).send().await?;
    assert_eq!(wasm_resp.status(), StatusCode::OK);
    assert_eq!(wasm_resp.headers().get("content-type").and_then(|v| v.to_str().ok()), Some("application/wasm"));
    assert_eq!(wasm_resp.headers().get("accept-ranges").and_then(|v| v.to_str().ok()), Some("bytes"));
    assert_eq!(wasm_resp.bytes().await?.as_ref(), wasm_bytes);

    for name in ["video.mp4", "audio.mp3", "doc.pdf"] {
        let r1 = client.get(format!("{base}/{name}")).header("Range", "bytes=0-99").send().await?;
        assert_eq!(r1.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(r1.headers().get("accept-ranges").and_then(|v| v.to_str().ok()), Some("bytes"));
        assert_eq!(r1.headers().get("content-range").and_then(|v| v.to_str().ok()), Some("bytes 0-99/512"));
        assert_eq!(r1.bytes().await?.as_ref(), &media_bytes[0..=99]);

        let r2 = client.get(format!("{base}/{name}")).header("Range", "bytes=100-").send().await?;
        assert_eq!(r2.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(r2.headers().get("content-range").and_then(|v| v.to_str().ok()), Some("bytes 100-511/512"));
        assert_eq!(r2.bytes().await?.as_ref(), &media_bytes[100..]);

        let r3 = client.get(format!("{base}/{name}")).header("Range", "bytes=-64").send().await?;
        assert_eq!(r3.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(r3.headers().get("content-range").and_then(|v| v.to_str().ok()), Some("bytes 448-511/512"));
        assert_eq!(r3.bytes().await?.as_ref(), &media_bytes[448..]);

        let r4 = client.get(format!("{base}/{name}")).header("Range", "bytes=9999-").send().await?;
        assert_eq!(r4.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(r4.headers().get("content-range").and_then(|v| v.to_str().ok()), Some("bytes */512"));
        assert_eq!(r4.headers().get("content-length").and_then(|v| v.to_str().ok()), Some("0"));
        assert!(r4.bytes().await?.is_empty());

        let r5 = client.get(format!("{base}/{name}")).header("Range", "items=0-5").send().await?;
        assert_eq!(r5.status(), StatusCode::OK);
        assert_eq!(r5.bytes().await?.as_ref(), &media_bytes[..]);
    }

    for missing in ["/assets/app.js", "/foo.wasm", "/bar.css", "/baz.js.map"] {
        let resp = client.get(format!("{base}{missing}")).send().await?;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "expected 404 for {missing}");
    }

    let spa = client.get(format!("{base}/threads/42")).send().await?;
    assert_eq!(spa.status(), StatusCode::OK);
    assert_eq!(spa.headers().get("content-type").and_then(|v| v.to_str().ok()), Some("text/html; charset=utf-8"));
    assert_eq!(spa.headers().get("cache-control").and_then(|v| v.to_str().ok()), Some("no-cache"));
    assert_eq!(spa.bytes().await?.as_ref(), index_html);

    let api_asset = client.get(format!("{base}/api/assets/engine.wasm")).send().await?;
    assert_eq!(api_asset.status(), StatusCode::OK);
    assert_eq!(api_asset.headers().get("content-type").and_then(|v| v.to_str().ok()), Some("application/wasm"));
    assert_eq!(api_asset.headers().get("x-content-type-options").and_then(|v| v.to_str().ok()), Some("nosniff"));

    let large_bytes = sample_bytes(512 * 1024);
    std::fs::write(assets_dir.join("large.bin"), &large_bytes)?;
    let l_head = client.head(format!("{base}/large.bin")).send().await?;
    assert_eq!(l_head.status(), StatusCode::OK);
    assert_eq!(l_head.headers().get("content-length").and_then(|v| v.to_str().ok()), Some("524288"));
    let l_part = client.get(format!("{base}/large.bin")).header("Range", "bytes=1024-2047").send().await?;
    assert_eq!(l_part.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(l_part.headers().get("content-range").and_then(|v| v.to_str().ok()), Some("bytes 1024-2047/524288"));
    assert_eq!(l_part.bytes().await?.as_ref(), &large_bytes[1024..=2047]);
    let l_full = client.get(format!("{base}/large.bin")).send().await?;
    assert_eq!(l_full.status(), StatusCode::OK);
    assert_eq!(l_full.bytes().await?.as_ref(), &large_bytes[..]);

    let raw_trav = send_raw_get(addr, "/%2e%2e/etc/passwd").await?;
    assert!(raw_trav.starts_with("HTTP/1.1 400") || raw_trav.starts_with("HTTP/1.1 404"), "unexpected: {raw_trav}");
    let raw_api_trav = send_raw_get(addr, "/api/assets/%2e%2e/secret.txt").await?;
    assert!(raw_api_trav.starts_with("HTTP/1.1 400") || raw_api_trav.starts_with("HTTP/1.1 404"), "unexpected: {raw_api_trav}");

    server.abort();
    Ok(())
}
