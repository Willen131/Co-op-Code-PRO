//! Signed embedded-browser-cef .tar.zst packager (1:1 parity with package-cef-extension.py).
use crate::{
    Error, Result,
    cef_package_cli::{PackageArgs, parse_args},
    root,
    tar_zst::{TarEntry, hex_decode, hex_encode, normalize_rel_path, sha256_file, write_tar_zst},
};
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    env, fs,
    path::{Path, PathBuf},
};

fn default_binary_path(target_os: &str) -> PathBuf {
    let name = if target_os == "windows" {
        "coop-cef-sidecar.exe"
    } else {
        "coop-cef-sidecar"
    };
    root().join(".tmp").join("cmake-cef").join(name)
}

fn join_rel(base: &Path, rel: &str) -> PathBuf {
    let mut path = base.to_path_buf();
    for seg in rel.split('/') {
        path.push(seg);
    }
    path
}

fn user_home() -> Option<PathBuf> {
    if cfg!(windows) {
        env::var_os("USERPROFILE")
            .or_else(|| env::var_os("HOME"))
            .map(PathBuf::from)
    } else {
        env::var_os("HOME").map(PathBuf::from)
    }
}

fn decode_seed_text(text: &str) -> Result<Vec<u8>> {
    if text.len() == 64
        && let Ok(raw) = hex_decode(text)
    {
        return Ok(raw);
    }
    BASE64
        .decode(text.as_bytes())
        .map_err(|e| Error::Check(format!("invalid base64 signing seed: {e}")))
}

fn load_signing_seed(
    seed_hex: Option<&str>,
    seed_file: Option<&str>,
    seed_env: Option<&str>,
) -> Result<Option<[u8; 32]>> {
    let count = usize::from(seed_hex.is_some())
        + usize::from(seed_file.is_some())
        + usize::from(seed_env.is_some());
    if count > 1 {
        return Err(Error::Check(
            "specify at most one of --signing-seed-hex, --signing-seed-file, --signing-seed-env"
                .into(),
        ));
    }
    let mut resolved_file = seed_file.map(ToOwned::to_owned);
    if count == 0 {
        resolved_file = env::var("COOP_EXT_SIGNING_KEY_FILE")
            .ok()
            .filter(|v| !v.is_empty());
        if resolved_file.is_none()
            && let Some(home) = user_home()
        {
            let default = home.join(".coop-code/release-keys/coop-ext-ed25519.key");
            if default.is_file() {
                resolved_file = Some(default.to_string_lossy().into_owned());
            }
        }
    }
    let raw = if let Some(hex) = seed_hex {
        hex_decode(hex.trim())?
    } else if let Some(path) = resolved_file {
        let content = fs::read(&path).map_err(|e| Error::Check(format!("{path}: {e}")))?;
        if content.len() == 32 {
            content
        } else {
            let text = String::from_utf8(content)
                .map_err(|e| Error::Check(format!("{path}: invalid UTF-8 seed: {e}")))?;
            decode_seed_text(text.trim())?
        }
    } else if let Some(var) = seed_env {
        let val = env::var(var).unwrap_or_default();
        let trimmed = val.trim();
        if trimmed.is_empty() {
            return Err(Error::Check(format!(
                "environment variable {var:?} is empty or unset"
            )));
        }
        decode_seed_text(trimmed)?
    } else {
        return Ok(None);
    };
    let arr: [u8; 32] = raw.try_into().map_err(|v: Vec<u8>| {
        Error::Check(format!(
            "Ed25519 signing seed must be 32 bytes, got {}",
            v.len()
        ))
    })?;
    Ok(Some(arr))
}

fn runtime_entries(directory: &Path, target_os: &str, entry_binary: &str) -> Result<Vec<TarEntry>> {
    let root_dir = fs::canonicalize(directory)
        .map_err(|e| Error::Check(format!("{}: {e}", directory.display())))?;
    if !root_dir.is_dir() {
        return Err(Error::Check(format!("not a directory: {}", root_dir.display())));
    }
    let library = match target_os {
        "windows" => "libcef.dll",
        "linux" => "libcef.so",
        _ => return Err(Error::Check(format!("CEF runtime packaging is unsupported for {target_os}"))),
    };
    let binaries = [root_dir.clone(), root_dir.join("Release"), root_dir.join("Debug")]
        .into_iter()
        .find(|f| f.join(library).is_file())
        .ok_or_else(|| Error::Check(format!("{library} not found under {}", root_dir.display())))?;
    let norm_entry = normalize_rel_path(entry_binary)?;
    let destination = norm_entry.rsplit_once('/').map_or("", |(p, _)| p);
    let mut resources = root_dir.join("Resources");
    if binaries == root_dir
        && root_dir.file_name().is_some_and(|n| n == "Release" || n == "Debug")
        && !resources.exists()
        && let Some(parent) = root_dir.parent()
    {
        resources = parent.join("Resources");
    }
    let mut folders = vec![binaries.clone()];
    if root_dir != binaries {
        folders.push(root_dir);
    }
    if resources.is_dir() {
        folders.push(resources);
    }
    let mut required: BTreeSet<&str> = [
        library, "icudtl.dat", "v8_context_snapshot.bin", "resources.pak",
        "chrome_100_percent.pak", "chrome_200_percent.pak", "locales/en-US.pak",
        "locales/zh-CN.pak", "vk_swiftshader_icd.json",
    ].into_iter().collect();
    let optional: BTreeSet<&str> = if target_os == "windows" {
        required.extend(["chrome_elf.dll", "libEGL.dll", "libGLESv2.dll", "vk_swiftshader.dll", "d3dcompiler_47.dll"]);
        ["vulkan-1.dll", "dxcompiler.dll", "dxil.dll"].into_iter().collect()
    } else {
        required.extend(["libEGL.so", "libGLESv2.so", "libvk_swiftshader.so"]);
        ["libvulkan.so.1", "chrome-sandbox"].into_iter().collect()
    };
    let mut all_names: BTreeSet<&str> = required.iter().copied().chain(optional.iter().copied()).collect();
    let mut entries = vec![];
    let mut missing = vec![];
    for name in std::mem::take(&mut all_names) {
        let mut found = false;
        for folder in &folders {
            let src = join_rel(folder, name);
            if !src.is_file() {
                continue;
            }
            let meta = fs::symlink_metadata(&src)?;
            let canon_src = fs::canonicalize(&src)?;
            let expected = join_rel(&fs::canonicalize(folder)?, name);
            if meta.file_type().is_symlink() || canon_src != expected || meta.len() == 0 {
                return Err(Error::Check(format!("empty or redirected CEF asset: {}", src.display())));
            }
            let mode = if name == "chrome-sandbox" { 0o755 } else { 0o644 };
            let arcname = if destination.is_empty() {
                name.to_owned()
            } else {
                format!("{destination}/{name}")
            };
            entries.push(TarEntry { arcname, data: fs::read(&src)?, mode });
            found = true;
            break;
        }
        if !found && required.contains(name) {
            missing.push(name);
        }
    }
    if !missing.is_empty() {
        return Err(Error::Check(format!("missing required CEF runtime files: {}", missing.join(", "))));
    }
    Ok(entries)
}

fn sign_ed25519(manifest_bytes: &[u8], seed: &[u8; 32]) -> ([u8; 64], [u8; 32]) {
    let key = SigningKey::from_bytes(seed);
    let sig = key.sign(manifest_bytes).to_bytes();
    let pubkey = key.verifying_key().to_bytes();
    (sig, pubkey)
}

fn render_manifest(
    template_path: &Path,
    replacements: &[(&str, &str)],
    archive_size_bytes: u64,
    download_urls: &[String],
    runtime_mode: &str,
) -> Result<Vec<u8>> {
    let mut raw = fs::read_to_string(template_path)
        .map_err(|e| Error::Check(format!("{}: {e}", template_path.display())))?;
    for (k, v) in replacements {
        raw = raw.replace(&format!("${{{k}}}"), v);
    }
    let mut manifest: Value = serde_json::from_str(&raw)?;
    let obj = manifest
        .as_object_mut()
        .ok_or_else(|| Error::Check("manifest template must be a JSON object".into()))?;
    obj.insert("archive_size_bytes".into(), json!(archive_size_bytes));
    obj.insert("runtime_mode".into(), json!(runtime_mode));
    if !download_urls.is_empty() {
        obj.insert("download_urls".into(), json!(download_urls));
        obj.insert("downloadUrl".into(), json!(download_urls[0]));
    }
    Ok(format!("{}\n", serde_json::to_string_pretty(&manifest)?).into_bytes())
}

fn archived_runtime_mode(path: &Path, target_os: &str, entry: &str) -> Result<String> {
    let decoder = zstd::Decoder::new(fs::File::open(path)?)?;
    let mut archive = tar::Archive::new(decoder);
    let binary = PathBuf::from(normalize_rel_path(entry)?);
    let library = binary.with_file_name(match target_os {
        "windows" => "libcef.dll",
        "linux" => "libcef.so",
        _ => "Chromium Embedded Framework",
    });
    let mut found_binary = false;
    let mut found_runtime = false;
    for item in archive.entries()? {
        let item = item?;
        if !item.header().entry_type().is_file() {
            continue;
        }
        let name = item.path()?;
        found_binary |= name == binary;
        found_runtime |= name == library;
    }
    if !found_binary {
        return Err(Error::Check(format!("missing sidecar in archive: {entry}")));
    }
    Ok(if found_runtime { "full-cef-sdk" } else { "standalone-sidecar" }.into())
}

pub(super) fn package(args: &PackageArgs) -> Result<Value> {
    let binary = args
        .binary
        .clone()
        .unwrap_or_else(|| default_binary_path(&args.target_os));
    let entry_binary = args.entry_binary.clone().unwrap_or_else(|| {
        if args.target_os == "windows" {
            "bin/coop-cef-sidecar.exe".into()
        } else {
            "bin/coop-cef-sidecar".into()
        }
    });
    let archive_name = if args.target_os == "windows" && matches!(args.arch.as_str(), "x86_64" | "x64") {
        "embedded-browser-win-x64.tar.zst".to_owned()
    } else {
        format!("embedded-browser-cef-{}-{}.tar.zst", args.target_os, args.arch)
    };
    let archive_path = args.out_dir.join(&archive_name);
    let seed = load_signing_seed(
        args.signing_seed_hex.as_deref(),
        args.signing_seed_file.as_deref(),
        args.signing_seed_env.as_deref(),
    )?;
    let (sha256_hex, size_bytes, runtime_mode) = if args.reuse_existing_archive {
        if !archive_path.is_file() {
            return Err(Error::Check(format!("existing archive not found: {}", archive_path.display())));
        }
        let (sha, size) = sha256_file(&archive_path)?;
        let mode = match &args.runtime_mode {
            Some(mode) => mode.clone(),
            None => archived_runtime_mode(&archive_path, &args.target_os, &entry_binary)?,
        };
        (sha, size, mode)
    } else {
        if !binary.is_file() {
            return Err(Error::Check(format!("compiled sidecar binary not found: {}", binary.display())));
        }
        let runtime = match &args.cef_runtime_dir {
            Some(dir) => runtime_entries(dir, &args.target_os, &entry_binary)?,
            None => vec![],
        };
        let has_runtime = !runtime.is_empty();
        let mut entries = vec![TarEntry {
            arcname: normalize_rel_path(&entry_binary)?,
            data: fs::read(&binary)?,
            mode: 0o755,
        }];
        for (src, rel) in &args.extra_files {
            if !src.is_file() {
                return Err(Error::Check(format!("extra file not found: {}", src.display())));
            }
            entries.push(TarEntry {
                arcname: normalize_rel_path(rel)?,
                data: fs::read(src)?,
                mode: 0o644,
            });
        }
        entries.extend(runtime);
        let (sha, size) = write_tar_zst(&entries, &archive_path, args.zstd_level)?;
        let mode = args.runtime_mode.clone().unwrap_or_else(|| {
            if has_runtime { "full-cef-sdk".into() } else { "standalone-sidecar".into() }
        });
        (sha, size, mode)
    };
    let release_base_url = match (&args.release_base_url, &args.mirror_host) {
        (Some(url), _) => url.trim_end_matches('/').to_owned(),
        (None, Some(host)) => format!("https://{host}/embedded-browser-cef/{}/{}", args.target_os, args.arch),
        (None, None) => format!("https://github.com/Willen131/Co-op-Code-PRO/releases/download/v{}", args.version),
    };
    let size_str = size_bytes.to_string();
    let norm_entry = normalize_rel_path(&entry_binary)?;
    let mirror = args.mirror_host.as_deref().unwrap_or("github.com");
    let manifest_bytes = render_manifest(
        &args.template,
        &[
            ("version", &args.version), ("archive_name", &archive_name), ("os", &args.target_os),
            ("arch", &args.arch), ("sha256", &sha256_hex), ("archive_size_bytes", &size_str),
            ("entry_binary", &norm_entry), ("min_host_version", &args.min_host_version),
            ("releaseBaseUrl", &release_base_url), ("mirrorHost", mirror),
        ],
        size_bytes,
        &args.download_urls,
        &runtime_mode,
    )?;
    fs::create_dir_all(&args.out_dir)?;
    let manifest_path = args.out_dir.join("manifest.json");
    fs::write(&manifest_path, &manifest_bytes)?;
    let sig_file = args.out_dir.join("manifest.json.sig");
    if sig_file.exists() {
        fs::remove_file(&sig_file)?;
    }
    let (sig_path, pubkey_hex) = if let Some(seed_bytes) = seed {
        let (raw_sig, raw_pub) = sign_ed25519(&manifest_bytes, &seed_bytes);
        let payload = if args.sig_format == "raw" {
            raw_sig.to_vec()
        } else {
            format!("{}\n", BASE64.encode(raw_sig)).into_bytes()
        };
        fs::write(&sig_file, payload)?;
        (Some(sig_file.to_string_lossy().into_owned()), Some(hex_encode(&raw_pub)))
    } else {
        (None, None)
    };
    Ok(json!({
        "archive_path": archive_path.to_string_lossy(),
        "archive_filename": archive_name,
        "manifest_path": manifest_path.to_string_lossy(),
        "signature_path": sig_path,
        "archive_sha256": sha256_hex,
        "archive_size_bytes": size_bytes,
        "public_key_hex": pubkey_hex,
    }))
}

pub(super) fn run(raw_args: &[String]) -> Result<()> {
    let Some(args) = parse_args(raw_args)? else { return Ok(()); };
    let summary = package(&args)?;
    if args.json_output {
        println!("{}", serde_json::to_string_pretty(&summary)?);
    } else {
        println!(
            "Packaged {} ({} bytes, sha256={})",
            summary["archive_path"].as_str().unwrap_or_default(),
            summary["archive_size_bytes"].as_u64().unwrap_or_default(),
            summary["archive_sha256"].as_str().unwrap_or_default(),
        );
        if let Some(sig) = summary["signature_path"].as_str() {
            println!("Signed {sig} (pubkey={})", summary["public_key_hex"].as_str().unwrap_or_default());
        }
    }
    Ok(())
}
