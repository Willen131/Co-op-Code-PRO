//! Read bounded local transcript metadata and group sessions by workspace.
use super::*;
use std::io::{BufRead, BufReader, Read};

const MAX_FILES: usize = 5000;
const PREFIX: u64 = 1024 * 1024;

#[derive(Default)]
pub(super) struct Scan {
    pub groups: BTreeMap<String, Group>,
    pub truncated: bool,
}

pub(super) struct Group {
    pub path: PathBuf,
    pub sources: Vec<&'static str>,
    pub count: usize,
    pub recent: usize,
    pub latest: SystemTime,
}

struct Budget {
    entries: usize,
    bytes: u64,
    records: usize,
    truncated: bool,
}

struct Transcript {
    path: PathBuf,
    modified: SystemTime,
    size: u64,
}

impl Budget {
    fn discover(
        &mut self,
        dir: &Path,
        source: &str,
        depth: usize,
        out: &mut Vec<Transcript>,
    ) -> io::Result<()> {
        if self.entries == 0 {
            self.truncated = true;
            return Ok(());
        }
        let mut dirs = Vec::new();
        for entry in fs::read_dir(dir)? {
            if self.entries == 0 {
                self.truncated = true;
                break;
            }
            self.entries -= 1;
            let entry = entry?;
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let meta = fs::symlink_metadata(&path)?;
            if link(&meta) {
                continue;
            }
            if meta.is_dir() {
                let descend = match source {
                    "codex" => {
                        depth < 3
                            && name.len() == if depth == 0 { 4 } else { 2 }
                            && name.bytes().all(|c| c.is_ascii_digit())
                    }
                    "gemini" => depth == 0 || (depth == 1 && name == "chats"),
                    _ => depth == 0,
                };
                if descend {
                    dirs.push(path)
                }
                continue;
            }
            if !meta.is_file() {
                continue;
            }
            let valid = match source {
                "claudeAgent" => depth == 1 && name.ends_with(".jsonl"),
                "pi" => name.ends_with(".jsonl"),
                "codex" if depth == 3 && name.starts_with("rollout-") => {
                    if name.ends_with(".jsonl.zst") {
                        self.truncated = true;
                    }
                    name.ends_with(".jsonl")
                }
                "gemini" => {
                    depth == 2
                        && name.to_ascii_lowercase().starts_with("session-")
                        && name.to_ascii_lowercase().ends_with(".json")
                }
                _ => false,
            };
            if valid {
                out.push(Transcript {
                    path,
                    modified: meta.modified()?,
                    size: meta.len(),
                })
            }
        }
        dirs.sort_unstable();
        for child in dirs.into_iter().rev() {
            if self.entries == 0 {
                self.truncated = true;
                break;
            }
            self.discover(&child, source, depth + 1, out)?;
        }
        Ok(())
    }

    fn cwd(&mut self, source: &str, file: &Transcript) -> io::Result<Option<String>> {
        if file.size == 0 {
            return Ok(None);
        }
        let limit = PREFIX.min(self.bytes).min(file.size);
        let mut reader = BufReader::new(open_regular(&file.path)?.take(limit));
        let mut line = Vec::new();
        let mut read = 0;
        for _ in 0..1000 {
            if self.records == 0 {
                break;
            }
            line.clear();
            let n = reader.read_until(b'\n', &mut line)? as u64;
            if n == 0 {
                break;
            }
            self.records -= 1;
            read += n;
            if !line.ends_with(b"\n") && read < file.size {
                break;
            }
            let Ok(record) = serde_json::from_slice::<Value>(&line) else {
                continue;
            };
            let payload = &record["payload"];
            if source == "codex"
                && record["type"] == "session_meta"
                && ["subagent", "subAgent"]
                    .iter()
                    .any(|k| payload["source"].get(*k).is_some())
            {
                self.bytes -= limit - reader.get_ref().limit();
                return Ok(None);
            }
            if let Some(cwd) = [&record["cwd"], &payload["cwd"]]
                .into_iter()
                .filter_map(Value::as_str)
                .find(|s| !s.trim().is_empty())
            {
                self.bytes -= limit - reader.get_ref().limit();
                return Ok(Some(cwd.to_owned()));
            }
        }
        self.bytes -= limit - reader.get_ref().limit();
        self.truncated |= read < file.size;
        Ok(None)
    }
}

fn gemini_projects(profile: &Path) -> io::Result<BTreeMap<String, String>> {
    let mut projects = BTreeMap::new();
    if let Some(text) = bounded_text(&profile.join(".gemini/projects.json"), PREFIX)? {
        let value: Value = serde_json::from_str(&text)?;
        if let Some(map) = value["projects"].as_object() {
            for (path, slug) in map {
                if let Some(name) = slug.as_str()
                    && local(Path::new(path))
                {
                    projects.insert(name.into(), path.clone());
                }
            }
        }
    }
    Ok(projects)
}

impl Scan {
    pub(super) fn candidates(
        source: &str,
        root: &Path,
        workspace: &Path,
        profile: &Path,
        older: bool,
    ) -> Result<Vec<PathBuf>, GatewayError> {
        if !checked(root)
            .map_err(|_| unavailable())?
            .is_some_and(|m| m.is_dir())
        {
            return Ok(vec![]);
        }
        let mut budget = Budget {
            entries: 20_000,
            bytes: 64 * 1024 * 1024,
            records: 100_000,
            truncated: false,
        };
        let mut files = Vec::new();
        budget
            .discover(root, source, 0, &mut files)
            .map_err(|_| unavailable())?;
        files.sort_unstable_by(|a, b| {
            b.modified
                .cmp(&a.modified)
                .then_with(|| a.path.cmp(&b.path))
        });
        let mut selected = Vec::new();
        for file in files.iter().take(MAX_FILES) {
            if budget.bytes == 0 || budget.records == 0 {
                break;
            }
            if !older && file.modified.elapsed().unwrap_or_default().as_secs() > 30 * 86400 {
                continue;
            }
            if let Some(raw) = budget.cwd(source, file).map_err(|_| unavailable())? {
                let path = roots::expand(&raw, profile);
                if local(&path) && path_key(&path) == path_key(workspace) {
                    selected.push(file.path.clone());
                }
            }
        }
        Ok(selected)
    }
    pub(super) fn collect(
        &mut self,
        source: &'static str,
        roots: &[PathBuf],
        profile: &Path,
    ) -> Result<(), GatewayError> {
        let mut budget = Budget {
            entries: 20000,
            bytes: 64 * 1024 * 1024,
            records: 100000,
            truncated: false,
        };
        let mut files = Vec::new();
        for root in roots {
            if let Some(meta) = checked(root).map_err(|_| unavailable())? {
                if !meta.is_dir() {
                    return Err(unavailable());
                }
                budget
                    .discover(root, source, 0, &mut files)
                    .map_err(|_| unavailable())?;
            }
        }
        files.sort_unstable_by(|a, b| {
            b.modified
                .cmp(&a.modified)
                .then_with(|| a.path.cmp(&b.path))
        });
        self.truncated |= files.len() > MAX_FILES;
        let mut mapping = if source == "gemini" {
            gemini_projects(profile).map_err(|_| unavailable())?
        } else {
            BTreeMap::new()
        };
        let now = SystemTime::now();
        for file in files.iter().take(MAX_FILES) {
            if budget.bytes == 0 || budget.records == 0 {
                self.truncated = true;
                break;
            }
            let raw = if source == "gemini" {
                let Some(dir) = file.path.parent().and_then(Path::parent) else {
                    continue;
                };
                let Some(slug) = dir.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                if !mapping.contains_key(slug) {
                    let root = bounded_text(&dir.join(".project_root"), 8192)
                        .map_err(|_| unavailable())?;
                    mapping.insert(slug.into(), root.unwrap_or_default());
                }
                mapping.get(slug).cloned()
            } else {
                budget.cwd(source, file).map_err(|_| unavailable())?
            };
            let Some(raw) = raw else { continue };
            let path = roots::expand(&raw, profile);
            if !local(&path) || path.file_name().is_none() {
                continue;
            }
            let key = path_key(&path);
            if !self.groups.contains_key(&key) {
                if !matches!(checked(&path),Ok(Some(m)) if m.is_dir()) {
                    continue;
                }
                if self.groups.len() >= 1000 {
                    self.truncated = true;
                    break;
                }
            }
            let group = self.groups.entry(key).or_insert_with(|| Group {
                path,
                sources: Vec::new(),
                count: 0,
                recent: 0,
                latest: file.modified,
            });
            if !group.sources.contains(&source) {
                group.sources.push(source)
            }
            group.count += 1;
            group.latest = group.latest.max(file.modified);
            if now
                .duration_since(file.modified)
                .unwrap_or_default()
                .as_secs()
                <= 30 * 86400
                && file.size > 0
                && (source != "gemini" || file.size <= 32 * 1024 * 1024)
            {
                group.recent += 1;
            }
        }
        self.truncated |= budget.truncated;
        Ok(())
    }
}
