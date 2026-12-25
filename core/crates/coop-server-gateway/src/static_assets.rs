//! @layer L3
//! @purpose Static asset serving with exact MIME mapping, RFC 9110 byte-range (`206`/`416`), traversal defense, and strict `404` vs SPA fallback
//! @invariants Zero unwrap/expect/todo/dbg; rejects percent-encoded traversal, NUL, backslash, `..`, and Windows drive/device prefixes; never serves `index.html` for missing static extensions or `/assets/` paths
//! @public-surface StaticAssetsState, ByteRange, RangeOutcome, normalize_asset_path, has_static_asset_extension, infer_mime_type, parse_range_header, assets_handler, spa_fallback_handler

use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use axum::body::{Body, Bytes};
use axum::extract::{Path as AxumPath, State};
use axum::http::header::{
    ACCEPT_RANGES, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_SECURITY_POLICY,
    CONTENT_TYPE, RANGE, REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Json;
use parking_lot::Mutex;
use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};

#[path = "static_assets_cache.rs"]
mod static_assets_cache;
use static_assets_cache::{ASSET_CACHE_MAX_FILE_BYTES, AssetCache};

const API_ASSETS_CSP: &str = "sandbox allow-scripts allow-forms allow-popups allow-downloads";

/// Normalized path validation errors mapped to `400 Bad Request`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssetPathError {
    InvalidEncoding,
    TraversalRejected,
}

/// Decodes `%XX` escapes once, rejects malformed escapes, NUL bytes, and invalid UTF-8.
pub fn percent_decode_strict(input: &str) -> Result<String, AssetPathError> {
    let raw = input.as_bytes();
    let mut out = Vec::with_capacity(raw.len());
    let mut idx = 0;
    while idx < raw.len() {
        if raw[idx] == b'%' {
            if idx + 2 >= raw.len() {
                return Err(AssetPathError::InvalidEncoding);
            }
            let hi = hex_val(raw[idx + 1]).ok_or(AssetPathError::InvalidEncoding)?;
            let lo = hex_val(raw[idx + 2]).ok_or(AssetPathError::InvalidEncoding)?;
            let byte = (hi << 4) | lo;
            if byte == 0 {
                return Err(AssetPathError::TraversalRejected);
            }
            out.push(byte);
            idx += 3;
        } else {
            if raw[idx] == 0 {
                return Err(AssetPathError::TraversalRejected);
            }
            out.push(raw[idx]);
            idx += 1;
        }
    }
    String::from_utf8(out).map_err(|_| AssetPathError::InvalidEncoding)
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
    let stem = segment.split('.').next().unwrap_or(segment).to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL"
            | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9"
            | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9"
    )
}

/// Strips query/fragment, percent-decodes, blocks traversal/drive/device paths, maps `/` -> `/index.html`.
pub fn normalize_asset_path(raw: &str) -> Result<String, AssetPathError> {
    let without_query = raw.split(['?', '#']).next().unwrap_or(raw);
    if without_query.contains('\\') || without_query.contains('\0') {
        return Err(AssetPathError::TraversalRejected);
    }
    let decoded = percent_decode_strict(without_query)?;
    if decoded.contains('\\') || decoded.contains('\0') {
        return Err(AssetPathError::TraversalRejected);
    }
    let mut parts = Vec::new();
    for segment in decoded.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." || is_windows_drive_or_device(segment) {
            return Err(AssetPathError::TraversalRejected);
        }
        parts.push(segment);
    }
    if parts.is_empty() {
        Ok(String::from("/index.html"))
    } else {
        Ok(format!("/{}", parts.join("/")))
    }
}

/// True when the last segment has an extension (e.g. `.js`, `.wasm`, `.map`) or path starts with `/assets/`.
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
    let Some((unit, spec)) = header_value.trim().split_once('=') else {
        return RangeOutcome::Full;
    };
    if !unit.trim().eq_ignore_ascii_case("bytes") || spec.contains(',') {
        return RangeOutcome::Full;
    }
    let Some((start_raw, end_raw)) = spec.trim().split_once('-') else {
        return RangeOutcome::Full;
    };
    let (start_s, end_s) = (start_raw.trim(), end_raw.trim());
    let total_u64 = u64::try_from(total_len).unwrap_or(u64::MAX);
    let is_digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());

    match (start_s.is_empty(), end_s.is_empty()) {
        (true, true) => RangeOutcome::Unsatisfiable,
        (true, false) if !is_digits(end_s) => RangeOutcome::Full,
        (true, false) => {
            let suffix = end_s.parse::<u64>().unwrap_or(u64::MAX);
            if suffix == 0 || total_len == 0 {
                return RangeOutcome::Unsatisfiable;
            }
            let n = usize::try_from(suffix).unwrap_or(usize::MAX);
            RangeOutcome::Partial(ByteRange { start: total_len.saturating_sub(n), end: total_len - 1 })
        }
        (false, true) if !is_digits(start_s) => RangeOutcome::Full,
        (false, true) => {
            let start = start_s.parse::<u64>().unwrap_or(u64::MAX);
            if total_len == 0 || start >= total_u64 {
                return RangeOutcome::Unsatisfiable;
            }
            usize::try_from(start)
                .map(|s| RangeOutcome::Partial(ByteRange { start: s, end: total_len - 1 }))
                .unwrap_or(RangeOutcome::Unsatisfiable)
        }
        (false, false) if !is_digits(start_s) || !is_digits(end_s) => RangeOutcome::Full,
        (false, false) => {
            let (start, end) = (start_s.parse::<u64>().unwrap_or(u64::MAX), end_s.parse::<u64>().unwrap_or(u64::MAX));
            if total_len == 0 || start > end || start >= total_u64 {
                return RangeOutcome::Unsatisfiable;
            }
            match (usize::try_from(start), usize::try_from(end.min(total_u64 - 1))) {
                (Ok(s), Ok(e)) => RangeOutcome::Partial(ByteRange { start: s, end: e }),
                _ => RangeOutcome::Unsatisfiable,
            }
        }
    }
}

/// Optional filesystem root for static web bundle and `/api/assets/*` serving.
#[derive(Debug, Default, Clone)]
pub struct StaticAssetsState {
    root_dir: Option<PathBuf>,
    canonical_root: Option<PathBuf>,
    cache: Arc<Mutex<AssetCache>>,
}

impl StaticAssetsState {
    pub fn new(root_dir: Option<PathBuf>) -> Self {
        let canonical_root = root_dir
            .as_deref()
            .and_then(|dir| std::fs::canonicalize(dir).ok());
        Self { root_dir, canonical_root, cache: Arc::new(Mutex::new(AssetCache::default())) }
    }

    pub fn root_dir(&self) -> Option<&Path> {
        self.root_dir.as_deref()
    }
}

fn apply_api_asset_security_headers(resp: &mut Response, include_no_store: bool) {
    resp.headers_mut().insert(
        CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(API_ASSETS_CSP),
    );
    resp.headers_mut()
        .insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    resp.headers_mut()
        .insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    if include_no_store {
        resp.headers_mut()
            .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
}

fn bad_request_response(reason: &'static str, api_security: bool) -> Response {
    let mut resp = (StatusCode::BAD_REQUEST, Json(json!({ "error": reason }))).into_response();
    if api_security {
        apply_api_asset_security_headers(&mut resp, true);
    }
    resp
}

fn not_found_response(asset_path: &str, api_security: bool) -> Response {
    let mut resp = (StatusCode::NOT_FOUND, Json(json!({ "asset": asset_path }))).into_response();
    if api_security {
        apply_api_asset_security_headers(&mut resp, true);
    } else {
        resp.headers_mut()
            .insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    }
    resp
}

fn build_response_headers(
    resp: &mut Response,
    mime_type: Option<&'static str>,
    content_range: Option<String>,
    content_length: String,
    cache_control: Option<&'static str>,
    api_security: bool,
) {
    if let Some(mime) = mime_type {
        resp.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static(mime));
    }
    if let Some(cr) = content_range && let Ok(val) = HeaderValue::from_str(&cr) {
        resp.headers_mut().insert(CONTENT_RANGE, val);
    }
    if let Ok(val) = HeaderValue::from_str(&content_length) {
        resp.headers_mut().insert(CONTENT_LENGTH, val);
    }
    resp.headers_mut().insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Some(cc) = cache_control {
        resp.headers_mut().insert(CACHE_CONTROL, HeaderValue::from_static(cc));
    }
    if api_security {
        apply_api_asset_security_headers(resp, false);
    } else {
        resp.headers_mut().insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    }
}

async fn resolve_safe_asset_meta(
    canonical_root: &Path,
    normalized: &str,
) -> Result<Option<(PathBuf, u64, u128)>, AssetPathError> {
    let mut candidate = canonical_root.to_path_buf();
    for seg in normalized.trim_start_matches('/').split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." || is_windows_drive_or_device(seg) {
            return Err(AssetPathError::TraversalRejected);
        }
        candidate.push(seg);
    }
    let Ok(canonical_target) = tokio::fs::canonicalize(&candidate).await else {
        return Ok(None);
    };
    if !canonical_target.starts_with(canonical_root) {
        return Err(AssetPathError::TraversalRejected);
    }
    let Ok(meta) = tokio::fs::metadata(&canonical_target).await else {
        return Ok(None);
    };
    if !meta.is_file() {
        return Ok(None);
    }
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Ok(Some((canonical_target, meta.len(), mtime_ns)))
}

async fn load_small_cached(
    cache: &Mutex<AssetCache>,
    path: &Path,
    size: u64,
    mtime_ns: u128,
) -> Option<Bytes> {
    if let Some(hit) = cache.lock().get(path, size, mtime_ns) {
        return Some(hit);
    }
    let data = Bytes::from(tokio::fs::read(path).await.ok()?);
    cache.lock().insert(path.to_path_buf(), size, mtime_ns, data.clone());
    Some(data)
}

async fn read_file_range_body(path: &Path, range: Option<ByteRange>) -> Option<Body> {
    let mut file = tokio::fs::File::open(path).await.ok()?;
    match range {
        None => Some(Body::new(reqwest::Body::from(file))),
        Some(r) => {
            let len = r.end.checked_sub(r.start)?.checked_add(1)?;
            file.seek(SeekFrom::Start(u64::try_from(r.start).ok()?)).await.ok()?;
            let range = file.take(u64::try_from(len).ok()?);
            Some(Body::from_stream(tokio_util::io::ReaderStream::with_capacity(range, 64 * 1024)))
        }
    }
}

async fn serve_safe_asset(
    assets: &StaticAssetsState,
    normalized: &str,
    range_header: Option<&str>,
    is_head: bool,
    cache_control: Option<&'static str>,
    api_security: bool,
) -> Result<Option<Response>, AssetPathError> {
    let Some(canonical_root) = assets.canonical_root.as_deref() else {
        return Ok(None);
    };
    let Some((target, total_u64, mtime_ns)) = resolve_safe_asset_meta(canonical_root, normalized).await? else {
        return Ok(None);
    };
    let total_len = usize::try_from(total_u64).unwrap_or(usize::MAX);
    let outcome = range_header
        .map(|v| parse_range_header(v, total_len))
        .unwrap_or(RangeOutcome::Full);
    if outcome == RangeOutcome::Unsatisfiable {
        let mut r = Response::new(Body::empty());
        *r.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
        build_response_headers(&mut r, None, Some(format!("bytes */{total_u64}")), String::from("0"), cache_control, api_security);
        return Ok(Some(r));
    }
    let mime = infer_mime_type(normalized);
    let (status, content_range, content_len, body) = match outcome {
        RangeOutcome::Partial(range) => {
            let len = range.end.saturating_sub(range.start).saturating_add(1);
            let cr = format!("bytes {}-{}/{total_u64}", range.start, range.end);
            let body = if is_head {
                Body::empty()
            } else if total_len <= ASSET_CACHE_MAX_FILE_BYTES {
                let Some(cached) = load_small_cached(&assets.cache, &target, total_u64, mtime_ns).await else { return Ok(None) };
                Body::from(cached.slice(range.start..=range.end))
            } else {
                let Some(b) = read_file_range_body(&target, Some(range)).await else { return Ok(None) };
                b
            };
            (StatusCode::PARTIAL_CONTENT, Some(cr), len.to_string(), body)
        }
        RangeOutcome::Full | RangeOutcome::Unsatisfiable => {
            let body = if is_head {
                Body::empty()
            } else if total_len <= ASSET_CACHE_MAX_FILE_BYTES {
                let Some(cached) = load_small_cached(&assets.cache, &target, total_u64, mtime_ns).await else { return Ok(None) };
                Body::from(cached)
            } else {
                let Some(b) = read_file_range_body(&target, None).await else { return Ok(None) };
                b
            };
            (StatusCode::OK, None, total_u64.to_string(), body)
        }
    };
    let mut r = Response::new(body);
    *r.status_mut() = status;
    build_response_headers(&mut r, Some(mime), content_range, content_len, cache_control, api_security);
    Ok(Some(r))
}

fn range_header_str(headers: &HeaderMap) -> Option<&str> {
    headers.get(RANGE).and_then(|v| v.to_str().ok())
}

/// Serves `/api/assets/{*path}` with strict sandboxing headers, MIME mapping, and RFC 9110 Range.
pub async fn assets_handler(
    State(assets): State<Arc<StaticAssetsState>>,
    method: Method,
    AxumPath(raw_path): AxumPath<String>,
    headers: HeaderMap,
) -> Response {
    let normalized = match normalize_asset_path(&raw_path) {
        Ok(p) => p,
        Err(_) => return bad_request_response("invalid asset path", true),
    };
    let is_head = method == Method::HEAD;
    match serve_safe_asset(&assets, &normalized, range_header_str(&headers), is_head, None, true).await {
        Ok(Some(resp)) => resp,
        Ok(None) => not_found_response(&raw_path, true),
        Err(_) => bad_request_response("invalid asset path", true),
    }
}

/// Serves static bundle files from `StaticAssetsState` with strict `404` on missing extensions and SPA `/index.html` fallback.
pub async fn spa_fallback_handler(
    State(assets): State<Arc<StaticAssetsState>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return not_found_response(uri.path(), false);
    }
    let raw_path = uri.path();
    let normalized = match normalize_asset_path(raw_path) {
        Ok(p) => p,
        Err(_) => return bad_request_response("invalid asset path", false),
    };
    if normalized.starts_with("/api/") || normalized == "/api" {
        return not_found_response(raw_path, false);
    }
    let is_head = method == Method::HEAD;
    let cache = if normalized == "/index.html" { Some("no-cache") } else { None };
    match serve_safe_asset(&assets, &normalized, range_header_str(&headers), is_head, cache, false).await {
        Ok(Some(resp)) => resp,
        Ok(None) => {
            if has_static_asset_extension(&normalized) || has_static_asset_extension(raw_path) {
                return not_found_response(raw_path, false);
            }
            match serve_safe_asset(&assets, "/index.html", None, is_head, Some("no-cache"), false).await {
                Ok(Some(resp)) => resp,
                _ => not_found_response(raw_path, false),
            }
        }
        Err(_) => bad_request_response("invalid asset path", false),
    }
}
