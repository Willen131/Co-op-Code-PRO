use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use coop_extension_mgr::{
    DownloadCancelToken, DownloadConfig, ExtensionDownloader, ExtensionError,
    HOST_EXT_PROTOCOL_VERSION, ManifestVerifier, ProxyConfig, SignedExtensionManifest,
    extract_tar_zst_safely, verify_archive_sha256, verify_manifest_signature,
};
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};
use tar::{Builder, EntryType, Header};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

type TestResult = Result<(), Box<dyn std::error::Error>>;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Result<Self, std::io::Error> {
        let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
        let path =
            std::env::temp_dir().join(format!("coop-ext-mgr-{prefix}-{}-{id}", std::process::id()));
        if path.exists() {
            let _ = fs::remove_dir_all(&path);
        }
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn atomic_write_replaces_readonly_metadata_without_temp_residue() -> TestResult {
    use coop_extension_mgr::trash_cleanup::write_file_atomic;
    let tmp = TempDir::new("replace-readonly")?;
    let target = tmp.path().join("manifest.json");
    fs::write(&target, b"old")?;
    let mut perms = fs::metadata(&target)?.permissions();
    perms.set_readonly(true);
    fs::set_permissions(&target, perms)?;
    write_file_atomic(&target, b"new", "manifest")?;
    assert_eq!(fs::read(&target)?, b"new");
    assert_eq!(fs::read_dir(tmp.path())?.count(), 1);
    Ok(())
}

#[cfg(unix)]
#[test]
fn readonly_cleanup_skips_external_symlinks() -> TestResult {
    use coop_extension_mgr::trash_cleanup::clear_readonly_recursive;
    use std::os::unix::fs::{PermissionsExt, symlink};
    let tmp = TempDir::new("readonly-links")?;
    let target = tmp.path().join("outside");
    fs::write(&target, b"keep")?;
    fs::set_permissions(&target, fs::Permissions::from_mode(0o400))?;
    let dir = tmp.path().join("trash");
    fs::create_dir(&dir)?;
    symlink(&target, dir.join("link"))?;
    clear_readonly_recursive(&dir);
    assert_eq!(fs::metadata(target)?.permissions().mode() & 0o777, 0o400);
    Ok(())
}

fn archive_entries(path: &Path, entries: &[(EntryType, &str, &str)]) -> TestResult {
    let encoder = zstd::stream::write::Encoder::new(File::create(path)?, 1)?;
    let mut builder = Builder::new(encoder);
    for &(kind, name, value) in entries {
        let mut header = Header::new_gnu();
        header.set_mode(0o644);
        header.set_entry_type(kind);
        if kind.is_file() {
            header.set_size(value.len() as u64);
            builder.append_data(&mut header, name, value.as_bytes())?;
        } else {
            header.set_size(0);
            builder.append_link(&mut header, name, value)?;
        }
    }
    builder.into_inner()?.finish()?;
    Ok(())
}

#[test]
fn archive_checks_forward_links_hardlink_sources_and_case_aliases() -> TestResult {
    use EntryType::{Link, Regular, Symlink};
    let tmp = TempDir::new("link-chain")?;
    let archive = tmp.path().join("payload.tar.zst");
    let out = tmp.path().join("out");
    let outside = tmp.path().join("outside");
    fs::write(&outside, b"untouched")?;
    for entries in [
        [
            (Symlink, "escape", "sub/up/../../outside"),
            (Symlink, "sub/up", ".."),
        ],
        [
            (Symlink, "sub/up", ".."),
            (Symlink, "escape", "sub/up/../../outside"),
        ],
        [(Symlink, "alias", "real"), (Link, "copy", "alias/file")],
        [(Symlink, "alias", "real"), (Link, "copy", "alias")],
        [
            (Symlink, "Alias", "real"),
            (Regular, "alias/file", "changed"),
        ],
        [
            (Regular, "Bin/file", "original"),
            (Regular, "bin/FILE", "changed"),
        ],
        [(Regular, "file", "original"), (Link, "copy", "outside")],
    ] {
        archive_entries(&archive, &entries)?;
        let result = extract_tar_zst_safely(&archive, &out);
        assert!(
            matches!(result, Err(ExtensionError::UnsafePath { .. })),
            "{entries:?}: {result:?}"
        );
        assert!(!out.exists());
        assert_eq!(fs::read(&outside)?, b"untouched");
    }
    archive_entries(
        &archive,
        &[(Regular, "file", "payload"), (Link, "copy", "file")],
    )?;
    extract_tar_zst_safely(&archive, &out)?;
    assert_eq!(fs::read(out.join("copy"))?, b"payload");
    assert!(matches!(
        extract_tar_zst_safely(&archive, &out),
        Err(ExtensionError::UnsafePath { .. })
    ));
    assert_eq!(fs::read(out.join("file"))?, b"payload");
    Ok(())
}

#[test]
fn concurrent_trash_removal_claims_readonly_tree_once() -> TestResult {
    use coop_extension_mgr::{atomic_trash_and_remove_dir, sweep_leftover_trash};
    use std::sync::Barrier;
    let tmp = TempDir::new("trash-race")?;
    let dir = tmp.path().join("install");
    fs::create_dir(&dir)?;
    let file = dir.join("readonly");
    fs::write(&file, b"payload")?;
    for path in [&file, &dir] {
        let mut perms = fs::metadata(path)?.permissions();
        perms.set_readonly(true);
        fs::set_permissions(path, perms)?;
    }
    let barrier = Barrier::new(8);
    let removed = std::thread::scope(|scope| -> Result<usize, Box<dyn std::error::Error>> {
        let handles: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    atomic_trash_and_remove_dir(&dir, "install")
                })
            })
            .collect();
        let mut claimed = 0;
        for worker in handles {
            claimed += usize::from(
                worker
                    .join()
                    .map_err(|_| "trash worker panicked")??
                    .is_some(),
            );
        }
        Ok(claimed)
    })?;
    assert_eq!(removed, 1);
    assert!(!dir.exists());
    assert!(sweep_leftover_trash(tmp.path())?.is_empty());
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    coop_extension_mgr::verify::hex_encode(&digest)
}

fn test_keypair(seed_byte: u8) -> Result<(SigningKey, ManifestVerifier), ExtensionError> {
    let key = SigningKey::from_bytes(&[seed_byte; 32]);
    let pubkey = key.verifying_key().to_bytes();
    let verifier = ManifestVerifier::with_trusted_public_key(pubkey)?;
    Ok((key, verifier))
}

fn build_valid_archive(archive_path: &Path) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let file = File::create(archive_path)?;
    let encoder = zstd::stream::write::Encoder::new(file, 3)?;
    let mut builder = Builder::new(encoder);
    let payload = b"coop-cef-sidecar-stub-binary";
    let mut header = Header::new_gnu();
    header.set_size(payload.len() as u64);
    header.set_mode(0o755);
    header.set_cksum();
    builder.append_data(&mut header, "bin/cef-sidecar.exe", &payload[..])?;
    let encoder = builder.into_inner()?;
    encoder.finish()?;
    Ok(fs::read(archive_path)?)
}

fn build_malicious_archive(
    archive_path: &Path,
    entry_type: EntryType,
    path: &str,
    link_target: Option<&str>,
) -> TestResult {
    let file = File::create(archive_path)?;
    let mut encoder = zstd::stream::write::Encoder::new(file, 1)?;
    let data = if link_target.is_some() {
        &[][..]
    } else {
        b"evil"
    };
    let mut hdr = [0u8; 512];
    copy_padded(&mut hdr[0..100], path.as_bytes());
    copy_padded(&mut hdr[100..108], b"0000644\0");
    copy_padded(&mut hdr[108..116], b"0000000\0");
    copy_padded(&mut hdr[116..124], b"0000000\0");
    copy_padded(
        &mut hdr[124..136],
        format!("{:011o}\0", data.len()).as_bytes(),
    );
    copy_padded(&mut hdr[136..148], b"00000000000\0");
    hdr[148..156].fill(b' ');
    hdr[156] = entry_type.as_byte();
    if let Some(target) = link_target {
        copy_padded(&mut hdr[157..257], target.as_bytes());
    }
    copy_padded(&mut hdr[257..263], b"ustar\0");
    copy_padded(&mut hdr[263..265], b"00");
    let checksum: u32 = hdr.iter().map(|&b| u32::from(b)).sum();
    copy_padded(&mut hdr[148..156], format!("{checksum:06o}\0 ").as_bytes());

    std::io::Write::write_all(&mut encoder, &hdr)?;
    if !data.is_empty() {
        let mut block = [0u8; 512];
        copy_padded(&mut block, data);
        std::io::Write::write_all(&mut encoder, &block)?;
    }
    std::io::Write::write_all(&mut encoder, &[0u8; 1024])?;
    encoder.finish()?;
    Ok(())
}

fn copy_padded(dst: &mut [u8], src: &[u8]) {
    let n = dst.len().min(src.len());
    dst[..n].copy_from_slice(&src[..n]);
}

fn sample_manifest(archive_bytes: &[u8], urls: Vec<String>) -> SignedExtensionManifest {
    SignedExtensionManifest {
        id: "embedded-browser-cef".to_owned(),
        version: "1.2.3".to_owned(),
        protocol_version: HOST_EXT_PROTOCOL_VERSION,
        os: "windows".to_owned(),
        arch: "x86_64".to_owned(),
        archive_sha256: sha256_hex(archive_bytes),
        archive_size_bytes: archive_bytes.len() as u64,
        entry_binary: "bin/cef-sidecar.exe".to_owned(),
        entry_binary_sha256: None,
        min_host_version: "0.2.0".to_owned(),
        download_urls: urls,
    }
}

#[test]
fn ed25519_manifest_signature_verifies_raw_and_base64_and_rejects_tamper() -> TestResult {
    let (key, verifier) = test_keypair(0x42)?;
    let manifest = sample_manifest(
        b"archive-body",
        vec!["https://example.invalid/a.tar.zst".to_owned()],
    );
    let manifest_bytes = serde_json::to_vec(&manifest)?;
    let sig = key.sign(&manifest_bytes);
    let sig_b64 = STANDARD.encode(sig.to_bytes());

    let verified_raw = verifier.verify_and_parse_manifest(&manifest_bytes, &sig.to_bytes())?;
    assert_eq!(verified_raw.manifest(), &manifest);
    verifier.verify_manifest_signature(&manifest_bytes, sig_b64.as_bytes())?;

    let mut tampered = manifest_bytes.clone();
    if let Some(last) = tampered.last_mut() {
        *last ^= 0x01;
    }
    let err = verifier.verify_and_parse_manifest(&tampered, &sig.to_bytes());
    assert!(matches!(err, Err(ExtensionError::InvalidSignature { .. })));

    let default_err = verify_manifest_signature(&manifest_bytes, &sig.to_bytes());
    assert!(matches!(
        default_err,
        Err(ExtensionError::InvalidSignature { .. })
    ));
    Ok(())
}

#[test]
fn archive_sha256_streaming_check_validates_digest_and_size() -> TestResult {
    let tmp = TempDir::new("sha256")?;
    let path = tmp.path().join("pkg.tar.zst");
    let data = b"hello signed extension world";
    fs::write(&path, data)?;
    let hex = sha256_hex(data);

    let got = verify_archive_sha256(&path, &hex.to_ascii_uppercase(), data.len() as u64)?;
    assert_eq!(got, hex);

    let bad_size = verify_archive_sha256(&path, &hex, data.len() as u64 + 1);
    assert!(matches!(bad_size, Err(ExtensionError::SizeMismatch { .. })));

    let bad_hex = verify_archive_sha256(&path, &"0".repeat(64), data.len() as u64);
    assert!(matches!(
        bad_hex,
        Err(ExtensionError::ChecksumMismatch { .. })
    ));
    Ok(())
}

#[test]
fn tar_zst_extractor_rejects_traversal_and_escaping_links() -> TestResult {
    let tmp = TempDir::new("tar-guard")?;
    let cases = [
        (EntryType::Regular, "../escape.txt", None),
        (EntryType::Regular, "/etc/passwd", None),
        (EntryType::Regular, "sub\\..\\escape.txt", None),
        (EntryType::Symlink, "bad-sym", Some("../outside.txt")),
        (EntryType::Symlink, "abs-sym", Some("/etc/shadow")),
        (EntryType::Link, "bad-hard", Some("../outside.txt")),
    ];
    for (idx, (entry_type, path, link_target)) in cases.iter().enumerate() {
        let archive = tmp.path().join(format!("bad-{idx}.tar.zst"));
        let target = tmp.path().join(format!("out-{idx}"));
        build_malicious_archive(&archive, *entry_type, path, *link_target)?;
        let res = extract_tar_zst_safely(&archive, &target);
        assert!(
            matches!(res, Err(ExtensionError::UnsafePath { .. })),
            "expected UnsafePath for case {idx} ({path}), got {res:?}"
        );
        assert!(
            !target.exists(),
            "target dir should be cleaned after failure"
        );
    }

    let ok_archive = tmp.path().join("ok.tar.zst");
    let ok_target = tmp.path().join("ok-out");
    build_valid_archive(&ok_archive)?;
    let extracted = extract_tar_zst_safely(&ok_archive, &ok_target)?;
    assert_eq!(extracted.len(), 1);
    let mut content = String::new();
    File::open(ok_target.join("bin/cef-sidecar.exe"))?.read_to_string(&mut content)?;
    assert_eq!(content, "coop-cef-sidecar-stub-binary");
    Ok(())
}

#[test]
fn offline_bundle_import_verifies_signature_before_archive_and_commits() -> TestResult {
    let tmp = TempDir::new("offline")?;
    let (key, verifier) = test_keypair(0x55)?;
    let archive_path = tmp.path().join("embedded-browser-cef.tar.zst");
    let archive_bytes = build_valid_archive(&archive_path)?;
    let manifest = sample_manifest(&archive_bytes, vec![]);
    let manifest_bytes = serde_json::to_vec(&manifest)?;
    let sig_bytes = key.sign(&manifest_bytes).to_bytes();

    let mut config = DownloadConfig::new(tmp.path().join("extensions"));
    config.proxy = ProxyConfig::None;
    let downloader = ExtensionDownloader::new(config, verifier)?;

    let missing_archive = tmp.path().join("does-not-exist.tar.zst");
    let mut bad_manifest = manifest_bytes.clone();
    bad_manifest.push(b' ');
    let err = downloader.import_offline_bundle(&bad_manifest, &sig_bytes, &missing_archive);
    for name in [
        "",
        ".",
        "..",
        "../archive",
        r"..\archive",
        "/archive",
        r"C:\archive",
        "C:archive",
        r"\\server\file",
        "folder/file",
        r"folder\file",
        "file/",
        "file:stream",
        "file\0",
        ".. ",
        "CON",
    ] {
        assert!(
            matches!(
                downloader.import_offline_bundle_dir(tmp.path(), name),
                Err(ExtensionError::UnsafePath { .. })
            ),
            "{name:?}"
        );
    }
    assert!(matches!(err, Err(ExtensionError::InvalidSignature { .. })));

    let installed = downloader.import_offline_bundle(&manifest_bytes, &sig_bytes, &archive_path)?;
    assert_eq!(installed.id, "embedded-browser-cef");
    assert_eq!(installed.version, "1.2.3");
    assert!(installed.entry_binary_path.is_file());
    assert!(installed.version_dir.join("manifest.json").is_file());
    assert!(installed.version_dir.join("manifest.json.sig").is_file());
    assert!(!installed.version_dir.with_extension("staging").exists());
    let versions = installed
        .version_dir
        .parent()
        .ok_or("missing versions directory")?;
    for entry in fs::read_dir(versions)? {
        assert!(!entry?.file_name().to_string_lossy().ends_with(".staging"));
    }
    Ok(())
}

async fn spawn_range_server(
    payload: Vec<u8>,
    fail_first_request: bool,
) -> Result<
    (
        String,
        Arc<AtomicUsize>,
        Arc<tokio::sync::Mutex<Option<String>>>,
    ),
    std::io::Error,
> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let hits = Arc::new(AtomicUsize::new(0));
    let seen_range = Arc::new(tokio::sync::Mutex::new(None));
    let hits_c = Arc::clone(&hits);
    let range_c = Arc::clone(&seen_range);

    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let hit = hits_c.fetch_add(1, Ordering::SeqCst);
            let mut req_buf = [0u8; 4096];
            let Ok(n) = stream.read(&mut req_buf).await else {
                continue;
            };
            let req = String::from_utf8_lossy(&req_buf[..n]);
            let range_header = req.lines().find_map(|line| {
                let (k, v) = line.split_once(':')?;
                k.eq_ignore_ascii_case("range").then(|| v.trim().to_owned())
            });
            if range_header.is_some() {
                *range_c.lock().await = range_header.clone();
            }
            if fail_first_request && hit == 0 {
                let _ = stream
                    .write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
                continue;
            }
            if let Some(range) = range_header
                && let Some(start_str) = range
                    .strip_prefix("bytes=")
                    .and_then(|s| s.strip_suffix('-'))
                && let Ok(start) = start_str.parse::<usize>()
                && start < payload.len()
            {
                let body = &payload[start..];
                let total = payload.len();
                let head = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{}/{total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    total - 1,
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(body).await;
                continue;
            }
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload.len()
            );
            let _ = stream.write_all(head.as_bytes()).await;
            let _ = stream.write_all(&payload).await;
        }
    });
    Ok((
        format!("http://{addr}/embedded-browser-cef.tar.zst"),
        hits,
        seen_range,
    ))
}

#[tokio::test]
async fn multi_mirror_rejects_redirect_to_loopback_and_mismatched_range() -> TestResult {
    let tmp = TempDir::new("redirect-range")?;
    let (key, verifier) = test_keypair(0x52)?;
    let mut config = DownloadConfig::new(tmp.path());
    config.allow_insecure_http = true; // Local HTTP fixture.
    config.proxy = ProxyConfig::None;
    config.max_retries_per_mirror = 0;
    let downloader = ExtensionDownloader::new(config, verifier)?;
    let cancel = DownloadCancelToken::new();
    let (target, hits, _) = spawn_range_server(b"abc".to_vec(), false).await?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/archive", listener.local_addr()?);
    let server = tokio::spawn(async move {
        for response in [
            format!("HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 1-2/4\r\nContent-Length: 2\r\nConnection: close\r\n\r\nbc".into(),
        ] {
            let (mut connection,_) = listener.accept().await?;
            let mut request = [0;4096];
            let _ = connection.read(&mut request).await?;
            connection.write_all(response.as_bytes()).await?;
        }
        Ok::<_, std::io::Error>(())
    });
    let manifest = serde_json::to_vec(&sample_manifest(b"abc", vec![url]))?;
    let sig = key.sign(&manifest).to_bytes();
    let cache = tmp.path().join("embedded-browser-cef/cache");
    fs::create_dir_all(&cache)?;
    let part = cache.join("1.2.3.tar.zst.part");
    fs::write(&part, b"a")?;
    for _ in 0..2 {
        assert!(matches!(
            downloader
                .download_and_install(&manifest, &sig, &cancel, |_| {})
                .await,
            Err(ExtensionError::Download { .. })
        ));
        assert_eq!(fs::read(&part)?, b"a");
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    }
    server.await??;
    Ok(())
}

#[tokio::test]
async fn oversized_metadata_and_chunked_archives_stop_before_install() -> TestResult {
    let tmp = TempDir::new("limits")?;
    let (key, verifier) = test_keypair(0x53)?;
    let mut config = DownloadConfig::new(tmp.path());
    config.allow_insecure_http = true; // Local HTTP fixture.
    config.proxy = ProxyConfig::None;
    config.max_retries_per_mirror = 0;
    let downloader = ExtensionDownloader::new(config, verifier)?;
    let cancel = DownloadCancelToken::new();
    let (url, hits, _) = spawn_range_server(vec![0; 1024 * 1024 + 1], false).await?;
    let res = downloader
        .fetch_and_install_from_urls(&url, &url, &cancel, |_| {})
        .await;
    assert!(matches!(res,Err(ExtensionError::Download{reason,..}) if reason.contains("exceeds")));
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/archive", listener.local_addr()?);
    let server = tokio::spawn(async move {
        let (mut connection, _) = listener.accept().await?;
        let mut request = [0; 4096];
        let _ = connection.read(&mut request).await?;
        connection.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n6\r\nabcdef\r\n0\r\n\r\n").await
    });
    let manifest = serde_json::to_vec(&sample_manifest(b"abc", vec![url]))?;
    let sig = key.sign(&manifest).to_bytes();
    let res = downloader
        .download_and_install(&manifest, &sig, &cancel, |_| {})
        .await;
    assert!(matches!(
        res,
        Err(ExtensionError::SizeMismatch {
            expected: 3,
            actual: 6,
            ..
        })
    ));
    assert_eq!(downloader.last_downloaded_bytes(), 0);
    assert!(
        !tmp.path()
            .join("embedded-browser-cef/cache/1.2.3.tar.zst.part")
            .exists()
    );
    server.await??;
    Ok(())
}

#[tokio::test]
async fn tampered_manifest_is_rejected_strictly_before_any_download() -> TestResult {
    let tmp = TempDir::new("tamper-before-dl")?;
    let (key, verifier) = test_keypair(0x66)?;
    let (url, hits, _) = spawn_range_server(b"never-downloaded".to_vec(), false).await?;
    let manifest = sample_manifest(b"never-downloaded", vec![url]);
    let manifest_bytes = serde_json::to_vec(&manifest)?;
    let sig_bytes = key.sign(&manifest_bytes).to_bytes();
    let mut tampered = manifest_bytes;
    tampered.push(b'!');

    let mut config = DownloadConfig::new(tmp.path().join("extensions"));
    config.proxy = ProxyConfig::None;
    let downloader = ExtensionDownloader::new(config, verifier)?;
    let res = downloader
        .download_and_install(&tampered, &sig_bytes, &DownloadCancelToken::new(), |_| {})
        .await;
    assert!(matches!(res, Err(ExtensionError::InvalidSignature { .. })));
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn multi_mirror_failover_resumes_part_file_via_http_range_and_stages() -> TestResult {
    let tmp = TempDir::new("range-resume")?;
    let (key, verifier) = test_keypair(0x77)?;
    let archive_src = tmp.path().join("src.tar.zst");
    let archive_bytes = build_valid_archive(&archive_src)?;

    let (mirror1_url, m1_hits, _) = spawn_range_server(Vec::new(), true).await?;
    let (mirror2_url, m2_hits, m2_range) = spawn_range_server(archive_bytes.clone(), false).await?;

    let ext_dir = tmp.path().join("extensions");
    let cache_dir = ext_dir.join("embedded-browser-cef/cache");
    fs::create_dir_all(&cache_dir)?;
    let split = archive_bytes.len() / 2;
    fs::write(
        cache_dir.join("1.2.3.tar.zst.part"),
        &archive_bytes[..split],
    )?;

    let manifest = sample_manifest(&archive_bytes, vec![mirror1_url, mirror2_url]);
    let manifest_bytes = serde_json::to_vec(&manifest)?;
    let sig_bytes = key.sign(&manifest_bytes).to_bytes();

    let mut config = DownloadConfig::new(&ext_dir);
    config.allow_insecure_http = true; // Local HTTP fixture.
    config.proxy = ProxyConfig::None;
    config.max_retries_per_mirror = 0;
    config.timeout = Duration::from_secs(10);
    let downloader = ExtensionDownloader::new(config, verifier)?;

    let progress_hits = Arc::new(AtomicUsize::new(0));
    let p_hits = Arc::clone(&progress_hits);
    let installed = downloader
        .download_and_install(
            &manifest_bytes,
            &sig_bytes,
            &DownloadCancelToken::new(),
            move |_| {
                p_hits.fetch_add(1, Ordering::SeqCst);
            },
        )
        .await?;

    assert_eq!(m1_hits.load(Ordering::SeqCst), 1);
    assert_eq!(m2_hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        m2_range.lock().await.as_deref(),
        Some(format!("bytes={split}-").as_str())
    );
    assert!(progress_hits.load(Ordering::SeqCst) >= 1);
    assert!(installed.entry_binary_path.is_file());
    assert!(!cache_dir.join("1.2.3.tar.zst.part").exists());

    let cancel = DownloadCancelToken::new();
    cancel.cancel();
    let cancelled = downloader
        .download_and_install(&manifest_bytes, &sig_bytes, &cancel, |_| {})
        .await;
    assert!(matches!(cancelled, Err(ExtensionError::Cancelled { .. })));
    Ok(())
}
