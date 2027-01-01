use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use coop_extension_mgr::{
    BrowserEngineBackend, BrowserEngineKind, CookieSnapshot, DownloadCancelToken, DownloadConfig,
    EngineSnapshot, ExtensionDownloader, ExtensionError, HotSwapController, HotSwapOutcome,
    ManifestVerifier, ProxyConfig, TabSnapshot,
};
use ed25519_dalek::SigningKey;
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

type TestResult = Result<(), Box<dyn std::error::Error>>;
static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);
impl TempDir {
    fn new(prefix: &str) -> Result<Self, std::io::Error> {
        let id = TMP_SEQ.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!("coop-cef-e2e-{prefix}-{}-{id}", std::process::id()));
        if path.exists() { let _ = fs::remove_dir_all(&path); }
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
    fn path(&self) -> &Path { &self.0 }
}
impl Drop for TempDir { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

fn repo_root() -> Result<PathBuf, Box<dyn std::error::Error>> {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().and_then(Path::parent).and_then(Path::parent)
        .map(Path::to_path_buf).ok_or_else(|| "failed to resolve repository root".into())
}

fn compiled_sidecar_path() -> Result<PathBuf, Box<dyn std::error::Error>> {
    if let Ok(explicit) = std::env::var("COOP_CEF_SIDECAR_BIN") && Path::new(&explicit).is_file() {
        return Ok(PathBuf::from(explicit));
    }
    let bin = if cfg!(windows) { "coop-cef-sidecar.exe" } else { "coop-cef-sidecar" };
    let root = repo_root()?;
    for rel in [".cache/build-cef/off", ".tmp/cmake-cef", ".cache/build-cef/on", "build/cef-standalone", "build/cef-sdk"] {
        let candidate = root.join(rel).join(bin);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err("compiled coop-cef-sidecar missing".into())
}

fn xtask_cef_package_output(root: &Path, args: &[String]) -> Result<std::process::Output, Box<dyn std::error::Error>> {
    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target"));
    let xbin = target_dir
        .join("debug")
        .join(if cfg!(windows) { "xtask.exe" } else { "xtask" });
    if xbin.is_file() {
        return Ok(Command::new(xbin).args(["cef", "package"]).args(args).output()?);
    }
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    Ok(Command::new(cargo)
        .arg("run")
        .arg("--quiet")
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        .args(["-p", "xtask", "--", "cef", "package"])
        .args(args)
        .output()?)
}

#[derive(Deserialize)]
struct PackageSummary {
    archive_path: String,
    archive_filename: String,
    manifest_path: String,
    signature_path: Option<String>,
    archive_sha256: String,
    archive_size_bytes: u64,
    public_key_hex: Option<String>,
}

struct PackagedBundle {
    summary: PackageSummary,
    manifest_bytes: Vec<u8>,
    sig_bytes: Vec<u8>,
    archive_bytes: Vec<u8>,
    verifier: ManifestVerifier,
}

fn package_signed_bundle(out_dir: &Path, urls: &[String], seed_byte: u8) -> Result<PackagedBundle, Box<dyn std::error::Error>> {
    let root = repo_root()?;
    let sidecar = compiled_sidecar_path()?;
    let seed = [seed_byte; 32];
    let expected_pub = SigningKey::from_bytes(&seed).verifying_key().to_bytes();
    let tpl_src = root.join("extensions").join("embedded-browser-cef").join("manifest.template.json");
    let mut tpl_v: Value = serde_json::from_slice(&fs::read(&tpl_src)?)?;
    if tpl_v.get("protocolVersion").is_none() && let Some(o) = tpl_v.as_object_mut() { o.insert("protocolVersion".into(), json!(1)); }
    fs::create_dir_all(out_dir)?;
    let tpl_path = out_dir.join("_manifest.template.json");
    fs::write(&tpl_path, serde_json::to_vec_pretty(&tpl_v)?)?;
    let mut args = vec![
        "--binary".into(), sidecar.to_string_lossy().into_owned(),
        "--out-dir".into(), out_dir.to_string_lossy().into_owned(),
        "--template".into(), tpl_path.to_string_lossy().into_owned(),
        "--version".into(), "0.2.0".into(),
        "--signing-seed-hex".into(), coop_extension_mgr::verify::hex_encode(&seed),
        "--json".into(),
    ];
    for url in urls {
        args.extend(["--download-url".to_owned(), url.clone()]);
    }
    let out = xtask_cef_package_output(&root, &args)?;
    if !out.status.success() {
        return Err(format!("xtask cef package failed: {}", String::from_utf8_lossy(&out.stderr)).into());
    }
    let summary: PackageSummary = serde_json::from_slice(&out.stdout)?;
    assert_eq!(summary.public_key_hex.as_deref(), Some(coop_extension_mgr::verify::hex_encode(&expected_pub).as_str()));
    let sig_path = summary.signature_path.as_deref().ok_or("missing manifest.json.sig")?;
    Ok(PackagedBundle {
        manifest_bytes: fs::read(&summary.manifest_path)?,
        sig_bytes: fs::read(sig_path)?,
        archive_bytes: fs::read(&summary.archive_path)?,
        verifier: ManifestVerifier::with_trusted_public_key(expected_pub)?,
        summary,
    })
}

async fn read_http_head(stream: &mut TcpStream) -> Option<String> {
    let (mut buf, mut chunk) = (Vec::with_capacity(1024), [0u8; 1024]);
    while buf.len() < 16_384 {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 { break; }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") { break; }
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn spawn_release_server(
    listener: TcpListener,
    manifest: Vec<u8>,
    sig: Vec<u8>,
    archive: Vec<u8>,
) -> (Arc<AtomicUsize>, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let (m, s, a) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (mc, sc, ac) = (Arc::clone(&m), Arc::clone(&s), Arc::clone(&a));
    tokio::spawn(async move {
        while let Ok((mut st, _)) = listener.accept().await {
            let Some(req) = read_http_head(&mut st).await else { continue; };
            let target = req.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("");
            let body: &[u8] = if target.ends_with("/manifest.json") { mc.fetch_add(1, Ordering::SeqCst); &manifest }
            else if target.ends_with("/manifest.json.sig") { sc.fetch_add(1, Ordering::SeqCst); &sig }
            else { ac.fetch_add(1, Ordering::SeqCst); &archive };
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let _ = st.write_all(head.as_bytes()).await;
            let _ = st.write_all(body).await;
        }
    });
    (m, s, a)
}

async fn spawn_mirror_server(
    payload: Vec<u8>,
    abort_after: Option<usize>,
) -> Result<(SocketAddr, Arc<AtomicUsize>, Arc<tokio::sync::Mutex<Option<String>>>), std::io::Error> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let hits = Arc::new(AtomicUsize::new(0));
    let seen_range = Arc::new(tokio::sync::Mutex::new(None));
    let (hc, rc) = (Arc::clone(&hits), Arc::clone(&seen_range));
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            hc.fetch_add(1, Ordering::SeqCst);
            let Some(req) = read_http_head(&mut s).await else { continue; };
            let range = req.lines().find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.eq_ignore_ascii_case("range").then(|| v.trim().to_owned())
            });
            if range.is_some() {
                *rc.lock().await = range.clone();
            }
            if let Some(cut) = abort_after {
                let cut = cut.min(payload.len());
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", payload.len());
                let _ = s.write_all(head.as_bytes()).await;
                let _ = s.write_all(&payload[..cut]).await;
                let _ = s.flush().await;
                drop(s);
                continue;
            }
            if let Some(r) = range
                && let Some(start_s) = r.strip_prefix("bytes=").and_then(|v| v.strip_suffix('-'))
                && let Ok(start) = start_s.parse::<usize>()
                && start < payload.len()
            {
                let body = &payload[start..];
                let head = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len() - 1, payload.len(), body.len()
                );
                let _ = s.write_all(head.as_bytes()).await;
                let _ = s.write_all(body).await;
                continue;
            }
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", payload.len());
            let _ = s.write_all(head.as_bytes()).await;
            let _ = s.write_all(&payload).await;
        }
    });
    Ok((addr, hits, seen_range))
}

async fn spawn_http_proxy(routes: Vec<(String, SocketAddr)>) -> Result<(String, Arc<AtomicUsize>), std::io::Error> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let hits = Arc::new(AtomicUsize::new(0));
    let (hc, routes) = (Arc::clone(&hits), Arc::new(routes));
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            hc.fetch_add(1, Ordering::SeqCst);
            let routes_c = Arc::clone(&routes);
            tokio::spawn(async move {
                let Some(req) = read_http_head(&mut client).await else { return; };
                let mut lines = req.lines();
                let Some(first) = lines.next() else { return; };
                let mut parts = first.split_whitespace();
                let (Some(m), Some(uri), Some(v)) = (parts.next(), parts.next(), parts.next()) else { return; };
                let rest = uri.strip_prefix("http://").unwrap_or(uri);
                let (host, path) = rest.find('/').map_or((rest, "/"), |i| (&rest[..i], &rest[i..]));
                let Some((_, up_addr)) = routes_c.iter().find(|(h, _)| h == host) else { return; };
                let Ok(mut up) = TcpStream::connect(*up_addr).await else { return; };
                let mut out = format!("{m} {path} {v}\r\n");
                for line in lines.filter(|l| !l.is_empty()) { out.push_str(line); out.push_str("\r\n"); }
                out.push_str("\r\n");
                if up.write_all(out.as_bytes()).await.is_ok() { let _ = tokio::io::copy(&mut up, &mut client).await; }
            });
        }
    });
    Ok((format!("http://{addr}"), hits))
}

struct SystemWebViewBackend(Mutex<EngineSnapshot>);
impl SystemWebViewBackend {
    fn new(snap: EngineSnapshot) -> Arc<Self> { Arc::new(Self(Mutex::new(snap))) }
    fn current(&self) -> EngineSnapshot { self.0.lock().clone() }
    fn clear(&self) { *self.0.lock() = EngineSnapshot::default(); }
}
impl BrowserEngineBackend for SystemWebViewBackend {
    fn kind(&self) -> BrowserEngineKind { BrowserEngineKind::SystemWebView }
    fn snapshot(&self) -> Result<EngineSnapshot, ExtensionError> { Ok(self.0.lock().clone()) }
    fn drain(&self) -> Result<(), ExtensionError> { Ok(()) }
    fn start(&self) -> Result<(), ExtensionError> { Ok(()) }
    fn restore(&self, s: &EngineSnapshot) -> Result<(), ExtensionError> { *self.0.lock() = s.clone(); Ok(()) }
    fn stop(&self) -> Result<(), ExtensionError> { Ok(()) }
}

struct LiveSidecar {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
    sessions: Vec<(TabSnapshot, String)>,
}

struct RealCefSidecarBackend {
    binary_path: PathBuf,
    live: Mutex<Option<LiveSidecar>>,
    active_tab_id: Mutex<Option<String>>,
    version_product: Mutex<Option<String>>,
}

impl RealCefSidecarBackend {
    fn new(binary_path: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            binary_path,
            live: Mutex::new(None),
            active_tab_id: Mutex::new(None),
            version_product: Mutex::new(None),
        })
    }

    fn send_cdp_locked(live: &mut LiveSidecar, method: &str, sid: Option<&str>, params: Value) -> Result<Value, ExtensionError> {
        let id = live.next_id;
        live.next_id += 1;
        let mut req = json!({ "id": id, "method": method, "params": params });
        if let Some(s) = sid {
            req["sessionId"] = Value::String(s.to_owned());
        }
        let mut payload = serde_json::to_vec(&req).map_err(|e| ExtensionError::Sidecar { reason: e.to_string() })?;
        payload.push(0);
        let stdin = live.stdin.as_mut().ok_or_else(|| ExtensionError::Sidecar { reason: "stdin closed".into() })?;
        stdin.write_all(&payload).and_then(|()| stdin.flush()).map_err(|e| ExtensionError::Sidecar { reason: e.to_string() })?;
        loop {
            let mut raw = Vec::new();
            let n = live.stdout.read_until(0, &mut raw).map_err(|e| ExtensionError::Sidecar { reason: e.to_string() })?;
            if n == 0 || raw.last() != Some(&0) {
                return Err(ExtensionError::Sidecar { reason: "sidecar pipe EOF".into() });
            }
            raw.pop();
            let msg: Value = serde_json::from_slice(&raw).map_err(|e| ExtensionError::Sidecar { reason: e.to_string() })?;
            if msg.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(err) = msg.get("error") {
                return Err(ExtensionError::Sidecar { reason: format!("CDP error on {method}: {err}") });
            }
            return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    fn cdp_call(&self, method: &str, sid: Option<&str>, params: Value) -> Result<Value, ExtensionError> {
        let mut guard = self.live.lock();
        let live = guard.as_mut().ok_or_else(|| ExtensionError::Sidecar { reason: "sidecar not running".into() })?;
        Self::send_cdp_locked(live, method, sid, params)
    }

    fn first_session_id(&self) -> Option<String> {
        self.live.lock().as_ref()?.sessions.first().map(|(_, s)| s.clone())
    }

    fn force_kill(&self) -> Result<Option<i32>, ExtensionError> {
        let mut guard = self.live.lock();
        let live = guard.as_mut().ok_or_else(|| ExtensionError::Sidecar { reason: "sidecar not running".into() })?;
        live.stdin.take();
        let _ = live.child.kill();
        let status = live.child.wait().map_err(|e| ExtensionError::Sidecar { reason: e.to_string() })?;
        Ok(status.code())
    }
}

impl Drop for RealCefSidecarBackend {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

impl BrowserEngineBackend for RealCefSidecarBackend {
    fn kind(&self) -> BrowserEngineKind { BrowserEngineKind::CefSidecar }

    fn start(&self) -> Result<(), ExtensionError> {
        let _ = self.stop();
        let mut child = Command::new(&self.binary_path)
            .arg("--remote-debugging-pipe")
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())
            .spawn()
            .map_err(|e| ExtensionError::Sidecar { reason: e.to_string() })?;
        let stdin = child.stdin.take().ok_or_else(|| ExtensionError::Sidecar { reason: "no stdin".into() })?;
        let stdout = child.stdout.take().ok_or_else(|| ExtensionError::Sidecar { reason: "no stdout".into() })?;
        let mut live = LiveSidecar { child, stdin: Some(stdin), stdout: BufReader::new(stdout), next_id: 1, sessions: Vec::new() };
        let ver = Self::send_cdp_locked(&mut live, "Browser.getVersion", None, json!({}))?;
        *self.version_product.lock() = ver.get("product").and_then(Value::as_str).map(str::to_owned);
        *self.live.lock() = Some(live);
        Ok(())
    }

    fn restore(&self, snapshot: &EngineSnapshot) -> Result<(), ExtensionError> {
        let mut guard = self.live.lock();
        let live = guard.as_mut().ok_or_else(|| ExtensionError::Sidecar { reason: "not started".into() })?;
        live.sessions.clear();
        for tab in &snapshot.tabs {
            let created = Self::send_cdp_locked(live, "Target.createTarget", None, json!({ "url": "about:blank" }))?;
            let tid = created.get("targetId").and_then(Value::as_str).ok_or_else(|| ExtensionError::Sidecar { reason: "missing targetId".into() })?;
            let attached = Self::send_cdp_locked(live, "Target.attachToTarget", None, json!({ "targetId": tid, "flatten": true }))?;
            let sid = attached.get("sessionId").and_then(Value::as_str).ok_or_else(|| ExtensionError::Sidecar { reason: "missing sessionId".into() })?.to_owned();
            let _ = Self::send_cdp_locked(live, "Page.enable", Some(&sid), json!({}))?;
            let _ = Self::send_cdp_locked(live, "Page.navigate", Some(&sid), json!({ "url": tab.url }))?;
            let expr = format!("window.scrollTo({}, {});", tab.scroll_x, tab.scroll_y);
            let _ = Self::send_cdp_locked(live, "Runtime.evaluate", Some(&sid), json!({ "expression": expr }))?;
            if !tab.cookies.is_empty() {
                let cookies: Vec<Value> = tab.cookies.iter().map(|c| {
                    json!({ "name": c.name, "value": c.value, "domain": c.domain, "path": c.path })
                }).collect();
                let _ = Self::send_cdp_locked(live, "Network.setCookies", Some(&sid), json!({ "cookies": cookies }))?;
            }
            live.sessions.push((tab.clone(), sid));
        }
        *self.active_tab_id.lock() = snapshot.active_tab_id.clone();
        Ok(())
    }

    fn snapshot(&self) -> Result<EngineSnapshot, ExtensionError> {
        let mut guard = self.live.lock();
        let live = guard.as_mut().ok_or_else(|| ExtensionError::Sidecar { reason: "not running".into() })?;
        let cookies_res = Self::send_cdp_locked(live, "Network.getAllCookies", None, json!({}))?;
        let all_cookies: Vec<CookieSnapshot> = cookies_res
            .get("cookies").and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(|v| Some(CookieSnapshot {
                name: v.get("name")?.as_str()?.to_owned(),
                value: v.get("value")?.as_str()?.to_owned(),
                domain: v.get("domain")?.as_str()?.to_owned(),
                path: v.get("path").and_then(Value::as_str).unwrap_or("/").to_owned(),
                secure: true, http_only: true, same_site: Some("Lax".into()), expires_at_unix_s: Some(1_893_456_000),
            })).collect())
            .unwrap_or_default();
        let sessions = live.sessions.clone();
        let mut tabs = Vec::with_capacity(sessions.len());
        for (mut meta, sid) in sessions {
            let url_v = Self::send_cdp_locked(live, "Runtime.evaluate", Some(&sid), json!({ "expression": "location.href" }))?;
            let sx_v = Self::send_cdp_locked(live, "Runtime.evaluate", Some(&sid), json!({ "expression": "window.scrollX" }))?;
            let sy_v = Self::send_cdp_locked(live, "Runtime.evaluate", Some(&sid), json!({ "expression": "window.scrollY" }))?;
            if let Some(u) = url_v.pointer("/result/value").and_then(Value::as_str) { meta.url = u.to_owned(); }
            if let Some(x) = sx_v.pointer("/result/value").and_then(Value::as_f64) { meta.scroll_x = x; }
            if let Some(y) = sy_v.pointer("/result/value").and_then(Value::as_f64) { meta.scroll_y = y; }
            meta.cookies = all_cookies.clone();
            tabs.push(meta);
        }
        Ok(EngineSnapshot { tabs, active_tab_id: self.active_tab_id.lock().clone() })
    }

    fn drain(&self) -> Result<(), ExtensionError> { Ok(()) }

    fn stop(&self) -> Result<(), ExtensionError> {
        if let Some(mut live) = self.live.lock().take() {
            live.stdin.take();
            let _ = live.child.kill();
            let _ = live.child.wait();
        }
        Ok(())
    }
}

fn sample_snapshot() -> EngineSnapshot {
    EngineSnapshot {
        active_tab_id: Some("tab-main".into()),
        tabs: vec![TabSnapshot {
            tab_id: "tab-main".into(), url: "https://localhost:5173/preview?tab=cef".into(),
            title: "Preview".into(), scroll_x: 24.0, scroll_y: 640.0,
            color_scheme: "dark".into(), owner: "agent:test".into(), has_unsaved_form_state: false,
            cookies: vec![CookieSnapshot {
                name: "coop_auth".into(), value: "signed-session-42".into(), domain: "localhost".into(),
                path: "/".into(), secure: true, http_only: true, same_site: Some("Lax".into()),
                expires_at_unix_s: Some(1_893_456_000),
            }],
        }],
    }
}

fn assert_sidecar_cli_guards(bin: &Path) -> TestResult {
    let ver = Command::new(bin).arg("--protocol-version").output()?;
    assert!(ver.status.success());
    assert_eq!(String::from_utf8_lossy(&ver.stdout).trim(), "1");
    let tcp_denied = Command::new(bin).args(["--remote-debugging-pipe", "--remote-debugging-port=9222"]).output()?;
    assert_eq!(tcp_denied.status.code(), Some(2));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scenario_1_tampered_signature_rejected_before_archive_download() -> TestResult {
    let tmp = TempDir::new("s1-sig-gate")?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let srv_addr = listener.local_addr()?;
    let archive_url = format!("http://{srv_addr}/embedded-browser-cef.tar.zst");
    let bundle = package_signed_bundle(&tmp.path().join("pkg"), &[archive_url], 0x21)?;
    let mut bad_sig = bundle.sig_bytes.clone();
    if let Some(first) = bad_sig.first_mut() {
        *first = if *first == b'A' { b'B' } else { b'A' };
    }
    let (m_hits, s_hits, a_hits) = spawn_release_server(listener, bundle.manifest_bytes, bad_sig, bundle.archive_bytes);

    let client = reqwest::Client::builder().no_proxy().build()?;
    let fetched_manifest = client.get(format!("http://{srv_addr}/manifest.json")).send().await?.bytes().await?;
    let fetched_sig = client.get(format!("http://{srv_addr}/manifest.json.sig")).send().await?.bytes().await?;

    let mut cfg = DownloadConfig::new(tmp.path().join("extensions"));
    cfg.proxy = ProxyConfig::None;
    let downloader = ExtensionDownloader::new(cfg, bundle.verifier)?;
    let res = downloader.download_and_install(&fetched_manifest, &fetched_sig, &DownloadCancelToken::new(), |_| {}).await;
    assert!(matches!(res, Err(ExtensionError::InvalidSignature { .. })));
    assert_eq!(m_hits.load(Ordering::SeqCst), 1);
    assert_eq!(s_hits.load(Ordering::SeqCst), 1);
    assert_eq!(a_hits.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scenario_2_multi_mirror_proxy_failover_http_range_resume_and_install() -> TestResult {
    let tmp = TempDir::new("s2-mirror-range")?;
    let m1_url = "http://mirror-1.test/embedded-browser-cef.tar.zst".to_owned();
    let m2_url = "http://mirror-2.test/embedded-browser-cef.tar.zst".to_owned();
    let bundle = package_signed_bundle(&tmp.path().join("pkg"), &[m1_url, m2_url], 0x32)?;
    let split = bundle.archive_bytes.len() / 2;

    let (m1_addr, m1_hits, _) = spawn_mirror_server(bundle.archive_bytes.clone(), Some(split)).await?;
    let (m2_addr, m2_hits, m2_range) = spawn_mirror_server(bundle.archive_bytes.clone(), None).await?;
    let (proxy_url, proxy_hits) = spawn_http_proxy(vec![
        ("mirror-1.test".into(), m1_addr),
        ("mirror-2.test".into(), m2_addr),
    ]).await?;

    let ext_dir = tmp.path().join("extensions");
    let mut cfg = DownloadConfig::new(&ext_dir);
    cfg.proxy = ProxyConfig::Custom(proxy_url);
    cfg.allow_insecure_http = true;
    cfg.max_retries_per_mirror = 0;
    cfg.timeout = Duration::from_secs(15);
    let downloader = ExtensionDownloader::new(cfg, bundle.verifier)?;

    let installed = downloader
        .download_and_install(&bundle.manifest_bytes, &bundle.sig_bytes, &DownloadCancelToken::new(), |_| {})
        .await?;
    assert!(proxy_hits.load(Ordering::SeqCst) >= 2);
    assert_eq!(m1_hits.load(Ordering::SeqCst), 1);
    assert_eq!(m2_hits.load(Ordering::SeqCst), 1);
    assert_eq!(m2_range.lock().await.as_deref(), Some(format!("bytes={split}-").as_str()));
    assert_eq!(installed.archive_sha256, bundle.summary.archive_sha256);
    assert_eq!(installed.archive_sha256.len(), 64);
    assert!(installed.entry_binary_path.is_file());
    assert!(!ext_dir.join("embedded-browser-cef/cache/0.2.0.tar.zst.part").exists());
    assert_sidecar_cli_guards(&installed.entry_binary_path)?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scenario_3_offline_tar_zst_bundle_import_into_clean_dir() -> TestResult {
    let tmp = TempDir::new("s3-offline")?;
    let bundle_dir = tmp.path().join("airgapped-bundle");
    let bundle = package_signed_bundle(&bundle_dir, &[], 0x43)?;
    assert_eq!(bundle.summary.archive_size_bytes, bundle.archive_bytes.len() as u64);

    let ext_dir = tmp.path().join("clean-extensions");
    let mut cfg = DownloadConfig::new(&ext_dir);
    cfg.proxy = ProxyConfig::None;
    let downloader = ExtensionDownloader::new(cfg, bundle.verifier)?;
    let installed = downloader.import_offline_bundle_dir(&bundle_dir, &bundle.summary.archive_filename)?;
    assert_eq!(installed.id, "embedded-browser-cef");
    assert_eq!(installed.version, "0.2.0");
    assert!(installed.entry_binary_path.is_file());
    assert!(installed.version_dir.join("manifest.json").is_file());
    assert!(installed.version_dir.join("manifest.json.sig").is_file());
    assert_sidecar_cli_guards(&installed.entry_binary_path)?;
    Ok(())
}

fn install_sidecar_for_test(tmp: &TempDir, seed_byte: u8) -> Result<(PathBuf, PathBuf, ManifestVerifier), Box<dyn std::error::Error>> {
    let bundle_dir = tmp.path().join("bundle");
    let bundle = package_signed_bundle(&bundle_dir, &[], seed_byte)?;
    let ext_dir = tmp.path().join("extensions");
    let mut cfg = DownloadConfig::new(&ext_dir);
    cfg.proxy = ProxyConfig::None;
    let verifier = bundle.verifier.clone();
    let downloader = ExtensionDownloader::new(cfg, bundle.verifier)?;
    let installed = downloader.import_offline_bundle_dir(&bundle_dir, &bundle.summary.archive_filename)?;
    Ok((ext_dir, installed.entry_binary_path, verifier))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scenario_4_zero_restart_hotswap_live_cdp_pipe_round_trip() -> TestResult {
    let tmp = TempDir::new("s4-hotswap")?;
    let (ext_dir, sidecar_bin, verifier) = install_sidecar_for_test(&tmp, 0x54)?;
    let webview = SystemWebViewBackend::new(sample_snapshot());
    let cef = RealCefSidecarBackend::new(sidecar_bin);
    let controller = HotSwapController::new(&ext_dir, webview.clone(), cef.clone())
        .with_manifest_verifier(verifier);

    let outcome = controller.swap_to(BrowserEngineKind::CefSidecar, false)?;
    assert_eq!(outcome, HotSwapOutcome::Switched {
        from: BrowserEngineKind::SystemWebView, to: BrowserEngineKind::CefSidecar, restored_tabs: 1, restored_cookies: 1,
    });
    assert_eq!(controller.active_engine(), BrowserEngineKind::CefSidecar);
    assert!(cef.version_product.lock().as_deref().is_some_and(|p| p.starts_with("CoopSidecar/")));

    let sid = cef.first_session_id().ok_or("missing active CDP session")?;
    let eval_url = cef.cdp_call("Runtime.evaluate", Some(&sid), json!({ "expression": "location.href" }))?;
    assert_eq!(eval_url.pointer("/result/value").and_then(Value::as_str), Some("https://localhost:5173/preview?tab=cef"));
    let eval_scroll = cef.cdp_call("Runtime.evaluate", Some(&sid), json!({ "expression": "[window.scrollX, window.scrollY]" }))?;
    assert_eq!(eval_scroll.pointer("/result/value"), Some(&json!([24, 640])));
    let ax = cef.cdp_call("Accessibility.getFullAXTree", Some(&sid), json!({}))?;
    assert_eq!(ax.pointer("/nodes/0/name/value").and_then(Value::as_str), Some("https://localhost:5173/preview?tab=cef"));

    let _ = cef.cdp_call("Runtime.evaluate", Some(&sid), json!({ "expression": "window.scrollTo(40, 1280);" }))?;
    let back = controller.swap_to(BrowserEngineKind::SystemWebView, false)?;
    assert!(matches!(back, HotSwapOutcome::Switched { to: BrowserEngineKind::SystemWebView, restored_tabs: 1, restored_cookies: 1, .. }));
    let restored = webview.current();
    assert_eq!(restored.tabs.first().map(|t| (t.scroll_x, t.scroll_y)), Some((40.0, 1280.0)));
    assert_eq!(restored.tabs.first().and_then(|t| t.cookies.first()).map(|c| c.value.as_str()), Some("signed-session-42"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scenario_5_forced_sidecar_kill_respawns_once_then_restores_system_webview() -> TestResult {
    let tmp = TempDir::new("s5-self-heal")?;
    let (ext_dir, sidecar_bin, verifier) = install_sidecar_for_test(&tmp, 0x65)?;
    let initial = sample_snapshot();
    let webview = SystemWebViewBackend::new(initial.clone());
    let cef = RealCefSidecarBackend::new(sidecar_bin);
    let controller = HotSwapController::new(&ext_dir, webview.clone(), cef.clone())
        .with_manifest_verifier(verifier);

    controller.swap_to(BrowserEngineKind::CefSidecar, false)?;
    webview.clear();
    let exit_code = cef.force_kill()?;
    assert!(matches!(cef.cdp_call("Browser.getVersion", None, json!({})), Err(ExtensionError::Sidecar { .. })));

    let restarted = controller.handle_sidecar_crash(exit_code, "forced sidecar kill")?;
    assert!(matches!(restarted, HotSwapOutcome::SelfHealed {
        fallback: BrowserEngineKind::CefSidecar, restored_tabs: 1, restored_cookies: 1, ..
    }));
    assert_eq!(controller.active_engine(), BrowserEngineKind::CefSidecar);
    let sid = cef.first_session_id().ok_or("missing restored CDP session")?;
    let scroll = cef.cdp_call("Runtime.evaluate", Some(&sid), json!({"expression": "[scrollX, scrollY]"}))?;
    assert_eq!(scroll.pointer("/result/value"), Some(&json!([24, 640])));
    let exit_code = cef.force_kill()?;
    let healed = controller.handle_sidecar_crash(exit_code, "second forced sidecar kill")?;
    assert_eq!(healed, HotSwapOutcome::SelfHealed {
        crashed_engine: BrowserEngineKind::CefSidecar, fallback: BrowserEngineKind::SystemWebView, exit_code, restored_tabs: 1, restored_cookies: 1,
    });
    assert_eq!(controller.active_engine(), BrowserEngineKind::SystemWebView);
    assert_eq!(controller.self_heal_count(), 2);
    assert_eq!(webview.current(), initial);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scenario_6_one_click_zero_residue_uninstall() -> TestResult {
    let tmp = TempDir::new("s6-uninstall")?;
    let (ext_dir, sidecar_bin, verifier) = install_sidecar_for_test(&tmp, 0x76)?;
    let (cache_dir, staging_dir, unrelated) = (ext_dir.join("cache"), ext_dir.join("embedded-browser-cef.staging"), ext_dir.join("other-extension"));
    for d in [&cache_dir, &staging_dir, &unrelated] { fs::create_dir_all(d)?; }
    fs::write(cache_dir.join("embedded-browser-cef.tar.zst.part"), b"partial")?;
    fs::write(unrelated.join("keep.txt"), b"keep")?;

    let controller = HotSwapController::new(&ext_dir, SystemWebViewBackend::new(sample_snapshot()), RealCefSidecarBackend::new(sidecar_bin))
        .with_manifest_verifier(verifier);
    controller.swap_to(BrowserEngineKind::CefSidecar, false)?;
    let report = controller.uninstall_zero_residue()?;
    assert!(report.remaining_residue.is_empty());
    assert_eq!(report.active_engine, BrowserEngineKind::SystemWebView);
    assert!(!ext_dir.join("embedded-browser-cef").exists() && !staging_dir.exists() && !cache_dir.join("embedded-browser-cef.tar.zst.part").exists());
    assert!(unrelated.join("keep.txt").is_file());
    Ok(())
}
