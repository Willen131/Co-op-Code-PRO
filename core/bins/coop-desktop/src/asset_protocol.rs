//! In-RAM `coop-code://app` asset store with exact `.wasm` MIME table, RFC 9110 byte-range (`206`/`416`), traversal defense, and strict `404` vs SPA fallback
//! Zero disk I/O during tray restore; rejects percent-encoded traversal, NUL, backslash, `..`, and Windows drive/device prefixes; never serves `index.html` for missing static extensions or `/assets/` paths

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use sha2::{Digest as _, Sha256};

use super::TrayWindowError;

#[path = "asset_path.rs"]
mod asset_path;
pub use asset_path::{
    has_static_asset_extension, infer_mime_type, normalize_asset_path, percent_decode_strict,
};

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
                Ok(s) => RangeOutcome::Partial(ByteRange {
                    start: s,
                    end: total_len - 1,
                }),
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
pub struct AssetResponse<B = Vec<u8>> {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: B,
}

impl<B: AsRef<[u8]>> AssetResponse<B> {
    fn new(status: u16, mime: &str, body: B, content_range: Option<String>) -> Self {
        let cache = if status >= 400 {
            "no-store"
        } else {
            "no-cache"
        };
        let mut headers = vec![
            ("Content-Type".to_owned(), mime.to_owned()),
            ("Content-Length".to_owned(), body.as_ref().len().to_string()),
            ("Cache-Control".to_owned(), cache.to_owned()),
            ("X-Content-Type-Options".to_owned(), "nosniff".to_owned()),
        ];
        if matches!(status, 200 | 206 | 416) {
            headers.push(("Accept-Ranges".to_owned(), "bytes".to_owned()));
        }
        if let Some(value) = content_range {
            headers.push(("Content-Range".to_owned(), value));
        }
        Self {
            status,
            headers,
            body,
        }
    }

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
        let etag = format!(
            "\"{:02x}{:02x}{:02x}{:02x}\"",
            digest[0], digest[1], digest[2], digest[3]
        );
        self.assets.insert(
            key.clone(),
            PreMappedAsset {
                path: key,
                mime_type,
                bytes: Arc::from(bytes),
                etag,
            },
        );
        Ok(())
    }

    /// Preload the web bundle without retaining source maps in memory.
    pub fn load_from_dir(root: &Path) -> Result<Self, TrayWindowError> {
        Self::load_from_dir_with_options(root, false)
    }

    pub fn load_from_dir_with_options(
        root: &Path,
        include_sourcemaps: bool,
    ) -> Result<Self, TrayWindowError> {
        let mut store = Self::default();
        collect_dir_assets(root, root, &mut store, include_sourcemaps)?;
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
        self.lookup(&key, request_path)
            .ok_or_else(|| TrayWindowError::AssetNotFound {
                path: request_path.to_owned(),
            })
    }

    fn lookup(&self, key: &str, request_path: &str) -> Option<&PreMappedAsset> {
        if let Some(asset) = self.assets.get(key) {
            return Some(asset);
        }
        let raw_clean = request_path
            .split(['?', '#'])
            .next()
            .unwrap_or(request_path);
        if has_static_asset_extension(key) || has_static_asset_extension(raw_clean) {
            return None;
        }
        self.assets.get("/index.html")
    }

    /// Serves a request with exact MIME, `Accept-Ranges: bytes`, RFC 9110 `206`/`416`, and strict `404`.
    pub fn serve_request(&self, request_path: &str, range_header: Option<&str>) -> AssetResponse {
        let response = self.borrow_response(request_path, range_header);
        AssetResponse {
            status: response.status,
            headers: response.headers,
            body: response.body.to_vec(),
        }
    }

    pub(crate) fn borrow_response(
        &self,
        request_path: &str,
        range_header: Option<&str>,
    ) -> AssetResponse<&[u8]> {
        let key = match normalize_asset_path(request_path) {
            Ok(k) => k,
            Err(_) => return empty_status(400),
        };
        let Some(asset) = self.lookup(&key, request_path) else {
            return empty_status(404);
        };
        let is_spa_fallback = asset.path != key;
        let total = asset.bytes.len();
        let outcome = if is_spa_fallback {
            RangeOutcome::Full
        } else {
            range_header
                .map(|v| parse_range_header(v, total))
                .unwrap_or(RangeOutcome::Full)
        };
        match outcome {
            RangeOutcome::Unsatisfiable => AssetResponse::new(
                416,
                "text/plain; charset=utf-8",
                &[][..],
                Some(format!("bytes */{total}")),
            ),
            RangeOutcome::Partial(ByteRange { start, end }) => AssetResponse::new(
                206,
                asset.mime_type,
                &asset.bytes[start..=end],
                Some(format!("bytes {start}-{end}/{total}")),
            ),
            RangeOutcome::Full => {
                AssetResponse::new(200, asset.mime_type, asset.bytes.as_ref(), None)
            }
        }
    }

    pub fn len(&self) -> usize {
        self.assets.len()
    }
    pub fn is_empty(&self) -> bool {
        self.assets.is_empty()
    }
}

fn empty_status(status: u16) -> AssetResponse<&'static [u8]> {
    AssetResponse::new(status, "text/plain; charset=utf-8", &[][..], None)
}

fn collect_dir_assets(
    root: &Path,
    current: &Path,
    store: &mut InRamAssetStore,
    include_sourcemaps: bool,
) -> Result<(), TrayWindowError> {
    let entries = fs::read_dir(current).map_err(|source| TrayWindowError::Io {
        op: "read assets dir",
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| TrayWindowError::Io {
            op: "walk assets dir",
            source,
        })?;
        let path = entry.path();
        let meta = entry.metadata().map_err(|source| TrayWindowError::Io {
            op: "stat asset",
            source,
        })?;
        if meta.is_dir() {
            collect_dir_assets(root, &path, store, include_sourcemaps)?;
        } else if meta.is_file() {
            if !include_sourcemaps
                && path
                    .as_os_str()
                    .as_encoded_bytes()
                    .last_chunk::<4>()
                    .is_some_and(|suffix| suffix.eq_ignore_ascii_case(b".map"))
            {
                continue;
            }
            let rel = path
                .strip_prefix(root)
                .map_err(|_| TrayWindowError::AssetNotFound {
                    path: path.display().to_string(),
                })?;
            let key = format!("/{}", rel.to_string_lossy().replace('\\', "/"));
            let bytes = fs::read(&path).map_err(|source| TrayWindowError::Io {
                op: "read asset",
                source,
            })?;
            store.insert(&key, bytes)?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "asset_protocol_tests.rs"]
mod tests;
