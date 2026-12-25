use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use coop_desktop::ipc_router::{
    DesktopIpcRouter, IpcSenderContext, LocalDesktopHostPort, PREVIEW_GET_CONFIG_CHANNEL,
    build_host_hot_swap_controller,
};
use coop_extension_mgr::{
    BrowserEngineKind, DownloadCancelToken, DownloadConfig, EMBEDDED_BROWSER_CEF_ID,
    ExtensionDownloader, InstallPolicy, ManifestVerifier, ProxyConfig, SidecarProcessHandle,
};
use coop_process_guard::{GuardedChild, SpawnSpec};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn repo_root() -> Result<PathBuf, Box<dyn std::error::Error>> {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .ok_or_else(|| "failed to resolve repo root".into())
}

fn sign_local_mirror_manifest(
    root: &Path,
    prod_manifest_path: &Path,
    download_url: &str,
) -> Result<(Vec<u8>, Vec<u8>), Box<dyn std::error::Error>> {
    let script = r#"
import base64, json, pathlib, sys
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
prod = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding='utf-8'))
prod['download_urls'] = [sys.argv[2]]
raw_manifest = (json.dumps(prod, indent=2) + '\n').encode('utf-8')
key_path = pathlib.Path.home() / '.coop-code' / 'release-keys' / 'coop-ext-ed25519.key'
seed = bytes.fromhex(key_path.read_text(encoding='utf-8').strip())
sig = Ed25519PrivateKey.from_private_bytes(seed).sign(raw_manifest)
out = {'manifest_b64': base64.b64encode(raw_manifest).decode('ascii'),
       'sig_b64': base64.b64encode(base64.b64encode(sig) + b'\n').decode('ascii')}
print(json.dumps(out))
"#;
    let out = Command::new("python")
        .current_dir(root)
        .args(["-c", script])
        .arg(prod_manifest_path)
        .arg(download_url)
        .output()?;
    if !out.status.success() {
        return Err(format!("sign helper failed: {}", String::from_utf8_lossy(&out.stderr)).into());
    }
    let parsed: Value = serde_json::from_slice(&out.stdout)?;
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD;
    let m = b64.decode(parsed["manifest_b64"].as_str().ok_or("missing manifest_b64")?)?;
    let s = b64.decode(parsed["sig_b64"].as_str().ok_or("missing sig_b64")?)?;
    Ok((m, s))
}

fn spawn_local_github_releases_mirror(
    listener: TcpListener,
    archive_path: PathBuf,
    manifest_bytes: Vec<u8>,
    sig_bytes: Vec<u8>,
) -> Arc<AtomicU64> {
    let served_archive_bytes = Arc::new(AtomicU64::new(0));
    let served_clone = Arc::clone(&served_archive_bytes);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut req_buf = [0u8; 2048];
            let Ok(n) = stream.read(&mut req_buf).await else { continue };
            let req = String::from_utf8_lossy(&req_buf[..n]);
            let path = req.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("");
            if path.ends_with("/manifest.json") {
                let hdr = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", manifest_bytes.len());
                let _ = stream.write_all(hdr.as_bytes()).await;
                let _ = stream.write_all(&manifest_bytes).await;
            } else if path.ends_with("/manifest.json.sig") {
                let hdr = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", sig_bytes.len());
                let _ = stream.write_all(hdr.as_bytes()).await;
                let _ = stream.write_all(&sig_bytes).await;
            } else if let Ok(mut file) = tokio::fs::File::open(&archive_path).await
                && let Ok(meta) = file.metadata().await
            {
                let hdr = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n", meta.len());
                let _ = stream.write_all(hdr.as_bytes()).await;
                if let Ok(copied) = tokio::io::copy(&mut file, &mut stream).await {
                    served_clone.fetch_add(copied, Ordering::SeqCst);
                }
            }
        }
    });
    served_archive_bytes
}

#[tokio::test]
#[ignore = "live 137MB official CEF SDK online hot-swap, OSR render, and zero-lock uninstall E2E"]
async fn gate3_live_cef_online_hotswap_osr_render_and_lockfree_uninstall() -> TestResult {
    let root = repo_root()?;
    let bundle_dir = root.join("dist").join("extensions").join(EMBEDDED_BROWSER_CEF_ID);
    let archive_path = bundle_dir.join("embedded-browser-win-x64.tar.zst");
    let prod_manifest_path = bundle_dir.join("manifest.json");
    assert!(archive_path.is_file(), "missing official CEF archive at {}", archive_path.display());

    let sandbox = root.join(".cache").join("gate3-live-e2e-sandbox");
    if sandbox.exists() {
        let _ = fs::remove_dir_all(&sandbox);
    }
    let ext_dir = sandbox.join("extensions");
    fs::create_dir_all(&ext_dir)?;
    let vis_dir = root.join(".tmp").join("blitz2-visual");
    fs::create_dir_all(&vis_dir)?;

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let dl_url = format!("http://127.0.0.1:{port}/embedded-browser-win-x64.tar.zst");
    let (manifest_bytes, sig_bytes) = sign_local_mirror_manifest(&root, &prod_manifest_path, &dl_url)?;
    let served_bytes = spawn_local_github_releases_mirror(
        listener,
        archive_path.clone(),
        manifest_bytes,
        sig_bytes,
    );

    async fn http_get(port: u16, path: &str) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let mut st = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
        let req = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
        st.write_all(req.as_bytes()).await?;
        let mut raw = Vec::new();
        st.read_to_end(&mut raw).await?;
        let split = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or("bad HTTP response")?;
        Ok(raw[split + 4..].to_vec())
    }
    let fetched_manifest = http_get(port, "/manifest.json").await?;
    let fetched_sig = http_get(port, "/manifest.json.sig").await?;

    let mut dl_cfg = DownloadConfig::new(&ext_dir);
    dl_cfg.proxy = ProxyConfig::None;
    dl_cfg.install_policy = InstallPolicy::default();
    let verifier = ManifestVerifier::default_release()?;
    let downloader = ExtensionDownloader::new(dl_cfg, verifier)?;
    let progress_events = Arc::new(AtomicU64::new(0));
    let progress_counter = Arc::clone(&progress_events);
    let installed = downloader
        .download_and_install(&fetched_manifest, &fetched_sig, &DownloadCancelToken::new(), move |_| {
            progress_counter.fetch_add(1, Ordering::SeqCst);
        })
        .await?;

    let expected_size = fs::metadata(&archive_path)?.len();
    assert_eq!(downloader.last_downloaded_bytes(), expected_size);
    assert_eq!(served_bytes.load(Ordering::SeqCst), expected_size);
    assert!(progress_events.load(Ordering::SeqCst) > 10);
    assert!(installed.entry_binary_path.is_file());
    let sidecar_dir = installed
        .entry_binary_path
        .parent()
        .ok_or("missing sidecar parent dir")?
        .to_path_buf();
    let installed_libcef = sidecar_dir.join("libcef.dll");
    assert!(installed_libcef.is_file(), "missing extracted bin/libcef.dll");

    let controller = build_host_hot_swap_controller(ext_dir.clone());
    let router = DesktopIpcRouter::new(Arc::new(LocalDesktopHostPort))
        .with_hot_swap(Arc::clone(&controller))
        .with_extensions_dir(ext_dir.clone());
    let sender = IpcSenderContext::main_frame("coop-code://app");

    let before = router.dispatch_invoke(&sender, PREVIEW_GET_CONFIG_CHANNEL, &json!({"query": "browserEngine"}))?;
    assert_eq!(before["activeEngine"], "system");
    assert_eq!(before["sidecarInstalled"], true);
    assert_eq!(before["signatureVerified"], true);

    let swapped = router.dispatch_invoke(
        &sender,
        PREVIEW_GET_CONFIG_CHANNEL,
        &json!({"action": "hotSwapEngine", "engine": "cef-sidecar"}),
    )?;
    assert_eq!(swapped["activeEngine"], "cef-sidecar");
    assert_eq!(controller.active_engine(), BrowserEngineKind::CefSidecar);

    let runner_py = root.join(".tmp").join("gate3_cef_hotswap_runner.py");
    if runner_py.is_file() {
        let render_out = Command::new("python")
            .current_dir(&root)
            .arg(&runner_py)
            .arg(&installed.entry_binary_path)
            .arg(&vis_dir)
            .output()?;
        if !render_out.status.success() {
            return Err(format!("CEF OSR render failed: {}", String::from_utf8_lossy(&render_out.stderr)).into());
        }
        println!("GATE3_OSR_RENDER={}", String::from_utf8_lossy(&render_out.stdout).trim());
    }

    let guarded = GuardedChild::spawn(SpawnSpec {
        program: installed.entry_binary_path.clone(),
        args: vec![
            OsString::from("--remote-debugging-pipe"),
            OsString::from("--host-pid"),
            OsString::from(std::process::id().to_string()),
        ],
        cwd: Some(sidecar_dir),
        env_clear: false,
        envs: Vec::new(),
        kill_on_parent_death: true,
        hide_window: true,
        extra_pipes: 0,
    })?;
    tokio::time::sleep(std::time::Duration::from_millis(900)).await;
    #[cfg(windows)]
    assert!(fs::remove_file(&installed_libcef).is_err(), "libcef.dll should be locked by live Chromium");

    controller.attach_sidecar(SidecarProcessHandle::from_guarded_child(guarded));
    let uninstalled = router.dispatch_invoke(
        &sender,
        PREVIEW_GET_CONFIG_CHANNEL,
        &json!({"action": "uninstallSidecar"}),
    )?;
    assert_eq!(uninstalled["activeEngine"], "system");
    assert_eq!(uninstalled["sidecarInstalled"], false);
    assert!(!ext_dir.join(EMBEDDED_BROWSER_CEF_ID).exists());
    for entry in fs::read_dir(&ext_dir)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        assert!(!name.starts_with(".trash-"), "leftover trash dir: {name}");
    }
    let _ = fs::remove_dir_all(&sandbox);
    Ok(())
}
