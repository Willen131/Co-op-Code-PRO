//! Verify installer inputs, release metadata and artifact hashes.
use crate::{Error, Result, read, root};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{fs, io::Read, path::Path};

fn size(path: &Path) -> Result<u64> {
    let info = path
        .symlink_metadata()
        .map_err(|e| Error::Check(format!("{}: {e}", path.display())))?;
    if !info.is_file()
        || info.len() == 0
        || !path.canonicalize()?.starts_with(root().canonicalize()?)
    {
        return Err(Error::Check(format!(
            "invalid package file: {}",
            path.display()
        )));
    }
    Ok(info.len())
}

fn verify_path(expected: &Path, relative: &Path, declared: &Value) -> Result<()> {
    // Older local manifests recorded the exact absolute location. Neither
    // representation is used to select the file we open.
    let path = declared.as_str().map(Path::new);
    if path != Some(expected) && path != Some(relative) {
        return Err(Error::Check(format!(
            "expected {}, manifest contains {declared}",
            expected.display()
        )));
    }
    Ok(())
}

pub(super) fn artifact(path: &Path, record: &Value) -> Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| Error::Check("missing artifact name".into()))?;
    verify_path(
        path,
        Path::new(name),
        record.get("path").unwrap_or(&record["archive"]),
    )?;
    let actual = size(path)?;
    if record["size_bytes"].as_u64() != Some(actual) {
        return Err(Error::Check(format!(
            "{}: size {actual} differs from manifest",
            path.display()
        )));
    }
    if let Some(expected) = record.get("sha256") {
        let mut file = fs::File::open(path)?;
        let mut hash = Sha256::new();
        let mut chunk = vec![0_u8; 64 * 1024];
        loop {
            let count = file.read(&mut chunk)?;
            if count == 0 {
                break;
            }
            hash.update(&chunk[..count]);
        }
        if expected.as_str() != Some(format!("{:x}", hash.finalize()).as_str()) {
            return Err(Error::Check(format!(
                "{}: SHA-256 mismatch",
                path.display()
            )));
        }
    }
    Ok(())
}

fn release(dir: &Path, version: &str) -> Result<()> {
    let file = dir.join(format!("release-manifest-v{version}.json"));
    size(&file)?;
    let data: Value = serde_json::from_slice(&fs::read(file)?)?;
    if data["version"] != version {
        return Err(Error::Check(format!("expected release version {version}")));
    }
    let sums = dir.join("SHA256SUMS.txt");
    verify_path(&sums, Path::new("SHA256SUMS.txt"), &data["checksums_file"])?;
    size(&sums)?;
    let sums = fs::read_to_string(sums)?;
    let items = &data["artifacts"];
    for (key, name, magic) in [
        (
            "windows_nsis_installer",
            format!("Co-op-Code-{version}-windows-x64-setup.exe"),
            b"MZ".as_slice(),
        ),
        (
            "windows_portable_zip",
            format!("Co-op-Code-{version}-windows-x64-portable.zip"),
            b"PK\x03\x04",
        ),
        (
            "windows_portable_tar_xz",
            format!("Co-op-Code-{version}-windows-x64-portable.tar.xz"),
            b"\xfd7zXZ\0".as_slice(),
        ),
        (
            "linux_musl_tar_zst",
            format!("coop-server-{version}-linux-x86_64-musl.tar.zst"),
            b"\x28\xb5\x2f\xfd",
        ),
    ] {
        if matches!(key, "linux_musl_tar_zst" | "windows_portable_tar_xz")
            && items.get(key).is_none()
            && !dir.join(&name).try_exists()?
        {
            continue;
        }
        let record = &items[key];
        let path = dir.join(&name);
        artifact(&path, record)?;
        let mut header = vec![0; magic.len()];
        fs::File::open(&path)?.read_exact(&mut header)?;
        if header != magic {
            return Err(Error::Check(format!("{name}: wrong file signature")));
        }
        let digest = record["sha256"].as_str().unwrap_or_default();
        let entry = format!("{digest}  {name}");
        if digest.len() != 64
            || !digest.bytes().all(|b| b.is_ascii_hexdigit())
            || !sums.lines().any(|line| line == entry)
        {
            return Err(Error::Check(format!(
                "{name}: manifest and SHA256SUMS.txt disagree"
            )));
        }
    }
    let cef_rel = Path::new("extensions/embedded-browser-cef");
    let cef = dir.join(cef_rel);
    if items.get("cef_extension_bundle").is_some() || cef.try_exists()? {
        let record = &items["cef_extension_bundle"];
        verify_path(&cef, cef_rel, &record["path"])?;
        for name in [
            "manifest.json",
            "manifest.json.sig",
            "embedded-browser-win-x64.tar.zst",
        ] {
            size(&cef.join(name))?;
        }
        let count = fs::read_dir(&cef)?
            .collect::<std::io::Result<Vec<_>>>()?
            .len();
        if record["file_count"].as_u64() != Some(count as u64) {
            return Err(Error::Check("CEF file count differs from manifest".into()));
        }
    }
    println!(
        "package: {} paths, sizes, file signatures and SHA-256 digests verified",
        dir.display()
    );
    Ok(())
}

pub(super) fn check(required: bool) -> Result<()> {
    for path in [
        "core/bins/coop-desktop/src/main.rs",
        "core/bins/coop-server/src/main.rs",
        "apps/web/index.html",
        "packaging/windows/coop-code-installer.nsi",
        "packaging/windows/coop-installer-helpers.nsh",
        "packaging/windows/coop-installer-i18n.nsh",
        "packaging/linux/coop-server.service",
    ] {
        size(&root().join(path))?;
    }
    let installer = read("packaging/windows/coop-code-installer.nsi")?;
    for path in ["coop-desktop.exe", "coop-server.exe", r"resources\web\*.*"] {
        let stage = format!(r#""${{STAGE_DIR}}\{path}""#);
        if !installer
            .lines()
            .any(|l| l.trim_start().starts_with("File ") && l.contains(&stage))
        {
            return Err(Error::Check(format!("installer missing {stage}")));
        }
    }
    let version = env!("CARGO_PKG_VERSION");
    let dir = std::env::var_os("COOP_RELEASE_DIR")
        .map(|path| root().join(path))
        .unwrap_or_else(|| root().join(format!("dist/release-v{version}")));
    if required || dir.try_exists()? {
        release(&dir, version)
    } else {
        println!(
            "package: source and installer paths verified; no {} artifacts (use --artifacts to require them)",
            dir.display()
        );
        Ok(())
    }
}
