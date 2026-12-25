//! A published metadata file is the commit point for the PNG.
use super::*;
use base64::Engine;
use std::fs;
#[cfg(windows)]
use std::fs::OpenOptions;
use std::io::Read;
#[cfg(windows)]
use std::io::Write;
use std::path::PathBuf;

const LIMIT: usize = 10 * 1024 * 1024;
fn checked_dir(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() && !redirect(&m) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        _ => Err("Unsafe snapshot storage directory".into()),
    }
}
fn redirect(m: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        m.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        m.is_symlink()
    }
}
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
fn dir(home: &Path, create: bool) -> Result<PathBuf, String> {
    let mut path = home.to_owned();
    for part in ["userdata", "snap-shots"] {
        path.push(part);
        if !checked_dir(&path)? && create {
            fs::create_dir(&path).map_err(err)?;
        }
    }
    Ok(path)
}
fn path(root: &Path, id: &str, extension: &str) -> Result<PathBuf, String> {
    if id.is_empty() || id.len() > 64 || !id.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-') {
        return Err("Invalid snapshot id".into());
    }
    Ok(root.join(format!("{id}.{extension}")))
}
fn bytes(path: &Path, max: usize) -> Result<Vec<u8>, String> {
    let meta = fs::symlink_metadata(path).map_err(err)?;
    if !meta.is_file() || redirect(&meta) || meta.len() > max as u64 {
        return Err("Invalid snapshot file".into());
    }
    let mut data = Vec::new();
    fs::File::open(path)
        .map_err(err)?
        .take(max as u64 + 1)
        .read_to_end(&mut data)
        .map_err(err)?;
    if data.len() != meta.len() as usize {
        return Err("Snapshot changed during read".into());
    }
    Ok(data)
}
fn metadata(root: &Path, id: &str) -> Result<Value, String> {
    let item: Value =
        serde_json::from_slice(&bytes(&path(root, id, "json")?, 256 * 1024)?).map_err(err)?;
    let source = &item["source"];
    let meta = fs::symlink_metadata(path(root, id, "png")?).map_err(err)?;
    if item["id"] != id
        || item["mimeType"] != "image/png"
        || !item["name"].is_string()
        || source["kind"] != "snap-shot"
        || !source["capturedAt"].is_string()
        || !source["appName"].is_string()
        || !source["windowTitle"].is_string()
        || !meta.is_file()
        || redirect(&meta)
        || item["sizeBytes"] != meta.len()
        || meta.len() > LIMIT as u64
        || meta.len() < 24
    {
        return Err("Invalid snapshot metadata".into());
    }
    Ok(item)
}
pub(super) fn list(home: &Path) -> Result<Value, String> {
    let root = dir(home, false)?;
    if !checked_dir(&root)? {
        return Ok(json!([]));
    }
    let mut pending = Vec::new();
    for entry in fs::read_dir(&root).map_err(err)? {
        let entry = entry.map_err(err)?;
        if let Some(id) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.strip_suffix(".json"))
            && let Ok(row) = metadata(&root, id)
        {
            pending.push(row);
        }
    }
    pending.sort_by(|a, b| {
        a["source"]["capturedAt"]
            .as_str()
            .cmp(&b["source"]["capturedAt"].as_str())
    });
    Ok(Value::Array(pending))
}
fn dimensions(png: &[u8]) -> Result<(u32, u32), String> {
    if !png.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR") {
        return Err("Invalid PNG header".into());
    }
    let size = |start: usize| -> Result<u32, String> {
        Ok(u32::from_be_bytes(
            png.get(start..start + 4)
                .ok_or("Invalid PNG dimensions")?
                .try_into()
                .map_err(err)?,
        ))
    };
    let (w, h) = (size(16)?, size(20)?);
    if w == 0 || h == 0 || w > CAPTURE_MAX_WIDTH || h > CAPTURE_MAX_HEIGHT {
        return Err("Invalid PNG dimensions".into());
    }
    Ok((w, h))
}
pub(super) fn read(home: &Path, id: &str) -> Result<Value, String> {
    let root = dir(home, false)?;
    let mut item = metadata(&root, id)?;
    let png = bytes(&path(&root, id, "png")?, LIMIT)?;
    dimensions(&png)?;
    item["dataUrl"] = json!(format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(png)
    ));
    Ok(item)
}
pub(super) fn remove(home: &Path, id: &str) -> Result<Value, String> {
    let root = dir(home, false)?;
    for ext in ["json", "png"] {
        if let Err(e) = fs::remove_file(path(&root, id, ext)?)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(err(e));
        }
    }
    Ok(Value::Null)
}

#[cfg(windows)]
fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(err)?;
    f.write_all(bytes).and_then(|_| f.sync_all()).map_err(err)
}

#[cfg(windows)]
pub(super) fn save(
    home: &Path,
    id: &str,
    source: Value,
    png: &[u8],
    region: Option<CaptureRect>,
) -> Result<(), String> {
    let root = dir(home, true)?;
    let image = path(&root, id, "png")?;
    let meta = path(&root, id, "json")?;
    let image_temp = path(&root, id, "tmp.png")?;
    let meta_temp = path(&root, id, "json.tmp")?;
    if [&image, &meta, &image_temp, &meta_temp]
        .iter()
        .any(|p| fs::symlink_metadata(p).is_ok())
    {
        return Err("Duplicate capture id".into());
    }
    let result = (|| {
        let (w, h) = dimensions(png)?;
        let size = if let Some(rect) = region {
            if rect.x < 0
                || rect.y < 0
                || rect.width == 0
                || rect.height == 0
                || rect.width > w
                || rect.height > h
                || rect.x as u32 > w - rect.width
                || rect.y as u32 > h - rect.height
            {
                return Err("Invalid snapshot region".into());
            }
            windows::crop(png, rect, &image_temp)?;
            let data = bytes(&image_temp, LIMIT)?;
            if dimensions(&data)? != (rect.width, rect.height) {
                return Err("Snapshot crop size mismatch".into());
            }
            data.len()
        } else {
            if png.len() > LIMIT {
                return Err("Snapshot exceeds attachment limit".into());
            }
            write(&image_temp, png)?;
            png.len()
        };
        let date = source["capturedAt"]
            .as_str()
            .ok_or("Invalid capture time")?
            .replace(':', "-");
        let item = json!({"id":id,"mimeType":"image/png","name":format!("window-{date}.png"),"sizeBytes":size,"source":source});
        write(&meta_temp, &serde_json::to_vec(&item).map_err(err)?)?;
        fs::rename(&image_temp, &image).map_err(err)?;
        if let Err(e) = fs::rename(&meta_temp, &meta) {
            let _ = fs::remove_file(&image);
            return Err(err(e));
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(image_temp);
        let _ = fs::remove_file(meta_temp);
    }
    result
}
