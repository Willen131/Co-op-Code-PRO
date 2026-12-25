//! @layer L4
//! @purpose In-RAM `coop-code://app` asset store with exact `.wasm` MIME table, RFC 9110 byte-range (`206`/`416`), traversal defense, and strict `404` vs SPA fallback
//! @invariants Zero disk I/O during tray restore; zero unwrap/expect/todo/dbg; rejects percent-encoded traversal, NUL, backslash, `..`, and Windows drive/device prefixes; never serves `index.html` for missing static extensions or `/assets/` paths
//! @public-surface PreMappedAsset, InRamAssetStore, AssetResponse, ByteRange, RangeOutcome, normalize_asset_path, percent_decode_strict, has_static_asset_extension, infer_mime_type, parse_range_header

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use sha2::{Digest as _, Sha256};

use super::TrayWindowError;

/// Decodes `%XX` escapes once, rejecting malformed escapes, NUL bytes, and invalid UTF-8.
pub fn percent_decode_strict(input: &str) -> Result<String, TrayWindowError> {
    let raw = input.as_bytes();
    let mut out = Vec::with_capacity(raw.len());
    let mut idx = 0;
    while idx < raw.len() {
        if raw[idx] == b'%' {
            if idx + 2 >= raw.len() {
                return Err(TrayWindowError::AssetNotFound { path: input.to_owned() });
            }
            let hi = hex_val(raw[idx + 1])
                .ok_or_else(|| TrayWindowError::AssetNotFound { path: input.to_owned() })?;
            let lo = hex_val(raw[idx + 2])
                .ok_or_else(|| TrayWindowError::AssetNotFound { path: input.to_owned() })?;
            let byte = (hi << 4) | lo;
            if byte == 0 {
                return Err(TrayWindowError::AssetNotFound { path: input.to_owned() });
            }
            out.push(byte);
            idx += 3;
        } else {
            if raw[idx] == 0 {
                return Err(TrayWindowError::AssetNotFound { path: input.to_owned() });
            }
            out.push(raw[idx]);
            idx += 1;
        }
    }
    String::from_utf8(out).map_err(|_| TrayWindowError::AssetNotFound { path: input.to_owned() })
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn is_windows_drive_or_device(segment: &str) -> bool {
    let bytes = segment.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return true;
    }
    let stem = segment.split('.').next().unwrap_or(segment);
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Strips query/fragment, percent-decodes, rejects traversal/drive/device paths, maps `/` -> `/index.html`.
pub fn normalize_asset_path(raw: &str) -> Result<String, TrayWindowError> {
    let without_query = raw.split(['?', '#']).next().unwrap_or(raw);
    if without_query.contains('\\') || without_query.contains('\0') {
        return Err(TrayWindowError::AssetNotFound { path: raw.to_owned() });
    }
    let decoded = percent_decode_strict(without_query)?;
    if decoded.contains('\\') || decoded.contains('\0') {
        return Err(TrayWindowError::AssetNotFound { path: raw.to_owned() });
    }
    let mut parts = Vec::new();
    for segment in decoded.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." || is_windows_drive_or_device(segment) {
            return Err(TrayWindowError::AssetNotFound { path: raw.to_owned() });
        }
        parts.push(segment);
    }
    if parts.is_empty() {
        Ok(String::from("/index.html"))
    } else {
        Ok(format!("/{}", parts.join("/")))
    }
}

/// True when the last segment has an extension or the path starts with `/assets/`.
pub fn has_static_asset_extension(path: &str) -> bool {
    if path.starts_with("/assets/") || path == "/assets" {
        return true;
    }
    let last = path.rsplit('/').next().unwrap_or("");
    last.rsplit_once('.').is_some_and(|(_, ext)| !ext.is_empty())
}

/// Exact MIME mapping for static web/media/font/document assets (`.wasm` has no charset).
pub fn infer_mime_type(path: &str) -> &'static str {
    let last = path.rsplit('/').next().unwrap_or(path);
    let ext = last
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "wasm" => "application/wasm",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "html" | "htm" => "text/html; charset=utf-8",
        "json" | "map" | "webmanifest" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        "avif" => "image/avif",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "m4a" => "audio/mp4",
        "flac" => "audio/flac",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

/// Inclusive byte range `[start, end]` resolved against a concrete asset length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange {
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeOutcome {
    Full,
    Partial(ByteRange),
    Unsatisfiable,
}

/// Parses a single RFC 9110 `Range: bytes=<spec>` header value against `total_len`.
pub fn parse_range_header(header_value: &str, total_len: usize) -> RangeOutcome {
    let trimmed = header_value.trim();
    let Some((unit, spec)) = trimmed.split_once('=') else {
        return RangeOutcome::Full;
    };
    if !unit.trim().eq_ignore_ascii_case("bytes") {
        return RangeOutcome::Full;
    }
    let spec = spec.trim();
    if spec.contains(',') {
        return RangeOutcome::Full;
    }
    let Some((start_raw, end_raw)) = spec.split_once('-') else {
        return RangeOutcome::Full;
    };
    let start_s = start_raw.trim();
    let end_s = end_raw.trim();
    let total_u64 = u64::try_from(total_len).unwrap_or(u64::MAX);

    match (start_s.is_empty(), end_s.is_empty()) {
        (true, true) => RangeOutcome::Unsatisfiable,
        (true, false) => {
            if !end_s.bytes().all(|b| b.is_ascii_digit()) {
                return RangeOutcome::Full;
            }
            let suffix = end_s.parse::<u64>().unwrap_or(u64::MAX);
            if suffix == 0 || total_len == 0 {
                return RangeOutcome::Unsatisfiable;
            }
            let suffix_usize = usize::try_from(suffix).unwrap_or(usize::MAX);
            RangeOutcome::Partial(ByteRange {
                start: total_len.saturating_sub(suffix_usize),
                end: total_len - 1,
            })
        }
        (false, true) => {
            if !start_s.bytes().all(|b| b.is_ascii_digit()) {
                return RangeOutcome::Full;
            }
            let start = start_s.parse::<u64>().unwrap_or(u64::MAX);
            if total_len == 0 || start >= total_u64 {
                return RangeOutcome::Unsatisfiable;
            }
            match usize::try_from(start) {
                Ok(s) => RangeOutcome::Partial(ByteRange { start: s, end: total_len - 1 }),
                Err(_) => RangeOutcome::Unsatisfiable,
            }
        }
        (false, false) => {
            if !start_s.bytes().all(|b| b.is_ascii_digit())
                || !end_s.bytes().all(|b| b.is_ascii_digit())
            {
                return RangeOutcome::Full;
            }
            let start = start_s.parse::<u64>().unwrap_or(u64::MAX);
            let end = end_s.parse::<u64>().unwrap_or(u64::MAX);
            if total_len == 0 || start > end || start >= total_u64 {
                return RangeOutcome::Unsatisfiable;
            }
            let clamped_end = end.min(total_u64 - 1);
            match (usize::try_from(start), usize::try_from(clamped_end)) {
                (Ok(s), Ok(e)) => RangeOutcome::Partial(ByteRange { start: s, end: e }),
                _ => RangeOutcome::Unsatisfiable,
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct PreMappedAsset {
    pub path: String,
    pub mime_type: &'static str,
    pub bytes: Arc<[u8]>,
    pub etag: String,
}

/// Complete HTTP-style response emitted by `InRamAssetStore::serve_request`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl AssetResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// In-RAM `coop-code://app` asset map eliminating disk I/O during `<200ms` tray restore.
#[derive(Debug, Default, Clone)]
pub struct InRamAssetStore {
    assets: HashMap<String, PreMappedAsset>,
}

impl InRamAssetStore {
    pub fn insert(&mut self, path: &str, bytes: Vec<u8>) -> Result<(), TrayWindowError> {
        let key = normalize_asset_path(path)?;
        let mime_type = infer_mime_type(&key);
        let digest = Sha256::digest(&bytes);
        let etag = format!("\"{:02x}{:02x}{:02x}{:02x}\"", digest[0], digest[1], digest[2], digest[3]);
        self.assets.insert(
            key.clone(),
            PreMappedAsset { path: key, mime_type, bytes: Arc::from(bytes), etag },
        );
        Ok(())
    }

    pub fn load_from_dir(root: &Path) -> Result<Self, TrayWindowError> {
        let mut store = Self::default();
        collect_dir_assets(root, root, &mut store)?;
        Ok(store)
    }

    pub fn with_minimal_shell() -> Self {
        let mut store = Self::default();
        let _ = store.insert(
            "/index.html",
            b"<!doctype html><html><head><meta charset=\"utf-8\"></head><body><div id=\"root\"></div></body></html>".to_vec(),
        );
        store
    }

    pub fn resolve(&self, request_path: &str) -> Result<&PreMappedAsset, TrayWindowError> {
        let key = normalize_asset_path(request_path)?;
        if let Some(asset) = self.assets.get(&key) {
            return Ok(asset);
        }
        let raw_clean = request_path.split(['?', '#']).next().unwrap_or(request_path);
        if has_static_asset_extension(&key) || has_static_asset_extension(raw_clean) {
            return Err(TrayWindowError::AssetNotFound { path: request_path.to_owned() });
        }
        if let Some(index) = self.assets.get("/index.html") {
            return Ok(index);
        }
        Err(TrayWindowError::AssetNotFound { path: request_path.to_owned() })
    }

    /// Serves a request with exact MIME, `Accept-Ranges: bytes`, RFC 9110 `206`/`416`, and strict `404`.
    pub fn serve_request(&self, request_path: &str, range_header: Option<&str>) -> AssetResponse {
        let key = match normalize_asset_path(request_path) {
            Ok(k) => k,
            Err(_) => return empty_status(400),
        };
        let (asset, is_spa_fallback) = match self.assets.get(&key) {
            Some(a) => (a, false),
            None => {
                let raw_clean = request_path.split(['?', '#']).next().unwrap_or(request_path);
                if has_static_asset_extension(&key) || has_static_asset_extension(raw_clean) {
                    return empty_status(404);
                }
                match self.assets.get("/index.html") {
                    Some(idx) => (idx, true),
                    None => return empty_status(404),
                }
            }
        };
        let total = asset.bytes.len();
        let outcome = if is_spa_fallback {
            RangeOutcome::Full
        } else {
            range_header.map(|v| parse_range_header(v, total)).unwrap_or(RangeOutcome::Full)
        };
        match outcome {
            RangeOutcome::Unsatisfiable => AssetResponse {
                status: 416,
                headers: vec![
                    (String::from("Content-Range"), format!("bytes */{total}")),
                    (String::from("Content-Length"), String::from("0")),
                    (String::from("Accept-Ranges"), String::from("bytes")),
                ],
                body: Vec::new(),
            },
            RangeOutcome::Partial(range) => {
                let body = asset.bytes[range.start..=range.end].to_vec();
                AssetResponse {
                    status: 206,
                    headers: vec![
                        (String::from("Content-Type"), asset.mime_type.to_owned()),
                        (String::from("Accept-Ranges"), String::from("bytes")),
                        (String::from("Content-Range"), format!("bytes {}-{}/{total}", range.start, range.end)),
                        (String::from("Content-Length"), body.len().to_string()),
                    ],
                    body,
                }
            }
            RangeOutcome::Full => {
                let mut headers = vec![
                    (String::from("Content-Type"), asset.mime_type.to_owned()),
                    (String::from("Accept-Ranges"), String::from("bytes")),
                    (String::from("Content-Length"), total.to_string()),
                ];
                if is_spa_fallback || asset.path == "/index.html" {
                    headers.push((String::from("Cache-Control"), String::from("no-cache")));
                }
                AssetResponse { status: 200, headers, body: asset.bytes.to_vec() }
            }
        }
    }

    pub fn len(&self) -> usize { self.assets.len() }
    pub fn is_empty(&self) -> bool { self.assets.is_empty() }
}

fn empty_status(status: u16) -> AssetResponse {
    AssetResponse {
        status,
        headers: vec![(String::from("Content-Length"), String::from("0"))],
        body: Vec::new(),
    }
}

fn collect_dir_assets(
    root: &Path,
    current: &Path,
    store: &mut InRamAssetStore,
) -> Result<(), TrayWindowError> {
    let entries = fs::read_dir(current)
        .map_err(|source| TrayWindowError::Io { op: "read assets dir", source })?;
    for entry in entries {
        let entry = entry.map_err(|source| TrayWindowError::Io { op: "walk assets dir", source })?;
        let path = entry.path();
        let meta = entry.metadata().map_err(|source| TrayWindowError::Io { op: "stat asset", source })?;
        if meta.is_dir() {
            collect_dir_assets(root, &path, store)?;
        } else if meta.is_file() {
            let rel = path.strip_prefix(root).map_err(|_| TrayWindowError::AssetNotFound {
                path: path.display().to_string(),
            })?;
            let key = format!("/{}", rel.to_string_lossy().replace('\\', "/"));
            let bytes = fs::read(&path).map_err(|source| TrayWindowError::Io { op: "read asset", source })?;
            store.insert(&key, bytes)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_bytes(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    #[test]
    fn mime_table_matches_exact_spec() {
        assert_eq!(infer_mime_type("/engine.wasm"), "application/wasm");
        assert_eq!(infer_mime_type("/app.WASM"), "application/wasm");
        assert_eq!(infer_mime_type("/a.js"), "text/javascript; charset=utf-8");
        assert_eq!(infer_mime_type("/a.mjs"), "text/javascript; charset=utf-8");
        assert_eq!(infer_mime_type("/a.css"), "text/css; charset=utf-8");
        assert_eq!(infer_mime_type("/a.html"), "text/html; charset=utf-8");
        assert_eq!(infer_mime_type("/a.htm"), "text/html; charset=utf-8");
        assert_eq!(infer_mime_type("/a.json"), "application/json; charset=utf-8");
        assert_eq!(infer_mime_type("/a.js.map"), "application/json; charset=utf-8");
        assert_eq!(infer_mime_type("/a.webmanifest"), "application/json; charset=utf-8");
        assert_eq!(infer_mime_type("/a.svg"), "image/svg+xml");
        assert_eq!(infer_mime_type("/a.avif"), "image/avif");
        assert_eq!(infer_mime_type("/a.woff2"), "font/woff2");
        assert_eq!(infer_mime_type("/a.otf"), "font/otf");
        assert_eq!(infer_mime_type("/a.mp3"), "audio/mpeg");
        assert_eq!(infer_mime_type("/a.flac"), "audio/flac");
        assert_eq!(infer_mime_type("/a.mp4"), "video/mp4");
        assert_eq!(infer_mime_type("/a.mov"), "video/quicktime");
        assert_eq!(infer_mime_type("/a.pdf"), "application/pdf");
        assert_eq!(infer_mime_type("/a.bin"), "application/octet-stream");
    }

    #[test]
    fn range_206_and_416_for_video_audio_pdf() -> Result<(), TrayWindowError> {
        let mut store = InRamAssetStore::with_minimal_shell();
        let data = sample_bytes(512);
        for path in ["/clip.mp4", "/song.mp3", "/doc.pdf"] {
            store.insert(path, data.clone())?;
            let r1 = store.serve_request(path, Some("bytes=0-99"));
            assert_eq!(r1.status, 206);
            assert_eq!(r1.header("Accept-Ranges"), Some("bytes"));
            assert_eq!(r1.header("Content-Range"), Some("bytes 0-99/512"));
            assert_eq!(r1.header("Content-Length"), Some("100"));
            assert_eq!(r1.body, data[0..=99].to_vec());

            let r2 = store.serve_request(path, Some("bytes=100-"));
            assert_eq!(r2.status, 206);
            assert_eq!(r2.header("Content-Range"), Some("bytes 100-511/512"));
            assert_eq!(r2.body, data[100..].to_vec());

            let r3 = store.serve_request(path, Some("bytes=-64"));
            assert_eq!(r3.status, 206);
            assert_eq!(r3.header("Content-Range"), Some("bytes 448-511/512"));
            assert_eq!(r3.body, data[448..].to_vec());

            let r4 = store.serve_request(path, Some("bytes=9999-"));
            assert_eq!(r4.status, 416);
            assert_eq!(r4.header("Content-Range"), Some("bytes */512"));
            assert_eq!(r4.header("Content-Length"), Some("0"));
            assert!(r4.body.is_empty());

            let r5 = store.serve_request(path, Some("items=0-10"));
            assert_eq!(r5.status, 200);
            assert_eq!(r5.body, data);
        }
        let multi = store.serve_request("/clip.mp4", Some("bytes=0-1,3-4"));
        assert_eq!(multi.status, 200);
        assert_eq!(multi.body, data);
        Ok(())
    }

    #[test]
    fn strict_404_spa_fallback_and_traversal_defense() -> Result<(), TrayWindowError> {
        let mut store = InRamAssetStore::with_minimal_shell();
        store.insert("/module.wasm", b"\0asm\x01\0\0\0".to_vec())?;
        let wasm = store.serve_request("/module.wasm?v=1#frag", None);
        assert_eq!(wasm.status, 200);
        assert_eq!(wasm.header("Content-Type"), Some("application/wasm"));
        assert_eq!(wasm.header("Accept-Ranges"), Some("bytes"));

        for missing in ["/assets/app.js", "/foo.wasm", "/bar.css", "/baz.js.map"] {
            assert_eq!(store.serve_request(missing, None).status, 404);
            assert!(store.resolve(missing).is_err());
        }

        let spa = store.serve_request("/threads/42", None);
        assert_eq!(spa.status, 200);
        assert_eq!(spa.header("Content-Type"), Some("text/html; charset=utf-8"));
        assert_eq!(spa.header("Cache-Control"), Some("no-cache"));

        for bad in ["/%2e%2e/etc/passwd", "/assets/..%2fsecret.js", "/C:/Windows/cmd.exe", "/foo%00.js", "/a\\b.js"] {
            assert_eq!(store.serve_request(bad, None).status, 400);
            assert!(store.resolve(bad).is_err());
        }
        Ok(())
    }
}
