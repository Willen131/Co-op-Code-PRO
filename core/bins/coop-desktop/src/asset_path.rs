//! URL normalization, forbidden path components and MIME lookup for packaged assets.
use super::TrayWindowError;

/// Decodes `%XX` escapes once, rejecting malformed escapes, NUL bytes, and invalid UTF-8.
pub fn percent_decode_strict(input: &str) -> Result<String, TrayWindowError> {
    let raw = input.as_bytes();
    let mut out = Vec::with_capacity(raw.len());
    let mut idx = 0;
    while idx < raw.len() {
        if raw[idx] == b'%' {
            if idx + 2 >= raw.len() {
                return Err(TrayWindowError::AssetNotFound {
                    path: input.to_owned(),
                });
            }
            let hi = hex_val(raw[idx + 1]).ok_or_else(|| TrayWindowError::AssetNotFound {
                path: input.to_owned(),
            })?;
            let lo = hex_val(raw[idx + 2]).ok_or_else(|| TrayWindowError::AssetNotFound {
                path: input.to_owned(),
            })?;
            let byte = (hi << 4) | lo;
            if byte == 0 {
                return Err(TrayWindowError::AssetNotFound {
                    path: input.to_owned(),
                });
            }
            out.push(byte);
            idx += 3;
        } else {
            if raw[idx] == 0 {
                return Err(TrayWindowError::AssetNotFound {
                    path: input.to_owned(),
                });
            }
            out.push(raw[idx]);
            idx += 1;
        }
    }
    String::from_utf8(out).map_err(|_| TrayWindowError::AssetNotFound {
        path: input.to_owned(),
    })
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
        return Err(TrayWindowError::AssetNotFound {
            path: raw.to_owned(),
        });
    }
    let decoded = percent_decode_strict(without_query)?;
    if decoded.contains('\\') || decoded.contains('\0') {
        return Err(TrayWindowError::AssetNotFound {
            path: raw.to_owned(),
        });
    }
    let mut parts = Vec::new();
    for segment in decoded.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." || is_windows_drive_or_device(segment) {
            return Err(TrayWindowError::AssetNotFound {
                path: raw.to_owned(),
            });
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
    last.rsplit_once('.')
        .is_some_and(|(_, ext)| !ext.is_empty())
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
