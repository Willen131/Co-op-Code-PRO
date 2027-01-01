use super::*;
use std::{io::Read, path::PathBuf};

const LIMIT: u64 = 256 * 1024;

fn denied() -> GatewayError {
    GatewayError::Forbidden {
        reason: "Skill file access denied.".into(),
    }
}
fn invalid(reason: &str) -> GatewayError {
    GatewayError::BadRequest {
        reason: reason.into(),
    }
}
fn document(s: &str) -> bool {
    s.eq_ignore_ascii_case("SKILL.md") || s.eq_ignore_ascii_case("SKILL.md.coop-disabled")
}
fn excluded(s: &str) -> bool {
    s.eq_ignore_ascii_case(".git") || s.eq_ignore_ascii_case("node_modules")
}

fn read(path: &Path) -> Result<(String, usize), GatewayError> {
    let before = fs::symlink_metadata(path).map_err(|_| GatewayError::NotFound {
        reason: "Skill file not found.".into(),
    })?;
    if !before.is_file() || paths::link(&before) {
        return Err(denied());
    }
    let file = fs::File::open(path).map_err(|_| denied())?;
    let info = file.metadata().map_err(|_| denied())?;
    if !info.is_file()
        || !paths::real(path).is_some_and(|p| paths::same(&p, path))
        || before.len() != info.len()
        || before.modified().ok() != info.modified().ok()
        || before.created().ok() != info.created().ok()
    {
        return Err(denied());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if before.dev() != info.dev() || before.ino() != info.ino() {
            return Err(denied());
        }
    }
    if info.len() > LIMIT {
        return Err(invalid("Skill file exceeds 256 KiB."));
    }
    let mut bytes = Vec::new();
    file.take(info.len() + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| invalid("Could not read skill file."))?;
    if bytes.len() as u64 > info.len() {
        return Err(invalid("Skill file grew during read."));
    }
    let raw = std::str::from_utf8(&bytes)
        .ok()
        .filter(|s| !s.contains('\0'))
        .ok_or_else(|| invalid("Cannot preview a binary skill file."))?;
    Ok((raw.trim_start_matches('\u{feff}').to_owned(), bytes.len()))
}

fn bundled(root: &Path) -> Vec<String> {
    let mut pending = vec![(root.to_owned(), String::new(), 0usize)];
    let mut files = vec![];
    let mut scanned = 0;
    while let Some((dir, prefix, depth)) = pending.pop() {
        if scanned >= 500 {
            break;
        }
        if !paths::real(&dir).is_some_and(|p| paths::same(&p, &dir)) {
            continue;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.take(500 - scanned) {
            scanned += 1;
            let Ok(entry) = entry else { continue };
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if name.trim().is_empty() || excluded(&name) {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if paths::link(&meta) {
                continue;
            }
            let relative = format!("{prefix}{name}");
            if meta.is_dir() && depth < 8 {
                pending.push((entry.path(), format!("{relative}/"), depth + 1));
            } else if meta.is_file() && (!prefix.is_empty() || !document(&name)) {
                files.push(relative);
            }
        }
    }
    files.sort();
    files.truncate(50);
    files
}

fn bundle_path(root: &Path, relative: &str) -> Result<PathBuf, GatewayError> {
    let parts = relative.split(['/', '\\']);
    if relative.contains([':', '\0'])
        || relative.trim() != relative
        || document(relative)
        || parts.clone().any(|part| {
            matches!(part, "" | "." | "..")
                || excluded(part)
                || cfg!(windows) && part.ends_with(['.', ' '])
        })
    {
        return Err(invalid("Invalid skill file path."));
    }
    let mut file = root.to_owned();
    file.extend(parts);
    if !paths::real(&file).is_some_and(|p| paths::descendant(&p, root) && paths::same(&p, &file)) {
        return Err(denied());
    }
    Ok(file)
}

pub(super) fn preview(
    home: &Path,
    user: Option<&Path>,
    payload: &Value,
    bundle: bool,
) -> Result<Value, GatewayError> {
    let name = payload["skillPath"].as_str().ok_or_else(denied)?;
    let file = Path::new(paths::normalize(name));
    if !paths::valid(file)
        || !file
            .file_name()
            .is_some_and(|s| s.eq_ignore_ascii_case("skill.md"))
    {
        return Err(denied());
    }
    let find = |request: &Value| {
        catalog(home, user, request).map(|list| {
            list["skills"]
                .as_array()
                .and_then(|rows| {
                    rows.iter().find(|r| {
                        r["path"]
                            .as_str()
                            .is_some_and(|p| paths::same(Path::new(p), file))
                    })
                })
                .cloned()
        })
    };
    let mut entry = find(payload)?;
    if entry.is_none() && payload.get("cwd").is_some() {
        entry = find(&json!({"instanceId":payload["instanceId"]}))?;
    }
    let row = entry.ok_or_else(denied)?;
    let settings = paths::settings(home).map_err(internal)?;
    let roots = paths::instance_roots(
        home,
        &settings,
        payload["instanceId"].as_str().ok_or_else(denied)?,
        user,
        payload["cwd"].as_str(),
    )
    .ok_or_else(denied)?;
    let state = paths::inspect(file, &roots).or_else(|| paths::inspect_plugin(file, &roots));
    let state = state
        .filter(|s| s.active || s.disabled)
        .ok_or_else(denied)?;
    let actual = state.actual.as_path();
    let dir = actual.parent().ok_or_else(denied)?;
    let root = paths::real(dir).ok_or_else(denied)?;
    if !paths::same(&root, &state.real_dir) {
        return Err(denied());
    }
    let doc = paths::real(actual)
        .filter(|p| paths::descendant(p, &root) && p.is_file())
        .ok_or_else(denied)?;
    if bundle {
        let relative = payload["relativePath"].as_str().ok_or_else(denied)?;
        let (text, len) = read(&bundle_path(&root, relative)?)?;
        return Ok(
            json!({"relativePath":relative,"byteLength":len,"content":text,"truncated":false}),
        );
    }
    let (raw, _) = read(&doc)?;
    let (body, _, fallback) = paths::markdown(&raw);
    let description = ["description", "shortDescription"]
        .iter()
        .find_map(|key| row[*key].as_str().filter(|s| !s.is_empty()))
        .unwrap_or(fallback);
    let mut result = json!({"name":row["name"],"agentId":payload["instanceId"],"description":description,
        "enabled":row["enabled"],"rawContent":raw,"bodyMarkdown":body,"skillPath":name,"skillDirPath":root,
        "updatedAtMs":row["updatedAtMs"],"bundledFiles":bundled(&root),"scopeLabel":row["scope"],"manageable":row["manageable"]});
    if row["displayName"].is_string() {
        result["displayName"] = row["displayName"].clone();
    }
    Ok(result)
}
