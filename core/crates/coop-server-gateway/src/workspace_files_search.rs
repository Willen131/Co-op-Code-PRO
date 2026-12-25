//! Bound workspace scans and convert matches to client text coordinates.
use super::{
    Result, Roots, boolean, denied, git, invalid, io_error, open_regular_nofollow, portable,
    relative, string,
};
use regex::{Regex, RegexBuilder};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    io::Read,
    path::{Path, PathBuf},
};

const INDEX_LIMIT: usize = 25_000;
const IMAGE_EXTENSIONS: [&str; 14] = [
    "avif", "bmp", "gif", "ico", "heic", "heif", "jpeg", "jpg", "png", "svg", "tif", "tiff",
    "webp", "icns",
];

struct Entry {
    name: String,
    directory: bool,
    link: bool,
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
    let directory = root.join(rel).canonicalize().map_err(io_error)?;
    if !directory.starts_with(root) || git::git_name(rel) || git::git_name(&directory) {
        return Err(denied());
    }
    roots.check(&directory)?;
    let mut entries = Vec::new();
    let mut visited = Vec::new();
    for child in fs::read_dir(&directory).map_err(io_error)?.flatten() {
        let name = child.file_name();
        let Some(s) = name.to_str() else { continue };
        if s.trim().is_empty() || git::git_name(Path::new(s)) || super::validate_path(s).is_err() {
            continue;
        }
        let path = child.path();
        if roots.protected(&path) {
            continue;
        }
        let Ok(kind) = child.file_type() else {
            continue;
        };
        #[cfg(windows)]
        let link = child
            .metadata()
            .is_ok_and(|meta| super::is_reparse_or_symlink(&meta));
        #[cfg(not(windows))]
        let link = kind.is_symlink();
        let is_dir = if link {
            let Ok(real) = path.canonicalize() else {
                continue;
            };
            if !real.starts_with(root) || roots.protected(&real) || git::git_name(&real) {
                continue;
            }
            if real.is_dir() {
                if visited.is_empty() {
                    for ancestor in rel.ancestors() {
                        visited.push(root.join(ancestor).canonicalize().map_err(io_error)?);
                    }
                }
                if visited.iter().any(|p| p.starts_with(&real)) {
                    continue;
                }
                true
            } else if real.is_file() {
                false
            } else {
                continue;
            }
        } else if kind.is_dir() {
            true
        } else if kind.is_file() {
            false
        } else {
            continue;
        };
        if entries.len() == limit {
            return Ok((entries, true));
        }
        entries.push(Entry {
            name: portable(&rel.join(name))?,
            directory: is_dir,
            link,
        });
    }
    Ok((entries, false))
}

fn immediate(root: &Path, roots: &Roots, path: &str) -> Result<Value> {
    let rel = if path.is_empty() {
        PathBuf::new()
    } else {
        relative(path)?
    };
    let (mut items, _) = children(root, &rel, roots, usize::MAX)?;
    items.sort_by_cached_key(|e| e.name.to_lowercase());
    let mut ignored = HashSet::new();
    for chunk in items.chunks(1000) {
        if let Some(names) = git::check_ignore(root, chunk.iter().map(|e| e.name.as_str()), false) {
            ignored.extend(names);
        }
    }
    let entries = items
        .iter()
        .map(|e| e.wire(ignored.contains(&e.name)))
        .collect::<Vec<_>>();
    Ok(json!({"entries":entries,"truncated":false}))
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
fn rules(root: &Path, rel: &Path, file: &str) -> Vec<Rule> {
    let Ok((handle, _)) = open_regular_nofollow(&root.join(rel).join(file)) else {
        return vec![];
    };
    let mut text = String::new();
    if handle.take(256 * 1024).read_to_string(&mut text).is_err() {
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
    let mut git_repo = root.ancestors().any(|dir| dir.join(".git").exists());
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
                overrides.extend(rules(root, &rel, ".gitignore"));
            }
            overrides.extend(rules(root, &rel, ".ignore"));
            if truncated {
                break;
            }
        }
        let ignored = if git_repo {
            match git::check_ignore(root, level.iter().map(|e| e.name.as_str()), true) {
                Some(names) => names,
                None => {
                    git_repo = false;
                    overrides.extend(rules(root, Path::new(""), ".gitignore"));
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
            if entry.directory && !entry.link {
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
            return immediate(root, roots, string(p, "directoryPath", usize::MAX)?.trim());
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
        let Ok(path) = root.join(&entry.name).canonicalize() else {
            continue;
        };
        if !path.starts_with(root) || roots.protected(&path) || git::git_name(&path) {
            continue;
        }
        let Ok((file, id)) = open_regular_nofollow(&path) else {
            continue;
        };
        if id.size > MAX_FILE {
            truncated = true;
            continue;
        }
        buf.clear();
        if file.take(MAX_FILE + 1).read_to_end(&mut buf).is_err() || buf.contains(&0) {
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
