use super::*;
use sha2::{Digest, Sha256};

const PAGE: usize = 1024 * 1024;

fn has_path(section: &str, path: &str) -> bool {
    let Some(first) = section.lines().next() else {
        return false;
    };
    if first == format!("diff --git a/{path} b/{path}") {
        return true;
    }
    section
        .lines()
        .skip(1)
        .take_while(|s| !s.starts_with("@@"))
        .any(|line| {
            line.strip_prefix("rename to ")
                .or_else(|| line.strip_prefix("+++ b/"))
                .or_else(|| line.strip_prefix("--- a/"))
                == Some(path)
        })
}

pub(super) fn slice(raw: &str, cursor: Option<&str>, path: Option<&str>, limit: usize) -> Output {
    if !raw.is_empty() && !raw.starts_with("diff --git ") {
        return Err(unavailable());
    }
    let mut boundaries = raw
        .match_indices("diff --git ")
        .filter_map(|(pos, _)| (pos == 0 || raw.as_bytes()[pos - 1] == b'\n').then_some(pos))
        .collect::<Vec<_>>();
    boundaries.push(raw.len());
    if let Some(path) = path {
        let patch = boundaries
            .windows(2)
            .map(|w| &raw[w[0]..w[1]])
            .find(|part| has_path(part, path))
            .ok_or_else(invalid)?;
        return Ok(json!({"patch":patch,"truncated":false,"nextCursor":null}));
    }
    let digest = format!("{:x}", Sha256::digest(raw.as_bytes()));
    let start = match cursor {
        Some(s) => {
            let (hash, offset) = s.split_once(':').ok_or_else(invalid)?;
            let i = offset.parse::<usize>().map_err(|_| invalid())?;
            if hash != digest || i == 0 || i >= boundaries.len() - 1 {
                return Err(invalid());
            }
            i
        }
        None => 0,
    };
    let mut end = start;
    while end + 1 < boundaries.len()
        && (end == start || boundaries[end + 1] - boundaries[start] <= limit)
    {
        end += 1;
    }
    let next = (end + 1 < boundaries.len()).then(|| format!("{digest}:{end}"));
    Ok(
        json!({"patch":&raw[boundaries[start]..boundaries[end]],"truncated":false,"nextCursor":next}),
    )
}

async fn endpoint(api: &Api, n: u64, p: &Value) -> Result<String> {
    let endpoint = if let Some(sha) = optional(p, "commit")? {
        if sha.len() != 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(invalid());
        }
        let mut member = false;
        for page in 1..=3 {
            let commits = api
                .get(&format!("pulls/{n}/commits?per_page=100&page={page}"))
                .await?;
            let commits = rows(&commits)?;
            if commits.iter().any(|v| v["sha"] == sha) {
                member = true;
                break;
            }
            if commits.len() < 100 {
                break;
            }
        }
        if !member {
            return Err(invalid());
        }
        format!("commits/{sha}")
    } else {
        format!("pulls/{n}")
    };
    Ok(endpoint)
}

fn hash(v: &Value) -> Result<&str> {
    required(v, "sha").and_then(|s| {
        if s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()) {
            Ok(s)
        } else {
            Err(unavailable())
        }
    })
}

fn content_path(path: &str, sha: &str) -> Result<String> {
    let mut url = reqwest::Url::parse("https://api.github.com/contents").map_err(|_| invalid())?;
    for component in path.split('/') {
        if matches!(component, "" | "." | "..")
            || component.contains('\\')
            || component.chars().any(char::is_control)
        {
            return Err(invalid());
        }
        url.path_segments_mut()
            .map_err(|_| invalid())?
            .push(component);
    }
    Ok(format!("{}?ref={sha}", url.path().trim_start_matches('/')))
}

async fn file(api: &Api, path: &str, sha: &str) -> Result<String> {
    let bytes = api
        .request(
            Method::GET,
            &content_path(path, sha)?,
            None,
            "application/vnd.github.raw+json",
        )
        .await?;
    if bytes.contains(&0) {
        return Err(unavailable());
    }
    String::from_utf8(bytes).map_err(|_| unavailable())
}

pub(super) async fn contents(api: &Api, n: u64, p: &Value, pr: &Value) -> Output {
    let endpoint = endpoint(api, n, p).await?;
    let old = required(p, "oldPath")?;
    let new = required(p, "newPath")?;
    let change = required(p, "changeType")?;
    let is_commit = p.get("commit").is_some();
    let target = if change == "deleted" { old } else { new };
    let mut matched = false;
    for page in 1..=30 {
        let path = if is_commit {
            format!("{endpoint}?per_page=100&page={page}")
        } else {
            format!("{endpoint}/files?per_page=100&page={page}")
        };
        let v = api.get(&path).await?;
        let files = rows(if is_commit { &v["files"] } else { &v })?;
        if let Some(row) = files.iter().find(|r| r["filename"] == target) {
            matched = match change {
                "deleted" => row["status"] == "removed",
                "new" => row["status"] == "added",
                "change" => old == new && row["status"] == "modified",
                "rename-pure" | "rename-changed" => {
                    row["status"] == "renamed" && row["previous_filename"] == old
                }
                _ => false,
            };
            break;
        }
        if files.len() < 100 {
            break;
        }
    }
    if !matched {
        return Err(invalid());
    }
    let (from, to) = if is_commit {
        let commit = api.get(&endpoint).await?;
        (
            hash(&commit["parents"][0])?.to_owned(),
            hash(&commit)?.to_owned(),
        )
    } else {
        let current = api.item(n, false).await?;
        let (base, head) = (hash(&pr["base"])?, hash(&pr["head"])?);
        if hash(&current["head"])? != head || hash(&current["base"])? != base {
            return Err(invalid());
        }
        let comparison = api
            .get(&format!("compare/{base}...{head}?per_page=1"))
            .await?;
        (
            hash(&comparison["merge_base_commit"])?.to_owned(),
            head.to_owned(),
        )
    };
    let old_contents = if change == "new" {
        String::new()
    } else {
        file(api, old, &from).await?
    };
    let new_contents = if change == "deleted" {
        String::new()
    } else {
        file(api, new, &to).await?
    };
    Ok(json!({"oldContents":old_contents,"newContents":new_contents}))
}

pub(super) async fn read(api: &Api, n: u64, p: &Value) -> Output {
    let path = optional(p, "path")?;
    let cursor = optional(p, "cursor")?;
    let endpoint = endpoint(api, n, p).await?;
    let patch = api
        .request(Method::GET, &endpoint, None, "application/vnd.github.diff")
        .await?;
    slice(
        std::str::from_utf8(&patch).map_err(|_| unavailable())?,
        cursor,
        path,
        PAGE,
    )
}
