use super::*;
use std::{
    fs,
    io::Write,
    time::{SystemTime, UNIX_EPOCH},
};

fn save(
    home: &Path,
    channel: &str,
    tab: &str,
    prefix: &str,
    ext: &str,
    mime: &str,
    bytes: &[u8],
) -> Reply {
    let failed = || error(channel, "Could not save browser artifact");
    let root = home.join("userdata").join("browser-artifacts");
    if !home.is_absolute() {
        return Err(failed());
    }
    let dir = home.join("userdata");
    for path in [&dir, &root] {
        fs::create_dir_all(path).map_err(|_| failed())?;
        if !fs::symlink_metadata(path).map_err(|_| failed())?.is_dir() {
            return Err(failed());
        }
    }
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| failed())?
        .as_millis();
    let created: String = rusqlite::Connection::open_in_memory()
        .and_then(|db| {
            db.query_row(
                "SELECT strftime('%Y-%m-%dT%H:%M:%fZ',?1/1000.0,'unixepoch')",
                [ms as i64],
                |row| row.get(0),
            )
        })
        .map_err(|_| failed())?;
    let id = format!("{prefix}-{ms:x}-{:08x}", rand::random::<u32>());
    let target = root.join(format!("{id}.{ext}"));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)
        .map_err(|_| failed())?;
    if file
        .write_all(bytes)
        .and_then(|_| file.sync_data())
        .is_err()
    {
        drop(file);
        let _ = fs::remove_file(&target);
        return Err(failed());
    }
    Ok(
        json!({"id":id,"tabId":tab,"path":target,"mimeType":mime,"sizeBytes":bytes.len(),"createdAt":created}),
    )
}

pub(super) fn recording(home: &Path, tab: &str, p: &Value) -> Reply {
    let channel = PREVIEW_RECORDING_SAVE_CHANNEL;
    let bad = || invalid(channel);
    let mime = p["mimeType"]
        .as_str()
        .filter(|s| s.len() <= 150 && !s.chars().any(char::is_control))
        .ok_or_else(bad)?;
    let data = p["data"]
        .as_str()
        .filter(|s| s.len() <= 150 * 1024 * 1024)
        .ok_or_else(bad)?;
    let bytes = STANDARD.decode(data).map_err(|_| bad())?;
    let ext = match mime.split(';').next().map(str::trim) {
        Some("video/webm") if bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) && bytes.len() >= 12 => {
            "webm"
        }
        Some("video/mp4") if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" => "mp4",
        _ => return Err(bad()),
    };
    save(home, channel, tab, "browser-recording", ext, mime, &bytes)
}

pub(super) fn screenshot(home: &Path, tab: &str, state: &Value, encoded: &Value) -> Reply {
    let channel = PREVIEW_CAPTURE_SCREENSHOT_CHANNEL;
    let bad = || error(channel, "No valid PNG screenshot");
    let bytes = STANDARD
        .decode(encoded.as_str().ok_or_else(bad)?)
        .map_err(|_| bad())?;
    if bytes.len() < 33 || !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err(bad());
    }
    let url = state["navStatus"]["url"]
        .as_str()
        .and_then(|s| reqwest::Url::parse(s).ok());
    let slug = url
        .as_ref()
        .and_then(reqwest::Url::host_str)
        .unwrap_or("site")
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let slug = slug.get(..40).unwrap_or(&slug).trim_end_matches('-');
    save(
        home,
        channel,
        tab,
        &format!("browser-screenshot-{slug}"),
        "png",
        "image/png",
        &bytes,
    )
}
