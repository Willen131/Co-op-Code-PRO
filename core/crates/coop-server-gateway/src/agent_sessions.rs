//! Bounded discovery and explicit local import of provider transcripts.

use crate::{GatewayError, auth_schema::format_unix_secs_rfc3339};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

mod discovery;
mod history;
pub(crate) use history::import;
#[cfg(test)]
use history::import_with;
mod roots;
#[cfg(test)]
mod tests;
mod tools;
#[cfg(test)]
mod transfer_tests;

type Environment<'a> = dyn Fn(&str) -> Option<OsString> + 'a;

pub fn scan(payload: &Value, home: &Path) -> Result<Value, GatewayError> {
    let profile = std::env::home_dir().ok_or_else(unavailable)?;
    scan_with(payload, home, &profile, &|key| std::env::var_os(key))
}

fn unavailable() -> GatewayError {
    GatewayError::ServiceUnavailable {
        reason: "Agent session metadata unavailable".into(),
    }
}

fn scan_with(
    payload: &Value,
    home: &Path,
    profile: &Path,
    env: &Environment<'_>,
) -> Result<Value, GatewayError> {
    let bad_input = || GatewayError::BadRequest {
        reason: "Expected only an optional toolsOnly boolean".into(),
    };
    let fields = payload.as_object().ok_or_else(bad_input)?;
    if fields.keys().any(|k| k != "toolsOnly") {
        return Err(bad_input());
    }
    if let Some(value) = fields.get("toolsOnly")
        && value.as_bool().ok_or_else(bad_input)?
    {
        return Ok(tools::inspect(profile, env));
    }

    let data = plain_disk_path(home).join("userdata");
    let roots = roots::configured(&data, profile, env)?;
    let mut scan = discovery::Scan::default();
    for (source, directories) in roots {
        scan.collect(
            source,
            &directories
                .into_iter()
                .map(|(_, path)| path)
                .collect::<Vec<_>>(),
            profile,
        )?;
    }
    let projects = imported_projects(&data)?;
    let mut candidates = Vec::new();
    for (key, entry) in scan.groups {
        let imported = projects.get(&key);
        let path = imported.map_or(entry.path.as_path(), |(_, path)| path.as_path());
        let title = path.file_name().unwrap_or(path.as_os_str());
        let mut item = json!({
            "path":path, "title":title.to_string_lossy(), "sources":entry.sources,
            "threadCount":entry.count, "lastActiveAt":timestamp(entry.latest),
            "alreadyImported":imported.is_some()
        });
        if let Some((id, _)) = imported {
            item["projectId"] = json!(id);
        } else {
            // Existing projects may have imported transcripts. File age alone cannot identify them.
            item["pendingCount"] = json!(entry.recent);
        }
        candidates.push(item);
    }
    candidates.sort_by(|a, b| {
        b["lastActiveAt"]
            .as_str()
            .cmp(&a["lastActiveAt"].as_str())
            .then_with(|| a["path"].as_str().cmp(&b["path"].as_str()))
    });
    let mut result = json!({"candidates":candidates,"scannedAt":timestamp(SystemTime::now())});
    if scan.truncated {
        result["truncated"] = json!(true);
    }
    Ok(result)
}

fn timestamp(time: SystemTime) -> String {
    let d = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let mut iso = format_unix_secs_rfc3339(d.as_secs() as i64);
    iso.pop();
    format!("{iso}.{:03}Z", d.subsec_millis())
}

pub(crate) fn plain_disk_path(path: &Path) -> &Path {
    #[cfg(windows)]
    if let Some(std::path::Component::Prefix(prefix)) = path.components().next()
        && matches!(prefix.kind(), std::path::Prefix::VerbatimDisk(_))
        && let Some(raw) = path.to_str().and_then(|s| s.strip_prefix(r"\\?\"))
    {
        return Path::new(raw);
    }
    path
}

pub(crate) fn path_key(path: &Path) -> String {
    let path: PathBuf = path.components().collect();
    let raw = path.to_string_lossy();
    if cfg!(windows) {
        raw.replace('/', "\\").to_lowercase()
    } else {
        raw.into_owned()
    }
}

fn local(path: &Path) -> bool {
    let Some(raw) = path.to_str() else {
        return false;
    };
    path.is_absolute()
        && raw.len() <= 4096
        && !raw.chars().any(char::is_control)
        && !raw
            .as_bytes()
            .iter()
            .take(2)
            .all(|c| matches!(c, b'/' | b'\\'))
        && path.components().take(129).count() <= 128
        && !raw.split(['\\', '/']).any(|c| c == "..")
        && (!cfg!(windows)
            || !raw
                .get(2..)
                .unwrap_or_default()
                .split(['\\', '/'])
                .any(|c| c.contains(':') || c.ends_with(['.', ' '])))
}

fn link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    metadata.is_symlink()
}

// Check ancestors in order so junctions cannot redirect discovery into another tree.
pub(crate) fn checked(path: &Path) -> io::Result<Option<fs::Metadata>> {
    if !local(path) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut current = PathBuf::new();
    let mut result = None;
    for component in path.components() {
        current.push(component);
        if !current.is_absolute() {
            continue;
        }
        match fs::symlink_metadata(&current) {
            Ok(m) if !link(&m) => result = Some(m),
            Ok(_) => return Err(io::ErrorKind::InvalidInput.into()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        }
    }
    Ok(result)
}

fn open_regular(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if link(&meta) || !meta.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(file)
}

pub(crate) fn bounded_text(path: &Path, limit: u64) -> io::Result<Option<String>> {
    use io::Read;
    let Some(meta) = checked(path)? else {
        return Ok(None);
    };
    if !meta.is_file() || meta.len() > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut text = String::new();
    open_regular(path)?
        .take(limit + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(Some(text))
}

fn imported_projects(data: &Path) -> Result<BTreeMap<String, (String, PathBuf)>, GatewayError> {
    let mut projects = BTreeMap::new();
    let path = data.join("statev2.sqlite");
    let Some(meta) = checked(&path).map_err(|_| unavailable())? else {
        return Ok(projects);
    };
    if !meta.is_file() {
        return Err(unavailable());
    }
    let read = || -> rusqlite::Result<_> {
        let db = rusqlite::Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let mut stmt = db.prepare(
            "SELECT project_id, workspace_root FROM projection_projects
             WHERE deleted_at IS NULL LIMIT 10001",
        )?;
        let mut rows = stmt.query([])?;
        let mut count = 0;
        while let Some(row) = rows.next()? {
            count += 1;
            let id: String = row.get(0)?;
            let root = PathBuf::from(row.get::<_, String>(1)?);
            if count > 10000 || id.trim().is_empty() || id.len() > 512 {
                return Err(rusqlite::Error::InvalidQuery);
            }
            if local(&root) {
                projects.insert(path_key(&root), (id, root));
            }
        }
        Ok(projects)
    };
    read().map_err(|_| unavailable())
}
