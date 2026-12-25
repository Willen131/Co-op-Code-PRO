//! Native release staging payload blacklist auditor and SHA256SUMS generator/verifier.
use crate::{
    Error, Result,
    tar_zst::{normalize_rel_path, sha256_file},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

const FORBIDDEN_NAMES: &[&str] = &[
    "playwright",
    "playwright-core",
    "preview-runtime",
    "embedded-browser-cef",
    "node.exe",
    "node.dll",
    "libnode.dll",
    "libcef.dll",
    "libcef.so",
    "coop-cef-sidecar.exe",
    "coop-cef-sidecar",
    "electron.exe",
    "chrome.exe",
    "chrome-headless-shell.exe",
    "msedge.exe",
    "chrome.dll",
    "chromium.exe",
    "app.asar",
    "server.asar",
    "elevate.exe",
];

const FORBIDDEN_EXTS: &[&str] = &["pdb", "dmp", "mdmp"];

pub(super) struct StagingOptions {
    pub(super) dir: PathBuf,
    pub(super) sums_path: Option<PathBuf>,
    pub(super) write_sums: bool,
    pub(super) verify_sums: bool,
    pub(super) json_output: bool,
}

fn is_reparse_point(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        false
    }
}

fn ensure_not_link(path: &Path, label: &str) -> Result<fs::Metadata> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| Error::Check(format!("{label} ({}): {e}", path.display())))?;
    if meta.file_type().is_symlink() || is_reparse_point(&meta) {
        return Err(Error::Check(format!(
            "forbidden symlink or junction in staging payload: {label}"
        )));
    }
    Ok(meta)
}

fn check_forbidden_entry(rel: &str, name: &str, is_file: bool) -> Result<()> {
    let lower = name.to_ascii_lowercase();
    if FORBIDDEN_NAMES.contains(&lower.as_str()) {
        return Err(Error::Check(format!(
            "forbidden runtime artifact in staging payload: {rel}"
        )));
    }
    if is_file
        && let Some(ext) = Path::new(name).extension().and_then(|e| e.to_str())
        && FORBIDDEN_EXTS.contains(&ext.to_ascii_lowercase().as_str())
    {
        return Err(Error::Check(format!(
            "forbidden debug/dump artifact in staging payload: {rel}"
        )));
    }
    Ok(())
}

fn scan_dir(
    root_dir: &Path,
    cur_dir: &Path,
    sums_rel: Option<&str>,
    seen_lower: &mut BTreeSet<String>,
    entries: &mut BTreeMap<String, (String, u64)>,
) -> Result<()> {
    let mut children: Vec<PathBuf> = fs::read_dir(cur_dir)?
        .collect::<std::io::Result<Vec<_>>>()?
        .into_iter()
        .map(|e| e.path())
        .collect();
    children.sort();
    for path in children {
        let rel_path = path
            .strip_prefix(root_dir)
            .map_err(|e| Error::Check(format!("path prefix error: {e}")))?;
        let rel = normalize_rel_path(&rel_path.to_string_lossy())?;
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| Error::Check(format!("non-UTF-8 entry name in staging: {rel}")))?;
        let meta = ensure_not_link(&path, &rel)?;
        let ft = meta.file_type();
        check_forbidden_entry(&rel, name, ft.is_file())?;
        if ft.is_dir() {
            scan_dir(root_dir, &path, sums_rel, seen_lower, entries)?;
        } else if ft.is_file() {
            if sums_rel.is_some_and(|s| s.eq_ignore_ascii_case(&rel)) {
                continue;
            }
            if !seen_lower.insert(rel.to_ascii_lowercase()) {
                return Err(Error::Check(format!(
                    "case-colliding duplicate staging path: {rel}"
                )));
            }
            let (digest, size) = sha256_file(&path)?;
            entries.insert(rel, (digest, size));
        } else {
            return Err(Error::Check(format!(
                "unsupported non-regular filesystem entry in staging: {rel}"
            )));
        }
    }
    Ok(())
}

fn write_sums(sums_path: &Path, entries: &BTreeMap<String, (String, u64)>) -> Result<()> {
    if sums_path.symlink_metadata().is_ok() {
        let meta = ensure_not_link(sums_path, "SHA256SUMS")?;
        if !meta.is_file() {
            return Err(Error::Check(format!(
                "SHA256SUMS target is not a regular file: {}",
                sums_path.display()
            )));
        }
    }
    let mut out = String::new();
    for (rel, (digest, _)) in entries {
        out.push_str(digest);
        out.push_str("  ");
        out.push_str(rel);
        out.push('\n');
    }
    if let Some(parent) = sums_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    fs::write(sums_path, out.as_bytes())?;
    Ok(())
}

fn verify_sums(sums_path: &Path, entries: &BTreeMap<String, (String, u64)>) -> Result<usize> {
    let meta = ensure_not_link(sums_path, "SHA256SUMS")?;
    if !meta.is_file() {
        return Err(Error::Check(format!(
            "SHA256SUMS is not a regular file: {}",
            sums_path.display()
        )));
    }
    let raw = fs::read_to_string(sums_path)?;
    let mut listed = BTreeSet::new();
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim_end_matches('\r');
        if trimmed.is_empty() {
            continue;
        }
        let (digest, rel_raw) = trimmed.split_once("  ").ok_or_else(|| {
            Error::Check(format!("SHA256SUMS:{}: expected '<sha256>  <path>'", idx + 1))
        })?;
        if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::Check(format!(
                "SHA256SUMS:{}: invalid 64-hex SHA-256 digest",
                idx + 1
            )));
        }
        let rel = normalize_rel_path(rel_raw)?;
        if !listed.insert(rel.clone()) {
            return Err(Error::Check(format!("SHA256SUMS:{}: duplicate entry {rel}", idx + 1)));
        }
        let Some((actual, _)) = entries.get(&rel) else {
            return Err(Error::Check(format!("SHA256SUMS lists missing file: {rel}")));
        };
        if !actual.eq_ignore_ascii_case(digest) {
            return Err(Error::Check(format!(
                "SHA256SUMS mismatch for {rel}: expected {digest}, got {actual}"
            )));
        }
    }
    for rel in entries.keys() {
        if !listed.contains(rel) {
            return Err(Error::Check(format!("unlisted file missing from SHA256SUMS: {rel}")));
        }
    }
    Ok(listed.len())
}

pub(super) fn check_staging(opts: &StagingOptions) -> Result<Value> {
    let root_meta = ensure_not_link(&opts.dir, &opts.dir.to_string_lossy())?;
    if !root_meta.is_dir() {
        return Err(Error::Check(format!("staging path is not a directory: {}", opts.dir.display())));
    }
    let sums_path = opts
        .sums_path
        .clone()
        .unwrap_or_else(|| opts.dir.join("SHA256SUMS.txt"));
    let sums_rel = sums_path
        .strip_prefix(&opts.dir)
        .ok()
        .and_then(|p| normalize_rel_path(&p.to_string_lossy()).ok());
    let mut seen_lower = BTreeSet::new();
    let mut entries = BTreeMap::new();
    scan_dir(&opts.dir, &opts.dir, sums_rel.as_deref(), &mut seen_lower, &mut entries)?;
    if entries.is_empty() {
        return Err(Error::Check(format!("staging directory contains no payload files: {}", opts.dir.display())));
    }
    let mut sums_status = "not-present";
    if opts.write_sums {
        write_sums(&sums_path, &entries)?;
        sums_status = "written";
    }
    if opts.verify_sums || (!opts.write_sums && sums_path.symlink_metadata().is_ok()) {
        let _ = verify_sums(&sums_path, &entries)?;
        sums_status = if opts.write_sums { "written+verified" } else { "verified" };
    }
    let total_bytes: u64 = entries.values().map(|(_, sz)| *sz).sum();
    let file_entries: Vec<Value> = entries
        .iter()
        .map(|(rel, (sha, sz))| json!({ "path": rel, "sha256": sha, "size_bytes": sz }))
        .collect();
    Ok(json!({
        "dir": opts.dir.to_string_lossy(),
        "file_count": entries.len(),
        "total_bytes": total_bytes,
        "sums_file": sums_path.to_string_lossy(),
        "sums_status": sums_status,
        "entries": file_entries,
    }))
}

pub(super) fn run(args: &[String]) -> Result<()> {
    let mut opts = StagingOptions {
        dir: PathBuf::new(),
        sums_path: None,
        write_sums: false,
        verify_sums: false,
        json_output: false,
    };
    let mut has_dir = false;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = match args[i].split_once('=') {
            Some((f, v)) => (f, Some(v)),
            None => (args[i].as_str(), None),
        };
        let next_val = |idx: &mut usize| -> Result<String> {
            if let Some(v) = inline {
                return Ok(v.to_owned());
            }
            *idx += 1;
            args.get(*idx)
                .cloned()
                .ok_or_else(|| Error::Check(format!("missing value for {flag}")))
        };
        match flag {
            "--dir" => { opts.dir = PathBuf::from(next_val(&mut i)?); has_dir = true; }
            "--sums" => opts.sums_path = Some(PathBuf::from(next_val(&mut i)?)),
            "--write-sums" => opts.write_sums = true,
            "--verify-sums" => opts.verify_sums = true,
            "--json" => opts.json_output = true,
            "--help" | "-h" => {
                println!("usage: cargo xtask release check-staging <dir> [--write-sums] [--verify-sums] [--sums <path>] [--json]");
                return Ok(());
            }
            other if !other.starts_with('-') && !has_dir => {
                opts.dir = PathBuf::from(other);
                has_dir = true;
            }
            other => return Err(Error::Check(format!("unknown release check-staging flag: {other}"))),
        }
        i += 1;
    }
    if !has_dir {
        return Err(Error::Check("missing required staging directory argument".into()));
    }
    let report = check_staging(&opts)?;
    if opts.json_output {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "release check-staging: PASS {} ({} files, {} bytes, sums={})",
            opts.dir.display(),
            report["file_count"],
            report["total_bytes"],
            report["sums_status"].as_str().unwrap_or_default(),
        );
    }
    Ok(())
}
