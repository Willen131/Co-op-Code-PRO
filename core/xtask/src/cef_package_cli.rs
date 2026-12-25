//! CLI argument definitions and parser for `cargo xtask cef package`.
use crate::{Error, Result, root};
use std::{env, path::PathBuf};

const DEFAULT_VERSION: &str = env!("CARGO_PKG_VERSION");

pub(super) struct PackageArgs {
    pub(super) binary: Option<PathBuf>,
    pub(super) cef_runtime_dir: Option<PathBuf>,
    pub(super) out_dir: PathBuf,
    pub(super) version: String,
    pub(super) min_host_version: String,
    pub(super) target_os: String,
    pub(super) arch: String,
    pub(super) entry_binary: Option<String>,
    pub(super) release_base_url: Option<String>,
    pub(super) mirror_host: Option<String>,
    pub(super) download_urls: Vec<String>,
    pub(super) reuse_existing_archive: bool,
    pub(super) runtime_mode: Option<String>,
    pub(super) template: PathBuf,
    pub(super) extra_files: Vec<(PathBuf, String)>,
    pub(super) signing_seed_hex: Option<String>,
    pub(super) signing_seed_file: Option<String>,
    pub(super) signing_seed_env: Option<String>,
    pub(super) sig_format: String,
    pub(super) zstd_level: i32,
    pub(super) json_output: bool,
}

fn detect_os() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    }
}

fn detect_arch() -> &'static str {
    match env::consts::ARCH {
        "x86_64" | "amd64" => "x86_64",
        "aarch64" | "arm64" => "aarch64",
        other => other,
    }
}

pub(super) fn parse_args(raw: &[String]) -> Result<Option<PackageArgs>> {
    let mut out_dir: Option<PathBuf> = None;
    let mut args = PackageArgs {
        binary: None,
        cef_runtime_dir: env::var("CEF_RUNTIME_DIR").ok().filter(|v| !v.is_empty()).map(PathBuf::from),
        out_dir: PathBuf::new(),
        version: DEFAULT_VERSION.into(),
        min_host_version: DEFAULT_VERSION.into(),
        target_os: detect_os().into(),
        arch: detect_arch().into(),
        entry_binary: None,
        release_base_url: None,
        mirror_host: None,
        download_urls: vec![],
        reuse_existing_archive: false,
        runtime_mode: None,
        template: root().join("extensions/embedded-browser-cef/manifest.template.json"),
        extra_files: vec![],
        signing_seed_hex: None,
        signing_seed_file: None,
        signing_seed_env: None,
        sig_format: "base64".into(),
        zstd_level: 3,
        json_output: false,
    };
    let mut i = 0;
    while i < raw.len() {
        let (flag, inline) = match raw[i].split_once('=') {
            Some((f, v)) => (f, Some(v)),
            None => (raw[i].as_str(), None),
        };
        let next = |idx: &mut usize| -> Result<String> {
            if let Some(v) = inline { return Ok(v.to_owned()); }
            *idx += 1;
            raw.get(*idx).cloned().ok_or_else(|| Error::Check(format!("missing value for {flag}")))
        };
        match flag {
            "--binary" => args.binary = Some(PathBuf::from(next(&mut i)?)),
            "--cef-runtime-dir" => args.cef_runtime_dir = Some(PathBuf::from(next(&mut i)?)),
            "--out-dir" => out_dir = Some(PathBuf::from(next(&mut i)?)),
            "--version" => args.version = next(&mut i)?,
            "--min-host-version" => args.min_host_version = next(&mut i)?,
            "--os" => args.target_os = next(&mut i)?,
            "--arch" => args.arch = next(&mut i)?,
            "--entry-binary" => args.entry_binary = Some(next(&mut i)?),
            "--release-base-url" => args.release_base_url = Some(next(&mut i)?),
            "--mirror-host" => args.mirror_host = Some(next(&mut i)?),
            "--download-url" => args.download_urls.push(next(&mut i)?),
            "--reuse-existing-archive" => args.reuse_existing_archive = true,
            "--runtime-mode" => {
                let m = next(&mut i)?;
                if !matches!(m.as_str(), "full-cef-sdk" | "standalone-sidecar") {
                    return Err(Error::Check(format!("invalid --runtime-mode: {m}")));
                }
                args.runtime_mode = Some(m);
            }
            "--template" => args.template = PathBuf::from(next(&mut i)?),
            "--extra-file" => {
                let spec = next(&mut i)?;
                let (src, rel) = spec.split_once('=').ok_or_else(|| {
                    Error::Check("expected SRC=REL_DEST for --extra-file".into())
                })?;
                args.extra_files.push((PathBuf::from(src), rel.to_owned()));
            }
            "--signing-seed-hex" => args.signing_seed_hex = Some(next(&mut i)?),
            "--signing-seed-file" => args.signing_seed_file = Some(next(&mut i)?),
            "--signing-seed-env" => args.signing_seed_env = Some(next(&mut i)?),
            "--sig-format" => {
                let fmt = next(&mut i)?;
                if !matches!(fmt.as_str(), "base64" | "raw") {
                    return Err(Error::Check(format!("invalid --sig-format: {fmt}")));
                }
                args.sig_format = fmt;
            }
            "--zstd-level" => {
                let v = next(&mut i)?;
                args.zstd_level = v.parse::<i32>().map_err(|e| Error::Check(format!("invalid --zstd-level {v:?}: {e}")))?;
            }
            "--json" => args.json_output = true,
            "--help" | "-h" => {
                println!("usage: cargo xtask cef package --out-dir <dir> [options]");
                return Ok(None);
            }
            other => return Err(Error::Check(format!("unknown cef package flag: {other}"))),
        }
        i += 1;
    }
    args.out_dir = out_dir.ok_or_else(|| Error::Check("missing required flag: --out-dir".into()))?;
    Ok(Some(args))
}
