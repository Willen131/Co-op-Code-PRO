use super::*;
use serde_json::json;

const SUFFIX: &str = ".coop-disabled";

pub(crate) fn logical_path(file: &str) -> &str {
    if Path::new(file)
        .file_name()
        .is_some_and(|s| s.eq_ignore_ascii_case("SKILL.md.coop-disabled"))
    {
        &file[..file.len() - SUFFIX.len()]
    } else {
        file
    }
}

pub(crate) fn path_key(file: &str) -> String {
    if cfg!(windows) {
        file.replace('/', "\\").to_ascii_lowercase()
    } else {
        file.to_owned()
    }
}

pub(crate) fn markdown(raw: &str) -> (&str, &str, &str) {
    let raw = raw.trim_start_matches('\u{feff}');
    if let Some(head) = raw
        .strip_prefix("---\r\n")
        .or_else(|| raw.strip_prefix("---\n"))
    {
        let (mut name, mut desc) = ("", "");
        let mut rest = head;
        for line in head.split_inclusive('\n') {
            rest = &rest[line.len()..];
            let line = line.trim_end_matches(['\r', '\n']);
            if line == "---" {
                return (rest.trim_start(), name, desc);
            }
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            let value = value.trim();
            let value = ['\'', '"']
                .into_iter()
                .find_map(|q| value.strip_prefix(q)?.strip_suffix(q))
                .unwrap_or(value)
                .trim();
            match key.trim_end() {
                "name" if name.is_empty() => name = value,
                "description" if desc.is_empty() => desc = value,
                _ => {}
            }
        }
    }
    (raw.trim_start(), "", "")
}

fn document(dir: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    return Some(dir.join("SKILL.md"));
    #[cfg(not(windows))]
    fs::read_dir(dir)
        .ok()?
        .take(500)
        .flatten()
        .find_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let stem = name.strip_suffix(SUFFIX).unwrap_or(&name);
            stem.eq_ignore_ascii_case("SKILL.md")
                .then(|| dir.join(stem))
        })
}

pub(crate) fn append_discovered(rows: &mut Vec<Value>, roots: &[PathBuf], user: Option<&Path>) {
    let mut seen: HashSet<_> = rows
        .iter()
        .filter_map(|r| r["path"].as_str().map(path_key))
        .collect();
    let start = rows.len();
    let mut remaining = 3000;
    for root in roots {
        if remaining == 0 || rows.len() - start >= 1500 {
            break;
        }
        if !real(root).is_some_and(|path| same(&path, root)) {
            continue;
        }
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        let home = user.is_some_and(|h| {
            COMMON
                .iter()
                .chain(HOME_ONLY)
                .any(|p| same(root, &h.join(p)))
        });
        for entry in entries.take(remaining) {
            remaining -= 1;
            if rows.len() - start >= 1500 {
                break;
            }
            let Ok(entry) = entry else { continue };
            let Ok(folder) = entry.file_name().into_string() else {
                continue;
            };
            if folder.starts_with('.')
                || folder.trim().is_empty()
                || folder.eq_ignore_ascii_case("node_modules")
            {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            let linked = meta.is_symlink();
            if !linked && (!meta.is_dir() || link(&meta)) {
                continue;
            }
            if linked
                && !real(&entry.path()).is_some_and(|p| p.starts_with(root) && !same(&p, root))
            {
                continue;
            }
            let Some(doc) = document(&entry.path()) else {
                continue;
            };
            let file = if linked && folder.ends_with(SUFFIX) {
                root.join(folder.trim_end_matches(SUFFIX))
                    .join(doc.file_name().unwrap_or_default())
            } else {
                doc
            };
            let Some(path) = file.to_str() else { continue };
            let key = path_key(path);
            if seen.contains(&key) {
                continue;
            }
            let Some(state) = inspect(&file, std::slice::from_ref(root)) else {
                continue;
            };
            if !state.active && !state.disabled {
                continue;
            }
            seen.insert(key);
            let mut header = Vec::new();
            if let Ok(input) = fs::File::open(&state.actual) {
                let _ = input.take(8192).read_to_end(&mut header);
            }
            let text = String::from_utf8_lossy(&header);
            let (_, name, desc) = markdown(&text);
            let fallback = file
                .parent()
                .and_then(Path::file_name)
                .and_then(|s| s.to_str())
                .unwrap_or(&folder);
            let manageable = state.active != state.disabled;
            rows.push(json!({
                "path":path, "name":if name.is_empty() { fallback.trim() } else { name },
                "description":desc, "scope":if home {"user"} else {"project"},
                "enabled":!state.disabled, "manageable":manageable, "canToggle":manageable,
                "updatedAtMs":updated(&state.actual)
            }));
        }
    }
    rows[start..].sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
}
