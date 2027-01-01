//! Bound workspace scans and convert matches to client text coordinates
//! External inspection excludes sensitive names and links before opening entries
use super::{
    Directory, Fault, Regular, Result, Roots, boolean, denied, git, invalid, portable, relative,
    string,
};
use regex::{Regex, RegexBuilder};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    io::Read,
    path::{Path, PathBuf},
};

const INDEX_LIMIT: usize = 25_000;

pub(crate) fn inspect_external(
    method: &str,
    payload: &Value,
    cwd: &Path,
    sqlite: &coop_sqlite::SqliteKernel,
    exclude: fn(&str) -> bool,
) -> Result<Value> {
    let mut roots = Roots::load(sqlite)?;
    roots.exclude = Some(exclude);
    let directory = Directory::open(cwd).map_err(Fault::gateway)?;
    let root = &directory.path;
    roots.check(root)?;
    if root != cwd || !roots.registered(root, sqlite)? {
        return Err(denied());
    }
    match method {
        "projects.readFile" => {
            let mut request = payload
                .as_object()
                .ok_or_else(|| invalid("payload"))?
                .clone();
            request.insert(
                "cwd".into(),
                json!(coop_primitives::strip_win32_verbatim_prefix(
                    super::display_path(root)?
                )),
            );
            super::project::file(&Value::Object(request), "", sqlite, &roots, false)
        }
        "projects.listEntries" | "projects.searchContents" => {
            entries(method, payload, root, &roots)
        }
        _ => Err(denied()),
    }
}
const IMAGE_EXTENSIONS: [&str; 14] = [
    "avif", "bmp", "gif", "ico", "heic", "heif", "jpeg", "jpg", "png", "svg", "tif", "tiff",
    "webp", "icns",
];

struct Entry {
    name: String,
    directory: bool,
}
impl Entry {
    fn wire(&self, ignored: bool) -> Value {
        let mut item = json!({"path":self.name,"kind":if self.directory{"directory"}else{"file"}});
        if ignored {
            item["ignored"] = json!(true);
        }
        item
    }
}

fn children(root: &Path, rel: &Path, roots: &Roots, limit: usize) -> Result<(Vec<Entry>, bool)> {
    if rel
        .iter()
        .any(|name| name.to_str().is_none_or(|s| roots.excluded(s)))
    {
        return Err(denied());
    }
    let dir = Directory::open(&root.join(rel)).map_err(Fault::gateway)?;
    let directory = &dir.path;
    if !directory.starts_with(root) || git::git_name(rel) || git::git_name(directory) {
        return Err(denied());
    }
    roots.check(directory)?;
    let mut entries = Vec::new();
    for child in dir.entries()?.flatten() {
        let name = child.file_name();
        let Some(s) = name.to_str() else { continue };
        if roots.excluded(s) {
            continue;
        }
        if s.trim().is_empty() || git::git_name(Path::new(s)) || super::validate_path(s).is_err() {
            continue;
        }
        let path = directory.join(&name);
        if roots.protected(&path) {
            continue;
        }
        let Ok(meta) = child.metadata() else { continue };
        if super::is_reparse_or_symlink(&meta) || !(meta.is_dir() || meta.is_file()) {
            continue;
        }
        if !roots.trusted && meta.is_file() && Regular::open(roots, &path, false).is_err() {
            continue;
        }
        if entries.len() == limit {
            return Ok((entries, true));
        }
        entries.push(Entry {
            name: portable(&rel.join(name))?,
            directory: meta.is_dir(),
        });
    }
    Ok((entries, false))
}

pub(super) fn host_children(root: &Path, roots: &Roots, path: &str) -> Result<Value> {
    immediate(root, roots, path, false)
}

fn immediate(root: &Path, roots: &Roots, path: &str, workspace: bool) -> Result<Value> {
    let rel = if path.is_empty() {
        PathBuf::new()
    } else {
        relative(path)?
    };
    let (mut items, truncated) = children(root, &rel, roots, 4096)?;
    items.sort_by_cached_key(|e| e.name.to_lowercase());
    let mut ignored = HashSet::new();
    if workspace && roots.exclude.is_none() {
        for chunk in items.chunks(1000) {
            if let Some(names) =
                git::check_ignore(root, chunk.iter().map(|e| e.name.as_str()), false)
            {
                ignored.extend(names);
            }
        }
    }
    let entries = items
        .iter()
        .map(|e| e.wire(ignored.contains(&e.name)))
        .collect::<Vec<_>>();
    Ok(json!({"entries":entries,"truncated":truncated}))
}

fn glob_pattern(glob: &str) -> String {
    regex::escape(glob)
        .replace(r"\*\*/", "(?:.*/)?")
        .replace(r"\*\*", ".*")
        .replace(r"\*", "[^/]*")
        .replace(r"\?", "[^/]")
}

struct Rule {
    pattern: Regex,
    ignored: bool,
    directory: bool,
}
fn rules(roots: &Roots, root: &Path, rel: &Path, file: &str) -> Vec<Rule> {
    if roots.excluded(file) {
        return vec![];
    }
    let Ok(mut handle) = Regular::open(roots, &root.join(rel).join(file), false) else {
        return vec![];
    };
    let mut text = String::new();
    if (&mut handle.file)
        .take(256 * 1024)
        .read_to_string(&mut text)
        .is_err()
        || handle.verify().is_err()
    {
        return vec![];
    }
    let mut rules = Vec::new();
    let prefix = if rel.as_os_str().is_empty() {
        String::new()
    } else {
        format!("{}/", regex::escape(&portable(rel).unwrap_or_default()))
    };
    for line in text
        .lines()
        .map(str::trim_end)
        .filter(|s| !s.starts_with('#') && !s.is_empty())
        .take(2048)
    {
        let body = line.strip_prefix('!').unwrap_or(line);
        let glob = body.trim_end_matches('/');
        let anywhere = if glob.contains('/') { "" } else { "(?:.*/)?" };
        if let Ok(pattern) = Regex::new(&format!(
            "^{prefix}{anywhere}{}$",
            glob_pattern(glob.trim_start_matches('/'))
        )) {
            rules.push(Rule {
                pattern,
                ignored: !line.starts_with('!'),
                directory: body.ends_with('/'),
            });
        }
    }
    rules
}

fn index(root: &Path, roots: &Roots) -> Result<(Vec<Entry>, bool)> {
    let mut active = vec![PathBuf::new()];
    let mut entries = Vec::new();
    let mut truncated = false;
    // External inspection must open ignore files under the same link policy as content.
    let mut git_repo =
        roots.exclude.is_none() && root.ancestors().any(|dir| dir.join(".git").exists());
    let mut overrides = Vec::new();
    while !active.is_empty() {
        let mut level = Vec::new();
        for rel in active.drain(..) {
            match children(root, &rel, roots, INDEX_LIMIT - entries.len() - level.len()) {
                Ok((items, overflow)) => {
                    level.extend(items);
                    truncated |= overflow;
                }
                Err(e) if rel.as_os_str().is_empty() => return Err(e),
                Err(_) => continue,
            }
            if !git_repo {
                overrides.extend(rules(roots, root, &rel, ".gitignore"));
            }
            overrides.extend(rules(roots, root, &rel, ".ignore"));
            if truncated {
                break;
            }
        }
        let ignored = if git_repo {
            match git::check_ignore(root, level.iter().map(|e| e.name.as_str()), true) {
                Some(names) => names,
                None => {
                    git_repo = false;
                    overrides.extend(rules(roots, root, Path::new(""), ".gitignore"));
                    HashSet::new()
                }
            }
        } else {
            HashSet::new()
        };
        for entry in level {
            if overrides
                .iter()
                .rev()
                .find(|rule| {
                    (!rule.directory || entry.directory) && rule.pattern.is_match(&entry.name)
                })
                .map_or_else(|| ignored.contains(&entry.name), |r| r.ignored)
            {
                continue;
            }
            if entry.directory {
                active.push(PathBuf::from(&entry.name));
            }
            entries.push(entry);
        }
        if truncated {
            break;
        }
    }
    entries.sort_by_cached_key(|e| e.name.to_lowercase());
    Ok((entries, truncated))
}

fn limit(p: &Value, max: usize) -> Result<usize> {
    p["limit"]
        .as_u64()
        .and_then(|v| usize::try_from(v).ok())
        .filter(|n| (1..=max).contains(n))
        .ok_or_else(|| invalid("limit"))
}
fn rank(name: &str, query: &str, glob: Option<&Regex>) -> Option<usize> {
    if query.is_empty() {
        return Some(0);
    }
    if let Some(pattern) = glob {
        return pattern.is_match(name).then_some(0);
    }
    let base = name.rsplit('/').next().unwrap_or(name);
    if base == query || name == query {
        return Some(0);
    }
    if base.starts_with(query) {
        return Some(1);
    }
    if base.contains(query) {
        return Some(2);
    }
    if name.contains(query) {
        return Some(3);
    }
    let mut chars = name.chars();
    query.chars().all(|c| chars.any(|v| v == c)).then_some(4)
}

pub(super) fn entries(method: &str, p: &Value, root: &Path, roots: &Roots) -> Result<Value> {
    if method == "projects.listEntries" {
        if p.get("directoryPath").is_some() {
            return immediate(
                root,
                roots,
                string(p, "directoryPath", usize::MAX)?.trim(),
                true,
            );
        }
        let (items, truncated) = index(root, roots)?;
        return Ok(
            json!({"entries":items.iter().map(|e|e.wire(false)).collect::<Vec<_>>(),"truncated":truncated}),
        );
    }
    let raw = string(p, "query", 256)?;
    if method == "projects.searchContents" {
        return contents(p, root, roots, raw);
    }
    let query = raw
        .trim()
        .trim_start_matches(['@', '.', '/'])
        .to_lowercase()
        .replace('\\', "/");
    let limit = limit(p, 200)?;
    let image = boolean(p, "imageOnly", Some(false))?;
    let directory = match p.get("kind") {
        None => None,
        Some(v) if v == "directory" => Some(true),
        Some(v) if v == "file" => Some(false),
        _ => return Err(invalid("kind")),
    };
    let glob = if query.contains('*') {
        let pattern = if let Some(ext) = query.strip_prefix("*.{").and_then(|s| s.strip_suffix('}'))
        {
            format!(
                r".*\.(?:{})",
                ext.split(',')
                    .map(regex::escape)
                    .collect::<Vec<_>>()
                    .join("|")
            )
        } else {
            glob_pattern(&query)
        };
        Some(Regex::new(&format!("(?:^|/){pattern}$")).map_err(|_| invalid("query"))?)
    } else {
        None
    };
    let (items, truncated) = index(root, roots)?;
    let mut hits = Vec::new();
    for item in items {
        if directory.is_some_and(|d| d != item.directory) {
            continue;
        }
        let name = item.name.to_lowercase();
        if image
            && (item.directory
                || !name
                    .rsplit_once('.')
                    .is_some_and(|(_, ext)| IMAGE_EXTENSIONS.contains(&ext)))
        {
            continue;
        }
        if let Some(score) = rank(&name, &query, glob.as_ref()) {
            hits.push((score, item));
        }
    }
    hits.sort_by_key(|(score, _)| *score);
    let truncated = truncated || hits.len() > limit;
    let entries = hits
        .iter()
        .take(limit)
        .map(|(_, e)| e.wire(false))
        .collect::<Vec<_>>();
    Ok(json!({"entries":entries,"truncated":truncated}))
}

fn contents(p: &Value, root: &Path, roots: &Roots, query: &str) -> Result<Value> {
    if query.is_empty() {
        return Err(invalid("query"));
    }
    let limit = limit(p, 500)?;
    let case = boolean(p, "caseSensitive", None)?;
    let whole = boolean(p, "wholeWord", None)?;
    let regex = boolean(p, "useRegex", None)?;
    let compile = |s: &str| {
        RegexBuilder::new(s)
            .case_insensitive(!case)
            .size_limit(2 * 1024 * 1024)
            .build()
    };
    let literal = || compile(&regex::escape(query)).map_err(|_| invalid("query"));
    let mut fallback = None;
    let pattern = if regex {
        match compile(query) {
            Ok(pattern) => pattern,
            Err(e) => {
                fallback = Some(e.to_string());
                literal()?
            }
        }
    } else {
        literal()?
    };
    let word = Regex::new(r"[\p{L}\p{M}\p{N}_]").map_err(|_| invalid("word boundary"))?;
    let is_word = |c: Option<char>| c.is_some_and(|c| word.is_match(c.encode_utf8(&mut [0; 4])));
    let (entries, mut truncated) = index(root, roots)?;
    let mut matches = Vec::new();
    let mut buf = Vec::new();
    const MAX_FILE: u64 = 8 * 1024 * 1024;
    'files: for entry in entries.into_iter().filter(|e| !e.directory) {
        let path = root.join(&entry.name);
        let Ok(mut opened) = Regular::open(roots, &path, false) else {
            continue;
        };
        if git::git_name(&opened.path) {
            continue;
        }
        if opened.id.size > MAX_FILE {
            truncated = true;
            continue;
        }
        buf.clear();
        if (&mut opened.file)
            .take(MAX_FILE + 1)
            .read_to_end(&mut buf)
            .is_err()
            || buf.contains(&0)
            || opened.verify().is_err()
        {
            continue;
        }
        let Ok(text) = std::str::from_utf8(&buf) else {
            continue;
        };
        let mut count = 0;
        for (row, line) in text.lines().enumerate() {
            if !pattern.is_match(line) {
                continue;
            }
            let mut width = 0;
            let end = line
                .char_indices()
                .find_map(|(idx, c)| {
                    width += c.len_utf16();
                    (width > 512).then_some(idx)
                })
                .unwrap_or(line.len());
            let mut ranges = Vec::new();
            for hit in pattern.find_iter(line) {
                if hit.start() >= end {
                    break;
                }
                if whole
                    && (hit.is_empty()
                        || (is_word(line[..hit.start()].chars().next_back())
                            && is_word(hit.as_str().chars().next()))
                        || (is_word(line[hit.end()..].chars().next())
                            && is_word(hit.as_str().chars().next_back())))
                {
                    continue;
                }
                let start = line[..hit.start()].encode_utf16().count();
                let end = line[..hit.end().min(end)].encode_utf16().count();
                ranges.push(json!({"start":start,"end":end}));
            }
            if whole && ranges.is_empty() {
                continue;
            }
            if matches.len() == limit {
                truncated = true;
                break 'files;
            }
            matches.push(json!({"path":entry.name,"lineNumber":row+1,"lineContent":&line[..end],"matchRanges":ranges}));
            count += 1;
            if count == 100 {
                break;
            }
        }
    }
    let mut result = json!({"matches":matches,"truncated":truncated});
    if let Some(error) = fallback {
        result["regexFallbackError"] = json!(error);
    }
    Ok(result)
}
