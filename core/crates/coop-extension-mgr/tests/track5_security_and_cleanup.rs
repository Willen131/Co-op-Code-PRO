use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use coop_extension_mgr::{
    BrowserEngineBackend, BrowserEngineKind, CURRENT_HOST_VERSION,
    DEFAULT_EXTENSION_RELEASE_PUBKEY, DownloadConfig, EngineSnapshot, ExtensionDownloader,
    ExtensionError, HOST_EXT_PROTOCOL_VERSION, HotSwapController, InstallPolicy, ManifestVerifier,
    ProxyConfig, SidecarProcessHandle, SignedExtensionManifest, sweep_leftover_trash,
};
use coop_process_guard::SpawnSpec;
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};
use tar::{Builder, Header};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const HOLDER_ENV: &str = "COOP_TRACK5_LOCK_HELPER";
const HOLDER_FILE_ENV: &str = "COOP_TRACK5_LOCK_FILE";

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Result<Self, std::io::Error> {
        let id = TMP_SEQ.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "coop-track5-{prefix}-{}-{id}",
            std::process::id()
        ));
        if path.exists() {
            let _ = fs::remove_dir_all(&path);
        }
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct StubEngine(BrowserEngineKind);

impl BrowserEngineBackend for StubEngine {
    fn kind(&self) -> BrowserEngineKind {
        self.0
    }
    fn snapshot(&self) -> Result<EngineSnapshot, ExtensionError> {
        Ok(EngineSnapshot::default())
    }
    fn drain(&self) -> Result<(), ExtensionError> {
        Ok(())
    }
    fn start(&self) -> Result<(), ExtensionError> {
        Ok(())
    }
    fn restore(&self, _: &EngineSnapshot) -> Result<(), ExtensionError> {
        Ok(())
    }
    fn stop(&self) -> Result<(), ExtensionError> {
        Ok(())
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    coop_extension_mgr::verify::hex_encode(&Sha256::digest(bytes))
}

fn test_keypair(seed_byte: u8) -> Result<(SigningKey, ManifestVerifier), ExtensionError> {
    let key = SigningKey::from_bytes(&[seed_byte; 32]);
    let pubkey = key.verifying_key().to_bytes();
    Ok((key, ManifestVerifier::with_trusted_public_key(pubkey)?))
}

fn build_archive(archive_path: &Path, payload: &[u8]) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let file = File::create(archive_path)?;
    let encoder = zstd::stream::write::Encoder::new(file, 3)?;
    let mut builder = Builder::new(encoder);
    let mut header = Header::new_gnu();
    header.set_size(payload.len() as u64);
    header.set_mode(0o755);
    header.set_cksum();
    builder.append_data(&mut header, "bin/cef-sidecar.exe", payload)?;
    builder.into_inner()?.finish()?;
    Ok(fs::read(archive_path)?)
}

fn build_manifest(
    version: &str,
    protocol_version: u32,
    min_host_version: &str,
    archive_bytes: &[u8],
) -> SignedExtensionManifest {
    SignedExtensionManifest {
        id: "embedded-browser-cef".to_owned(),
        version: version.to_owned(),
        protocol_version,
        os: "windows".to_owned(),
        arch: "x86_64".to_owned(),
        archive_sha256: sha256_hex(archive_bytes),
        archive_size_bytes: archive_bytes.len() as u64,
        entry_binary: "bin/cef-sidecar.exe".to_owned(),
        entry_binary_sha256: None,
        min_host_version: min_host_version.to_owned(),
        download_urls: Vec::new(),
    }
}

#[test]
fn official_release_ed25519_pubkey_is_pinned() -> TestResult {
    assert_eq!(HOST_EXT_PROTOCOL_VERSION, 1);
    assert_eq!(CURRENT_HOST_VERSION, "0.2.0");
    let hex = coop_extension_mgr::verify::hex_encode(&DEFAULT_EXTENSION_RELEASE_PUBKEY);
    assert_eq!(
        hex,
        "373bf4a214c0b76a18f76bd0268cab86db8d0ac085da21925961ef6aaaa224c3"
    );
    let verifier = ManifestVerifier::default_release()?;
    assert_eq!(verifier.public_key_bytes(), DEFAULT_EXTENSION_RELEASE_PUBKEY);
    Ok(())
}

#[test]
fn protocol_version_missing_or_mismatched_is_rejected() -> TestResult {
    let tmp = TempDir::new("proto")?;
    let (key, verifier) = test_keypair(0x91)?;
    let archive_path = tmp.path().join("ext.tar.zst");
    let archive_bytes = build_archive(&archive_path, b"payload-proto")?;

    // Missing protocolVersion field entirely (must fail with Incompatible, not silent default).
    let raw_missing = serde_json::json!({
        "id": "embedded-browser-cef",
        "version": "0.2.0",
        "os": "windows",
        "arch": "x86_64",
        "archive_sha256": sha256_hex(&archive_bytes),
        "archive_size_bytes": archive_bytes.len(),
        "entry_binary": "bin/cef-sidecar.exe",
        "min_host_version": "0.2.0",
        "download_urls": []
    });
    let missing_bytes = serde_json::to_vec(&raw_missing)?;
    let missing_sig = key.sign(&missing_bytes).to_bytes();
    assert!(matches!(
        verifier.verify_and_parse_manifest(&missing_bytes, &missing_sig),
        Err(ExtensionError::Incompatible { .. })
    ));

    // Wrong protocolVersion (2 != 1).
    let wrong_manifest = build_manifest("0.2.0", 2, "0.2.0", &archive_bytes);
    let wrong_bytes = serde_json::to_vec(&wrong_manifest)?;
    let wrong_sig = key.sign(&wrong_bytes).to_bytes();
    assert!(matches!(
        verifier.verify_and_parse_manifest(&wrong_bytes, &wrong_sig),
        Err(ExtensionError::Incompatible { .. })
    ));

    let ext_dir = tmp.path().join("extensions");
    let mut cfg = DownloadConfig::new(&ext_dir);
    cfg.proxy = ProxyConfig::None;
    let downloader = ExtensionDownloader::new(cfg, verifier.clone())?;
    assert!(matches!(
        downloader.import_offline_bundle(&wrong_bytes, &wrong_sig, &archive_path),
        Err(ExtensionError::Incompatible { .. })
    ));

    // HotSwapController must reject missing signature first, then reject incompatible signed manifest.
    let on_disk_dir = ext_dir.join("embedded-browser-cef");
    fs::create_dir_all(&on_disk_dir)?;
    fs::write(on_disk_dir.join("manifest.json"), &wrong_bytes)?;
    let controller = HotSwapController::new(
        &ext_dir,
        Arc::new(StubEngine(BrowserEngineKind::SystemWebView)),
        Arc::new(StubEngine(BrowserEngineKind::CefSidecar)),
    )
    .with_manifest_verifier(verifier);
    assert!(matches!(
        controller.swap_to(BrowserEngineKind::CefSidecar, true),
        Err(ExtensionError::InvalidSignature { .. })
    ));
    fs::write(on_disk_dir.join("manifest.json.sig"), wrong_sig)?;
    assert!(matches!(
        controller.swap_to(BrowserEngineKind::CefSidecar, true),
        Err(ExtensionError::Incompatible { .. })
    ));
    Ok(())
}

#[test]
fn min_host_version_above_current_host_is_rejected() -> TestResult {
    let tmp = TempDir::new("min-host")?;
    let (key, verifier) = test_keypair(0x92)?;
    let archive_path = tmp.path().join("ext.tar.zst");
    let archive_bytes = build_archive(&archive_path, b"payload-host")?;

    let manifest = build_manifest("0.2.0", HOST_EXT_PROTOCOL_VERSION, "0.2.1", &archive_bytes);
    let manifest_bytes = serde_json::to_vec(&manifest)?;
    let sig_bytes = key.sign(&manifest_bytes).to_bytes();

    assert!(matches!(
        verifier.verify_and_parse_manifest(&manifest_bytes, &sig_bytes),
        Err(ExtensionError::Incompatible { .. })
    ));

    let ext_dir = tmp.path().join("extensions");
    let mut cfg = DownloadConfig::new(&ext_dir);
    cfg.proxy = ProxyConfig::None;
    let downloader = ExtensionDownloader::new(cfg, verifier.clone())?;
    assert!(matches!(
        downloader.import_offline_bundle(&manifest_bytes, &sig_bytes, &archive_path),
        Err(ExtensionError::Incompatible { .. })
    ));

    // Succeeds when host_version satisfies min_host_version.
    let newer_policy = InstallPolicy::default().with_host_version("0.2.1");
    let installed = downloader.import_offline_bundle_with_policy(
        &manifest_bytes,
        &sig_bytes,
        &archive_path,
        &newer_policy,
    )?;
    assert_eq!(installed.version, "0.2.0");

    // Default HotSwapController (host 0.2.0) rejects swapping to installed 0.2.1-requiring extension.
    let controller = HotSwapController::new(
        &ext_dir,
        Arc::new(StubEngine(BrowserEngineKind::SystemWebView)),
        Arc::new(StubEngine(BrowserEngineKind::CefSidecar)),
    )
    .with_manifest_verifier(verifier);
    assert!(matches!(
        controller.swap_to(BrowserEngineKind::CefSidecar, true),
        Err(ExtensionError::Incompatible { .. })
    ));
    Ok(())
}

#[tokio::test]
async fn anti_downgrade_rejects_older_version_unless_local_force_reinstall_is_enabled() -> TestResult {
    let tmp = TempDir::new("downgrade")?;
    let (key, verifier) = test_keypair(0x93)?;
    let ext_dir = tmp.path().join("extensions");

    let arch_020 = tmp.path().join("v020.tar.zst");
    let bytes_020 = build_archive(&arch_020, b"cef-0.2.0")?;
    let man_020 = build_manifest("0.2.0", HOST_EXT_PROTOCOL_VERSION, "0.2.0", &bytes_020);
    let raw_020 = serde_json::to_vec(&man_020)?;
    let sig_020 = key.sign(&raw_020).to_bytes();

    let arch_019 = tmp.path().join("v019.tar.zst");
    let bytes_019 = build_archive(&arch_019, b"cef-0.1.9")?;
    let man_019 = build_manifest("0.1.9", HOST_EXT_PROTOCOL_VERSION, "0.2.0", &bytes_019);
    let raw_019 = serde_json::to_vec(&man_019)?;
    let sig_019 = key.sign(&raw_019).to_bytes();

    let arch_021 = tmp.path().join("v021.tar.zst");
    let bytes_021 = build_archive(&arch_021, b"cef-0.2.1")?;
    let man_021 = build_manifest("0.2.1", HOST_EXT_PROTOCOL_VERSION, "0.2.0", &bytes_021);
    let raw_021 = serde_json::to_vec(&man_021)?;
    let sig_021 = key.sign(&raw_021).to_bytes();

    let mut cfg = DownloadConfig::new(&ext_dir);
    cfg.proxy = ProxyConfig::None;
    let downloader = ExtensionDownloader::new(cfg.clone(), verifier.clone())?;

    let installed = downloader.import_offline_bundle(&raw_020, &sig_020, &arch_020)?;
    assert_eq!(installed.version, "0.2.0");
    assert!(ext_dir.join("embedded-browser-cef/manifest.json").is_file());

    // Downgrade 0.2.0 -> 0.1.9 must be rejected under default policy.
    let err = downloader.import_offline_bundle(&raw_019, &sig_019, &arch_019);
    assert!(matches!(
        err,
        Err(ExtensionError::DowngradeRejected { ref id, ref installed, ref candidate })
            if id == "embedded-browser-cef" && installed == "0.2.0" && candidate == "0.1.9"
    ));

    // HotSwapController candidate check also rejects downgrade.
    let controller = HotSwapController::new(
        &ext_dir,
        Arc::new(StubEngine(BrowserEngineKind::SystemWebView)),
        Arc::new(StubEngine(BrowserEngineKind::CefSidecar)),
    );
    assert!(matches!(
        controller.validate_candidate_manifest(&man_019),
        Err(ExtensionError::DowngradeRejected { .. })
    ));

    let online = ExtensionDownloader::new(cfg.with_allow_local_force_reinstall(true), verifier)?;
    let cancel = coop_extension_mgr::DownloadCancelToken::new();
    cancel.cancel();
    assert!(matches!(
        online.download_and_install(&raw_019, &sig_019, &cancel, |_| {}).await,
        Err(ExtensionError::DowngradeRejected { .. })
    ));
    // Explicit local force reinstall allows 0.2.0 -> 0.1.9.
    let force_policy = InstallPolicy::default().with_allow_local_force_reinstall(true);
    let forced = downloader.import_offline_bundle_with_policy(
        &raw_019,
        &sig_019,
        &arch_019,
        &force_policy,
    )?;
    assert_eq!(forced.version, "0.1.9");

    // Subsequent upgrade 0.1.9 -> 0.2.1 succeeds under default policy.
    let upgraded = downloader.import_offline_bundle(&raw_021, &sig_021, &arch_021)?;
    assert_eq!(upgraded.version, "0.2.1");
    Ok(())
}

fn open_locked_dll(path: &str) -> std::io::Result<File> {
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_READ only (no FILE_SHARE_DELETE): mirrors Windows DLL image mapping lock.
        opts.share_mode(0x0000_0001);
    }
    opts.open(path)
}

#[test]
fn dll_lock_grandchild_helper() -> TestResult {
    if std::env::var(HOLDER_ENV).as_deref() != Ok("grandchild") {
        return Ok(());
    }
    let lock_file = std::env::var(HOLDER_FILE_ENV)?;
    let _held = open_locked_dll(&lock_file)?;
    println!("GRANDCHILD_LOCKED");
    std::io::stdout().flush()?;
    // sleep-ok: helper process intentionally holds locked DLL until Win32 Job drain terminates it
    std::thread::sleep(Duration::from_secs(120));
    Ok(())
}

#[test]
fn dll_lock_child_helper() -> TestResult {
    if std::env::var(HOLDER_ENV).as_deref() != Ok("child") {
        return Ok(());
    }
    let lock_file = std::env::var(HOLDER_FILE_ENV)?;
    let _held = open_locked_dll(&lock_file)?;
    let mut grandchild = Command::new(std::env::current_exe()?)
        .args(["--exact", "dll_lock_grandchild_helper", "--nocapture"])
        .env(HOLDER_ENV, "grandchild")
        .env(HOLDER_FILE_ENV, &lock_file)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    if let Some(mut out) = grandchild.stdout.take() {
        let mut buf = [0u8; 64];
        let _ = out.read(&mut buf)?;
    }
    let raw = std::env::var("COOP_PIPE_0")?.parse::<u64>()?;
    #[cfg(windows)]
    let mut ready_pipe =
        unsafe { <File as std::os::windows::io::FromRawHandle>::from_raw_handle(raw as _) };
    #[cfg(unix)]
    let mut ready_pipe =
        unsafe { <File as std::os::fd::FromRawFd>::from_raw_fd(raw as _) };
    ready_pipe.write_all(b"LOCKED")?;
    drop(ready_pipe);
    // sleep-ok: helper process intentionally holds locked DLL until Win32 Job drain terminates it
    std::thread::sleep(Duration::from_secs(120));
    let _ = grandchild.kill();
    let _ = grandchild.wait();
    Ok(())
}

#[tokio::test]
async fn win32_job_drain_releases_locked_dll_and_trash_removes_zero_residue() -> TestResult {
    let tmp = TempDir::new("dll-lock-drain")?;
    let ext_dir = tmp.path().join("extensions");
    let bin_dir = ext_dir.join("embedded-browser-cef/versions/0.2.0/bin");
    let unrelated_dir = ext_dir.join("other-extension");
    let stale_trash = ext_dir.join(".trash-embedded-browser-cef-00112233445566778899aabbccddeeff");
    fs::create_dir_all(&bin_dir)?;
    fs::create_dir_all(&unrelated_dir)?;
    fs::create_dir_all(&stale_trash)?;

    let dll_path = bin_dir.join("libcef.dll");
    let readonly_pak = bin_dir.join("resources.pak");
    fs::write(&dll_path, b"mock-libcef-dll-binary")?;
    fs::write(&readonly_pak, b"mock-readonly-pak")?;
    fs::write(stale_trash.join("stale.tmp"), b"leftover")?;
    fs::write(unrelated_dir.join("keep.txt"), b"keep")?;

    // Mark resources.pak read-only to verify exponential backoff clears read-only attributes.
    let mut perms = fs::metadata(&readonly_pak)?.permissions();
    perms.set_readonly(true);
    fs::set_permissions(&readonly_pak, perms)?;

    let mut guarded = coop_process_guard::GuardedChild::spawn(SpawnSpec {
        program: std::env::current_exe()?,
        args: ["--exact", "dll_lock_child_helper", "--nocapture"]
            .map(OsString::from)
            .to_vec(),
        cwd: None,
        env_clear: false,
        envs: vec![
            (HOLDER_ENV.into(), "child".into()),
            (HOLDER_FILE_ENV.into(), dll_path.as_os_str().to_os_string()),
        ],
        kill_on_parent_death: true,
        hide_window: true,
        extra_pipes: 1,
    })?;
    let mut ready_pipe = guarded.take_extra_pipe(0).ok_or("missing ready pipe")?;
    let mut ready_buf = [0u8; 6];
    ready_pipe.read_exact(&mut ready_buf)?;
    assert_eq!(&ready_buf, b"LOCKED");
    drop(ready_pipe);

    // On Windows, verify libcef.dll is actively locked by the live child + grandchild tree.
    #[cfg(windows)]
    assert!(
        fs::remove_file(&dll_path).is_err(),
        "expected libcef.dll to be locked while child + grandchild hold open handles"
    );

    let controller = HotSwapController::new(
        &ext_dir,
        Arc::new(StubEngine(BrowserEngineKind::SystemWebView)),
        Arc::new(StubEngine(BrowserEngineKind::CefSidecar)),
    );
    // Startup sweep inside HotSwapController::new should already have removed stale_trash.
    assert!(!stale_trash.exists());

    // Recreate a leftover trash dir right before uninstall to verify cleanup sweep too.
    let pre_uninstall_trash =
        ext_dir.join(".trash-embedded-browser-cef-ffeeddccbbaa99887766554433221100");
    fs::create_dir_all(&pre_uninstall_trash)?;
    fs::write(pre_uninstall_trash.join("old.dll"), b"stale")?;

    controller.attach_sidecar(SidecarProcessHandle::from_guarded_child(guarded));
    controller.swap_to(BrowserEngineKind::CefSidecar, true)?;

    let report = controller.uninstall_zero_residue()?;
    assert!(report.terminated_sidecar);
    assert!(report.remaining_residue.is_empty());
    assert!(!ext_dir.join("embedded-browser-cef").exists());
    assert!(!pre_uninstall_trash.exists());
    assert!(unrelated_dir.join("keep.txt").is_file());

    // Confirm zero `.trash-*` directories remain under extensions_dir.
    for entry in fs::read_dir(&ext_dir)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        assert!(
            !name.starts_with(".trash-"),
            "unexpected leftover trash entry: {name}"
        );
    }

    // Explicit sweep_leftover_trash on clean directory returns empty list.
    assert!(sweep_leftover_trash(&ext_dir)?.is_empty());
    Ok(())
}
