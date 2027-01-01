//! Opt-in Windows x64 release checks. For the local test set COOP_CEF_RELEASE_FIXTURE
//! to a directory under the checkout's .tmp containing the three unmodified release files.
//! The online test explicitly requests the published release using the production downloader.
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use base64::Engine;
use coop_desktop::ipc_router::{
    DesktopIpcRouter, IpcSenderContext, LocalDesktopHostPort, PREVIEW_GET_CONFIG_CHANNEL,
    build_host_hot_swap_controller,
};
use coop_extension_mgr::{
    BrowserEngineKind, DEFAULT_EXTENSION_RELEASE_PUBKEY, DEFAULT_REMOTE_MANIFEST_SIG_URL,
    DEFAULT_REMOTE_MANIFEST_URL, DownloadCancelToken, DownloadConfig, EMBEDDED_BROWSER_CEF_ID,
    ExtensionDownloader, InstalledExtension, ManifestVerifier, ProxyConfig, SidecarProcessHandle,
};
use coop_preview_engine::{
    cdp_transport::{CefControl, parse_win32_handle},
    underlay::OwnedDxgiHandle,
    underlay_fallback::OwnedShmHandle,
};
use coop_process_guard::{GuardedChild, SpawnSpec};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::time::timeout;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
const ARCHIVE: &str = "embedded-browser-win-x64.tar.zst";
const IPC_DEADLINE: Duration = Duration::from_secs(30);

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> TestResult<Self> {
        if !cfg!(all(windows, target_arch = "x86_64")) {
            return Err("the signed Windows CEF release requires Windows x64".into());
        }
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)
            .ok_or("missing checkout root")?
            .canonicalize()?;
        let scratch = root.join(".tmp");
        fs::create_dir_all(&scratch)?;
        if scratch.canonicalize()? != scratch {
            return Err("expected a local checkout .tmp directory".into());
        }
        let dir = scratch.join(format!("cef-release-{:032x}", rand::random::<u128>()));
        fs::create_dir(&dir)?;
        Ok(Self(dir))
    }

    fn downloader(&self) -> TestResult<ExtensionDownloader> {
        let mut config = DownloadConfig::new(self.0.join("extensions"));
        config.proxy = ProxyConfig::None;
        let verifier = ManifestVerifier::default_release()?;
        assert_eq!(
            verifier.public_key_bytes(),
            DEFAULT_EXTENSION_RELEASE_PUBKEY
        );
        Ok(ExtensionDownloader::new(config, verifier)?)
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("Could not clean isolated CEF test directory: {error}");
        }
    }
}

// Serve exactly one file per listener. Never rewrite a URL inside the signed manifest.
async fn mirror_file(source: &Path, destination: &Path, name: &str, limit: u64) -> TestResult<u64> {
    let file = source.join(name);
    let meta = file.symlink_metadata()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > limit {
        return Err(format!("invalid release file: {name}").into());
    }
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/{name}", listener.local_addr()?);
    let serve = async {
        let (mut stream, _) = listener.accept().await?;
        let mut request = Vec::new();
        let mut input = BufReader::new((&mut stream).take(8192));
        while !request.ends_with(b"\r\n\r\n") {
            if input.read_until(b'\n', &mut request).await? == 0 {
                return Err("invalid HTTP request".into());
            }
        }
        drop(input);
        if !request.starts_with(format!("GET /{name} HTTP/1.1\r\n").as_bytes()) {
            return Err("unexpected release request".into());
        }
        let mut archive = tokio::fs::File::open(&file).await?;
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            meta.len()
        );
        stream.write_all(header.as_bytes()).await?;
        let served = tokio::io::copy(&mut archive, &mut stream).await?;
        Ok::<_, Box<dyn std::error::Error>>(served)
    };
    let receive = async {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let mut response = client.get(url).send().await?.error_for_status()?;
        assert_eq!(response.content_length(), Some(meta.len()));
        let mut out = tokio::fs::File::create_new(destination.join(name)).await?;
        let mut received = 0;
        while let Some(chunk) = response.chunk().await? {
            received += chunk.len() as u64;
            assert!(received <= meta.len());
            out.write_all(&chunk).await?;
        }
        out.flush().await?;
        Ok::<_, Box<dyn std::error::Error>>(received)
    };
    let (served, received) = timeout(Duration::from_secs(120), async {
        tokio::try_join!(serve, receive)
    })
    .await??;
    assert_eq!(served, meta.len());
    assert_eq!(received, served);
    Ok(served)
}

#[tokio::test]
#[ignore = "requires an explicitly supplied, officially signed CEF release in the checkout .tmp"]
async fn gate3_signed_cef_loopback_mirror_osr_and_lockfree_uninstall() -> TestResult {
    let sandbox = Sandbox::new()?;
    let fixture = PathBuf::from(
        std::env::var_os("COOP_CEF_RELEASE_FIXTURE")
            .ok_or("set COOP_CEF_RELEASE_FIXTURE to the signed release directory")?,
    )
    .canonicalize()?;
    let scratch = sandbox.0.parent().ok_or("missing isolated parent")?;
    if !fixture.starts_with(scratch) || fixture == scratch {
        return Err("release fixture must be below the checkout .tmp".into());
    }
    let downloader = sandbox.downloader()?;
    mirror_file(&fixture, &sandbox.0, "manifest.json", 1024 * 1024).await?;
    mirror_file(&fixture, &sandbox.0, "manifest.json.sig", 16 * 1024).await?;
    let manifest = fs::read(sandbox.0.join("manifest.json"))?;
    let signature = fs::read(sandbox.0.join("manifest.json.sig"))?;
    let verified = downloader
        .verifier()
        .verify_and_parse_manifest(&manifest, &signature)?;
    let expected_size = verified.manifest().archive_size_bytes;
    assert_eq!(verified.manifest().id, EMBEDDED_BROWSER_CEF_ID);
    assert!(expected_size <= 4 * 1024 * 1024 * 1024);
    let served_bytes = mirror_file(&fixture, &sandbox.0, ARCHIVE, expected_size).await?;
    assert_eq!(served_bytes, expected_size);
    let installed =
        downloader.import_offline_bundle(&manifest, &signature, &sandbox.0.join(ARCHIVE))?;
    exercise(&sandbox, installed).await
}

#[tokio::test]
#[ignore = "downloads the signed official release and runs a real Windows CEF OSR sidecar"]
async fn gate3_live_cef_online_hotswap_osr_render_and_lockfree_uninstall() -> TestResult {
    let sandbox = Sandbox::new()?;
    let downloader = sandbox.downloader()?;
    let progress_events = AtomicU64::new(0);
    let installed = downloader
        .fetch_and_install_from_urls(
            DEFAULT_REMOTE_MANIFEST_URL,
            DEFAULT_REMOTE_MANIFEST_SIG_URL,
            &DownloadCancelToken::new(),
            |_| {
                progress_events.fetch_add(1, Ordering::Relaxed);
            },
        )
        .await?;
    let manifest = fs::read(installed.version_dir.join("manifest.json"))?;
    let signature = fs::read(installed.version_dir.join("manifest.json.sig"))?;
    let verified = downloader
        .verifier()
        .verify_and_parse_manifest(&manifest, &signature)?;
    assert_eq!(
        downloader.last_downloaded_bytes(),
        verified.manifest().archive_size_bytes
    );
    assert!(progress_events.load(Ordering::Relaxed) > 10);
    exercise(&sandbox, installed).await
}

fn launch(binary: &Path, profile: &Path) -> TestResult<GuardedChild> {
    let mut envs: Vec<(OsString, OsString)> = [
        "SystemRoot",
        "windir",
        "SystemDrive",
        "ProgramFiles",
        "ProgramFiles(x86)",
    ]
    .into_iter()
    .filter_map(|key| std::env::var_os(key).map(|value| (key.into(), value)))
    .collect();
    for key in [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "TEMP",
        "TMP",
        "TMPDIR",
        "COOP_CODE_HOME",
    ] {
        envs.push((key.into(), profile.as_os_str().to_owned()));
    }
    Ok(GuardedChild::spawn(SpawnSpec {
        program: binary.to_owned(),
        args: vec![
            "--remote-debugging-pipe".into(),
            "--software-fallback".into(),
            "--host-pid".into(),
            std::process::id().to_string().into(),
        ],
        cwd: binary.parent().map(Path::to_path_buf),
        env_clear: true,
        envs,
        kill_on_parent_death: true,
        hide_window: true,
        extra_pipes: 0,
    })?)
}

// The sink owns each duplicated handle, even when a frame belongs to an earlier layout.
fn frame_ready(event: &Value) -> bool {
    let frame = &event["params"];
    if frame["synthetic"] != false || frame["duplicated"] != true {
        return false;
    }
    if frame["kind"] == "dxgi" {
        if let Some(handle) = parse_win32_handle(&frame["sharedHandle"]) {
            drop(OwnedDxgiHandle::new(handle, true));
        }
        return false;
    }
    if frame["kind"] != "software" {
        return false;
    }
    let Some(handle) = parse_win32_handle(&frame["shmHandle"]) else {
        return false;
    };
    let _mapping = OwnedShmHandle::new(handle, true);
    frame["frameGeneration"] == 7
        && frame["scaleFactor"] == 1.25
        && frame["pixelFormat"] == "BGRA8"
        && frame["pixelWidth"] == 500
        && frame["pixelHeight"] == 250
        && frame["stride"] == 2000
        && frame["byteLength"] == 500_000
}

async fn render(control: &CefControl, frames: &mut mpsc::Receiver<()>) -> TestResult {
    let target = control
        .call(
            None,
            "Target.createTarget",
            json!({"url":"about:blank"}),
            IPC_DEADLINE,
        )
        .await?;
    let attached = control
        .call(
            None,
            "Target.attachToTarget",
            json!({"targetId":target["targetId"],"flatten":true}),
            IPC_DEADLINE,
        )
        .await?;
    let session = Some(
        attached["sessionId"]
            .as_str()
            .ok_or("missing CEF session")?,
    );
    let version = control
        .call(session, "Browser.getVersion", json!({}), IPC_DEADLINE)
        .await?;
    assert_eq!(version["cefMode"], "cef-osr-sdk");
    assert!(
        version["jsVersion"]
            .as_str()
            .is_some_and(|v| !v.is_empty() && v != "protocol-only")
    );
    control
        .call(
            session,
            "Coop.resize",
            json!({"pixelWidth":500,"pixelHeight":250,"scaleFactor":1.25,"frameGeneration":7}),
            IPC_DEADLINE,
        )
        .await?;
    control
        .call(
            session,
            "Coop.setVisibility",
            json!({"visible":true}),
            IPC_DEADLINE,
        )
        .await?;
    timeout(IPC_DEADLINE, frames.recv())
        .await?
        .ok_or("CEF exited before OSR frame")?;
    let mut events = control.events(session)?;
    control
        .call(session, "Page.enable", json!({}), IPC_DEADLINE)
        .await?;
    control
        .call(
            session,
            "Page.navigate",
            json!({"url":"data:text/html,<body>Gate3</body>"}),
            IPC_DEADLINE,
        )
        .await?;
    timeout(IPC_DEADLINE, async {
        while events.recv().await?["method"] != "Page.loadEventFired" {}
        Ok::<_, tokio::sync::broadcast::error::RecvError>(())
    })
    .await??;
    let text = control
        .call(
            session,
            "Runtime.evaluate",
            json!({"expression":"document.body.textContent","returnByValue":true}),
            IPC_DEADLINE,
        )
        .await?;
    assert_eq!(text["result"]["value"], "Gate3");
    let shot = control
        .call(
            session,
            "Page.captureScreenshot",
            json!({"format":"png"}),
            IPC_DEADLINE,
        )
        .await?;
    let png = base64::engine::general_purpose::STANDARD
        .decode(shot["data"].as_str().ok_or("missing screenshot")?)?;
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n") && png.len() > 100);
    Ok(())
}

async fn exercise(sandbox: &Sandbox, installed: InstalledExtension) -> TestResult {
    let ext_dir = sandbox.0.join("extensions");
    assert_eq!(installed.id, EMBEDDED_BROWSER_CEF_ID);
    assert!(installed.entry_binary_path.is_file());
    let installed_libcef = installed.entry_binary_path.with_file_name("libcef.dll");
    assert!(
        installed_libcef.is_file(),
        "missing extracted bin/libcef.dll"
    );

    let controller = build_host_hot_swap_controller(ext_dir.clone());
    let router = DesktopIpcRouter::new(Arc::new(LocalDesktopHostPort))
        .with_hot_swap(Arc::clone(&controller))
        .with_extensions_dir(ext_dir.clone());
    let sender = IpcSenderContext::main_frame("coop-code://app");

    let before = router.dispatch_invoke(
        &sender,
        PREVIEW_GET_CONFIG_CHANNEL,
        &json!({"query": "browserEngine"}),
    )?;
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

    let mut guarded = launch(&installed.entry_binary_path, &sandbox.0)?;
    let stdin = guarded.take_stdin().ok_or("missing sidecar stdin")?;
    let stdout = guarded.take_stdout().ok_or("missing sidecar stdout")?;
    let mut stderr = guarded.take_stderr().ok_or("missing sidecar stderr")?;
    let drain =
        tokio::spawn(async move { tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await });
    let (tx, mut frames) = mpsc::channel(1);
    let (control, mut io) = CefControl::attach(
        stdin,
        stdout,
        Some(Arc::new(move |event| {
            if frame_ready(event) {
                let _ = tx.try_send(());
            }
        })),
    );
    render(&control, &mut frames).await?;
    #[cfg(windows)]
    assert!(
        fs::remove_file(&installed_libcef).is_err(),
        "libcef.dll should be locked by live Chromium"
    );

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
    timeout(IPC_DEADLINE, io.drained()).await?;
    let drained = timeout(IPC_DEADLINE, drain).await??;
    drained?;
    Ok(())
}
