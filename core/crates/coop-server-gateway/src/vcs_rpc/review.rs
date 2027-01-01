use super::*;
use sha2::{Digest, Sha256};
use std::collections::HashMap;

const FILE_LIMIT: usize = 1024 * 1024;
const PATCH_LIMIT: usize = 120_000;

pub(super) fn path(value: &Value) -> RpcResult<&str> {
    let name = value.as_str().ok_or_else(|| bad("invalid path"))?;
    if name.contains(['\0', ':', '\\'])
        || name.split('/').any(|part| {
            part.is_empty()
                || matches!(part, "." | "..")
                || part.eq_ignore_ascii_case(".git")
                || part.ends_with(['.', ' '])
                || coop_primitives::is_windows_reserved_device_name(part)
        })
    {
        return Err(denied());
    }
    Ok(name)
}

pub(super) async fn revision(dir: &Path, name: &str) -> RpcResult<String> {
    if name.is_empty() || name.starts_with('-') || name.contains(['\0', ':', '\n', '\r']) {
        return Err(bad("invalid revision"));
    }
    let result = git::run(
        dir,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{name}^{{commit}}"),
        ],
    )
    .await?;
    Ok(result.trim().to_owned())
}

async fn empty_tree(dir: &Path) -> RpcResult<String> {
    Ok(git::run(dir, &["hash-object", "-t", "tree", "--stdin"])
        .await?
        .trim()
        .to_owned())
}

async fn parent(dir: &Path, sha: &str) -> RpcResult<String> {
    if !matches!(sha.len(), 40 | 64) || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad("invalid commit"));
    }
    let object = git::run(dir, &["cat-file", "commit", sha]).await?;
    if let Some(id) = object
        .lines()
        .nth(1)
        .and_then(|s| s.strip_prefix("parent "))
    {
        revision(dir, id).await
    } else {
        empty_tree(dir).await
    }
}

async fn branch_base(dir: &Path, input: &Value) -> RpcResult<(Option<String>, String)> {
    let base = if let Some(name) = input["baseRef"].as_str() {
        Some(name.to_owned())
    } else {
        refs::default_branch(dir).await?
    };
    let Some(name) = &base else {
        return Ok((None, "HEAD".to_owned()));
    };
    let id = revision(dir, name).await?;
    let ancestor = git::run(dir, &["merge-base", &id, "HEAD"]).await?;
    Ok((base, ancestor.trim().to_owned()))
}

async fn file(
    dir: &Path,
    name: &str,
    rev: Option<&str>,
    db: &Arc<SqliteKernel>,
) -> RpcResult<String> {
    let data = if let Some(rev) = rev {
        git::run(dir, &["cat-file", "blob", &format!("{rev}:{name}")]).await?
    } else {
        let p = dir.join(name);
        if tokio::fs::canonicalize(&p).await.map_err(|_| denied())? != p {
            return Err(denied());
        }
        let input = json!({"cwd":git::display(dir),"relativePath":name});
        let db = db.clone();
        let result = tokio::task::spawn_blocking(move || {
            crate::workspace_files::dispatch("projects.readFile", &input, "", &db)
        })
        .await
        .map_err(|_| unavailable())??;
        if result["truncated"] == true {
            return Err(bad("file exceeds 1 MiB"));
        }
        result["contents"]
            .as_str()
            .ok_or_else(unavailable)?
            .to_owned()
    };
    if data.len() > FILE_LIMIT || data.contains('\0') {
        return Err(bad("cannot expand binary or oversized file"));
    }
    Ok(data)
}

pub(super) async fn contents(dir: &Path, p: &Value, db: &Arc<SqliteKernel>) -> RpcResult<Value> {
    let old = path(&p["oldPath"])?;
    let new = path(&p["newPath"])?;
    let change = required(p, "changeType")?;
    if !matches!(
        change,
        "new" | "deleted" | "change" | "rename-pure" | "rename-changed"
    ) {
        return Err(bad("invalid change type"));
    }
    let (base, head) = match required(p, "sourceKind")? {
        "commit" => {
            let head = required(p, "headRef")?;
            let base = parent(dir, head).await?;
            if p["baseRef"] != base {
                return Err(bad("commit parent changed"));
            }
            (base, Some(head))
        }
        "working-tree" => (
            if change == "new" {
                String::new()
            } else {
                revision(dir, p["baseRef"].as_str().unwrap_or("HEAD")).await?
            },
            None,
        ),
        "branch-range" => (branch_base(dir, p).await?.1, None),
        _ => return Err(bad("invalid comparison source")),
    };
    let before = if change == "new" {
        String::new()
    } else {
        file(dir, old, Some(&base), db).await?
    };
    let after = if change == "deleted" {
        String::new()
    } else {
        file(dir, new, head, db).await?
    };
    Ok(json!({"oldContents":before,"newContents":after}))
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Stat<'a> {
    path: &'a str,
    previous_path: Option<&'a str>,
    change_type: &'a str,
    additions: u64,
    deletions: u64,
}

fn stats(output: &str) -> RpcResult<Vec<Stat<'_>>> {
    let mut fields = output.split_terminator('\0');
    let mut kinds = HashMap::new();
    let mut files = Vec::new();
    while let Some(entry) = fields.next() {
        if entry.starts_with(':') {
            let code = entry
                .split_whitespace()
                .next_back()
                .ok_or_else(unavailable)?;
            if code.starts_with(['R', 'C']) {
                fields.next().ok_or_else(unavailable)?;
            }
            let kind = match code {
                "A" => "new",
                "D" => "deleted",
                "R100" => "rename-pure",
                v if v.starts_with('R') => "rename-changed",
                _ => "change",
            };
            kinds.insert(fields.next().ok_or_else(unavailable)?, kind);
            continue;
        }
        let mut parts = entry.splitn(3, '\t');
        let count = |v: &str| {
            if v == "-" {
                Ok(0)
            } else {
                v.parse::<u64>().map_err(|_| unavailable())
            }
        };
        let additions = count(parts.next().ok_or_else(unavailable)?)?;
        let deletions = count(parts.next().ok_or_else(unavailable)?)?;
        let mut path = parts.next().ok_or_else(unavailable)?;
        let previous_path = if path.is_empty() {
            let old = fields.next().ok_or_else(unavailable)?;
            path = fields.next().ok_or_else(unavailable)?;
            Some(old)
        } else {
            None
        };
        files.push(Stat {
            path,
            previous_path,
            change_type: kinds.get(path).copied().unwrap_or("change"),
            additions,
            deletions,
        });
    }
    Ok(files)
}

struct Index(PathBuf);
impl Drop for Index {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
async fn with_untracked(dir: &Path, paths: &[&str]) -> RpcResult<Option<Index>> {
    let mut args = vec!["ls-files", "--others", "--exclude-standard", "-z", "--"];
    args.extend_from_slice(paths);
    let untracked = git::run(dir, &args).await?;
    if untracked.is_empty() {
        return Ok(None);
    }
    let gitdir = git::run(dir, &["rev-parse", "--absolute-git-dir"]).await?;
    let gitdir = PathBuf::from(gitdir.trim_end());
    let orig = gitdir.join("index");
    let index = Index(gitdir.join(format!("coop-review-{}", crate::auth::random_hex(16))));
    if orig.try_exists().map_err(|_| denied())? {
        if !orig.symlink_metadata().map_err(|_| denied())?.is_file() {
            return Err(denied());
        }
        tokio::fs::copy(&orig, &index.0)
            .await
            .map_err(|_| unavailable())?;
    }
    let mut args = vec!["--literal-pathspecs", "add", "--intent-to-add", "--"];
    if paths.is_empty() {
        args.push(".");
    } else {
        args.extend(untracked.split_terminator('\0'));
    }
    git::try_index(dir, &args, Some(&index.0))
        .await?
        .ok_or_else(unavailable)?;
    Ok(Some(index))
}

pub(super) async fn preview(root: Option<&Path>, p: &Value, db: &SqliteKernel) -> RpcResult<Value> {
    let now = crate::auth_schema::format_unix_secs_rfc3339(crate::auth::unix_now_secs());
    let mut response = json!({"cwd":p["cwd"],"generatedAt":now,"sources":[]});
    let Some(dir) = root else { return Ok(response) };
    let mut paths = Vec::new();
    if let Some(file) = p.get("file") {
        paths.push(path(&file["path"])?);
        if !file["previousPath"].is_null() {
            paths.push(path(&file["previousPath"])?);
        }
    }
    let kind = p["file"]["sourceKind"]
        .as_str()
        .or_else(|| p["sourceKind"].as_str());
    let tracked = flag(p, "trackedOnly")?;
    let deferred = flag(p, "metadataOnly")? && paths.is_empty();
    let file_only = !paths.is_empty();
    let db_path = db
        .read(|db| {
            Ok(db.query_row(
                "SELECT file FROM pragma_database_list WHERE name='main'",
                [],
                |r| r.get::<_, String>(0),
            )?)
        })
        .map_err(|_| denied())?;
    let state = Path::new(&db_path)
        .parent()
        .ok_or_else(denied)?
        .canonicalize()
        .map_err(|_| denied())?;
    if dir.starts_with(&state) {
        return Err(denied());
    }
    let mut specs = paths
        .iter()
        .map(|s| format!(":(literal){s}"))
        .collect::<Vec<_>>();
    if let Ok(relative) = state.strip_prefix(dir) {
        specs.push(format!(
            ":(exclude,literal){}",
            relative.to_string_lossy().replace('\\', "/")
        ));
    }
    let paths = specs.iter().map(String::as_str).collect::<Vec<_>>();
    let ignore_space = flag(p, "ignoreWhitespace")?;
    let mut sources = Vec::new();
    if let Some(sha) = p["commitSha"].as_str() {
        if file_only && kind != Some("commit") {
            return Err(bad("inconsistent commit selection"));
        }
        let sha = sha.to_ascii_lowercase();
        let base = parent(dir, &sha).await?;
        let subject = git::run(
            dir,
            &[
                "show",
                "-s",
                "--no-notes",
                "--no-show-signature",
                "--format=%s",
                &sha,
            ],
        )
        .await?;
        let mut src = json!({"id":sha,"kind":"commit","title":format!("Commit {}",&sha[..7]),"baseRef":base,"headRef":sha});
        if !subject.trim().is_empty() {
            src["commitSubject"] = json!(subject.trim());
        }
        sources.push((src, base));
    } else {
        if kind.is_some_and(|s| !matches!(s, "working-tree" | "branch-range")) {
            return Err(bad("invalid source kind"));
        }
        if tracked {
            response["incomplete"] = json!(true);
        }
        let head = if git::try_run(dir, &["rev-parse", "--verify", "-q", "HEAD"])
            .await?
            .is_some()
        {
            "HEAD".to_owned()
        } else {
            empty_tree(dir).await?
        };
        if kind != Some("branch-range") {
            sources.push((json!({"id":"working-tree","kind":"working-tree","title":"Uncommitted","baseRef":"HEAD","headRef":null}),head.clone()));
        }
        if kind != Some("working-tree") {
            let (name, base) = if head == "HEAD" {
                branch_base(dir, p).await?
            } else {
                (None, head)
            };
            let branch = refs::branch(dir).await?.unwrap_or_else(|| "HEAD".into());
            let title = name
                .as_ref()
                .map(|v| format!("Changes vs {v}"))
                .unwrap_or_else(|| "Changes".into());
            sources.push((json!({"id":"branch-range","kind":"branch-range","title":title,"baseRef":name,"headRef":branch}),base));
        }
    }
    let tmp = if tracked || p["commitSha"].is_string() {
        None
    } else {
        with_untracked(dir, &paths).await?
    };
    let index = tmp.as_ref().map(|t| t.0.as_path());
    let mut out = Vec::new();
    for (mut src, base) in sources {
        let mut args = vec![
            "-c",
            "diff.suppressBlankEmpty=false",
            "diff",
            "--find-renames",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--submodule=short",
            "--src-prefix=a/",
            "--dst-prefix=b/",
        ];
        if ignore_space {
            args.push("--ignore-all-space");
        }
        let mut tail = vec![base.as_str()];
        if src["kind"] == "commit" {
            tail.push(required(&src, "headRef")?);
        }
        tail.push("--");
        tail.extend_from_slice(&paths);
        let mut stat_args = args.clone();
        stat_args.extend(["--raw", "--numstat", "-z"]);
        stat_args.extend_from_slice(&tail);
        let raw = git::try_index(dir, &stat_args, index)
            .await?
            .ok_or_else(unavailable)?;
        let files = stats(&raw)?;
        let mut diff = if deferred || files.is_empty() {
            String::new()
        } else {
            args.push("--patch");
            args.extend(tail);
            git::try_index(dir, &args, index)
                .await?
                .ok_or_else(unavailable)?
        };
        let cap = if file_only { FILE_LIMIT } else { PATCH_LIMIT };
        let truncated = diff.len() > cap;
        if truncated {
            diff.truncate(diff.floor_char_boundary(cap));
        }
        let bytes = serde_json::to_vec(&(&diff, &files)).map_err(|_| unavailable())?;
        src["diffHash"] = json!(format!("{:x}", Sha256::digest(bytes)));
        src["diff"] = json!(diff);
        src["files"] = json!(files);
        src["truncated"] = json!(truncated);
        if deferred {
            src["patchesDeferred"] = json!(true);
        }
        out.push(src);
    }
    response["sources"] = Value::Array(out);
    Ok(response)
}
