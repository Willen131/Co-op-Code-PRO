use super::*;
use parking_lot::Mutex;
use serde_json::json;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, LazyLock},
};

const SUFFIX: &str = ".coop-disabled";

pub(crate) fn logical_path(file: &str) -> &str {
    let file = normalize(file);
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
        let file = logical_path(file).replace('/', "\\").to_ascii_lowercase();
        if let Some(share) = file.strip_prefix(r"\\?\unc\") {
            return format!(r"\\{share}");
        }
        Path::new(&file)
            .components()
            .collect::<PathBuf>()
            .to_string_lossy()
            .into_owned()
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

// Retain only the last bounded scan. Recheck ownership, links and document
// metadata on every request, including when the front matter is unchanged.
type Headers = HashMap<PathBuf, Arc<Header>>;
static HEADERS: LazyLock<Mutex<Arc<Headers>>> = LazyLock::new(Mutex::default);

struct Header {
    stamp: DocumentStamp,
    name: String,
    description: String,
    manual: bool,
    hidden: bool,
}

struct Scan<'a> {
    roots: &'a [Collection],
    rows: &'a mut Vec<Value>,
    seen: HashSet<String>,
    entries_left: usize,
    rows_left: usize,
    previous: Arc<Headers>,
    current: Headers,
}

impl Scan<'_> {
    fn header(&mut self, state: &State, stamp: DocumentStamp) -> Option<Arc<Header>> {
        let actual = state.real_dir.join(state.actual.file_name()?);
        let header = if let Some(old) = self.previous.get(&actual)
            && stamp.2.is_some()
            && old.stamp == stamp
        {
            Arc::clone(old)
        } else {
            let mut bytes = Vec::new();
            fs::File::open(&actual)
                .ok()?
                .take(8192)
                .read_to_end(&mut bytes)
                .ok()?;
            let text = String::from_utf8_lossy(&bytes);
            let (body, name, description) = markdown(&text);
            let front = &text[..text.len() - body.len()];
            let flag = |field: &str, value: &str| {
                front.lines().any(|line| {
                    line.split_once(':').is_some_and(|(k, v)| {
                        k.trim_end() == field && v.trim().eq_ignore_ascii_case(value)
                    })
                })
            };
            Arc::new(Header {
                stamp,
                name: name.to_owned(),
                description: description.to_owned(),
                manual: flag("disable-model-invocation", "true"),
                hidden: flag("user-invocable", "false"),
            })
        };
        self.current.insert(actual, Arc::clone(&header));
        Some(header)
    }

    fn directory(&mut self, collection: &Collection) {
        let root = &collection.path;
        let scope = collection.scope;
        if self.entries_left == 0
            || self.rows_left == 0
            || !real(root).is_some_and(|path| same(&path, root))
        {
            return;
        }
        let Ok(entries) = fs::read_dir(root) else {
            return;
        };
        for entry in entries {
            if self.entries_left == 0 || self.rows_left == 0 {
                break;
            }
            self.entries_left -= 1;
            let Ok(entry) = entry else { continue };
            let Ok(folder) = entry.file_name().into_string() else {
                continue;
            };
            if !visible_folder(&folder) {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            let linked = meta.is_symlink();
            if !linked && (!meta.is_dir() || link(&meta)) {
                continue;
            }
            if linked && !real(&entry.path()).is_some_and(|p| trusted_target(&p, self.roots)) {
                continue;
            }
            let Some(doc) = document(&entry.path()) else {
                continue;
            };
            let file = if linked && let Some(active) = folder.strip_suffix(SUFFIX) {
                root.join(active).join(doc.file_name().unwrap_or_default())
            } else {
                doc
            };
            let Some(path) = file.to_str() else { continue };
            let key = path_key(path);
            if self.seen.contains(&key) {
                continue;
            }
            let Some(state) = inspect_in_root(&file, collection, self.roots) else {
                continue;
            };
            let Some(stamp) = state.document else {
                continue;
            };
            self.seen.insert(key);
            let header = self.header(&state, stamp);
            let fallback = file
                .parent()
                .and_then(Path::file_name)
                .and_then(|s| s.to_str())
                .unwrap_or(&folder);
            let name = header
                .as_ref()
                .map(|h| h.name.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(fallback.trim());
            let desc = header
                .as_ref()
                .map(|h| h.description.as_str())
                .unwrap_or_default();
            let name = collection
                .namespace
                .as_ref()
                .map_or_else(|| name.to_owned(), |ns| format!("{ns}:{name}"));
            let manageable =
                !matches!(scope, "plugin" | "builtin") && state.active != state.disabled;
            let mut row = json!({
                "path":path, "name":name, "description":desc, "scope":scope,
                "enabled":!state.disabled, "manageable":manageable, "canToggle":manageable,
                "updatedAtMs":stamp.2.and_then(millis)
            });
            if let Some(header) = header {
                if header.manual {
                    row["userInvocationOnly"] = true.into();
                }
                if header.hidden {
                    row["userInvocable"] = false.into();
                }
            }
            self.rows.push(row);
            self.rows_left -= 1;
        }
    }
}

pub(crate) fn append_discovered(rows: &mut Vec<Value>, roots: &[Collection]) {
    let start = rows.len();
    let mut scan = Scan {
        roots,
        seen: rows
            .iter()
            .filter_map(|r| r["path"].as_str().map(path_key))
            .collect(),
        rows,
        entries_left: 3000,
        rows_left: 1500,
        previous: Arc::clone(&HEADERS.lock()),
        current: Headers::new(),
    };
    for collection in roots {
        scan.directory(collection);
    }
    *HEADERS.lock() = Arc::new(scan.current);
    rows[start..].sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
}
