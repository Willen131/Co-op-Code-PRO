//! Build bounded checkpoint diffs with import filtering.
use super::{
    GatewayError, RpcResult,
    git::{Git, MAX_BYTES},
    unavailable,
};
use std::collections::HashSet;

const MARKER: &str = "\n\n[truncated]";

struct Commit {
    oid: String,
    time: u64,
    head: Option<String>,
    second: Option<String>,
}

fn invalid() -> GatewayError {
    unavailable("Invalid Git checkpoint history")
}

async fn commit(git: &Git<'_>, revision: &str) -> RpcResult<Commit> {
    let line = git
        .read(
            &[
                "log",
                "-1",
                "--format=%H %ct %P",
                &format!("{revision}^{{commit}}"),
                "--",
            ],
            "",
        )
        .await?;
    let mut fields = line.split_ascii_whitespace();
    Ok(Commit {
        oid: fields.next().ok_or_else(invalid)?.into(),
        time: fields
            .next()
            .and_then(|v| v.parse().ok())
            .ok_or_else(invalid)?,
        head: fields.next().map(String::from),
        second: fields.next().map(String::from),
    })
}

pub(super) async fn render(git: &Git<'_>, from: &str, to: &str, ignore: bool) -> RpcResult<String> {
    // Exact ref lookup prevents Git resolving a missing checkpoint as a similarly named branch.
    let refs = git
        .read(&["show-ref", "--verify", "--hash", from, to], "")
        .await?;
    let mut ids = refs.lines();
    let mut start = commit(git, ids.next().ok_or_else(invalid)?).await?;
    let end = commit(git, ids.next().ok_or_else(invalid)?).await?;
    // The second parent points at a turn-start snapshot only when it links back to this baseline.
    if let Some(candidate) = &end.second {
        let snapshot = commit(git, candidate).await?;
        if snapshot.second.as_ref() == Some(&start.oid) {
            start = snapshot;
        }
    }
    let mut args = vec![
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--submodule=short",
        "--src-prefix=a/",
        "--dst-prefix=b/",
    ];
    if ignore {
        args.push("--ignore-all-space");
    }
    let batches = match (&start.head, &end.head) {
        (Some(a), Some(b)) if a != b => {
            let authored = authored_paths(git, &start, &end, a, b).await?;
            let mut stats = args.clone();
            stats.extend(["--numstat", "-z", &start.oid, &end.oid, "--"]);
            retained_batches(&git.read(&stats, "").await?, &authored)?
        }
        _ => vec![vec![]],
    };
    args.extend(["--patch", &start.oid, &end.oid, "--"]);
    let mut diff = String::new();
    for batch in &batches {
        let mut command = args.clone();
        command.extend(batch.iter().map(String::as_str));
        let bytes = git.output(&command, "", MAX_BYTES - diff.len()).await?;
        if append(&mut diff, &bytes, MAX_BYTES) {
            break;
        }
    }
    Ok(diff)
}

fn append(out: &mut String, bytes: &[u8], limit: usize) -> bool {
    out.push_str(&String::from_utf8_lossy(bytes));
    if out.len() <= limit {
        return false;
    }
    out.truncate(out.floor_char_boundary(limit - MARKER.len()));
    out.push_str(MARKER);
    true
}

fn retained_batches(stats: &str, authored: &HashSet<String>) -> RpcResult<Vec<Vec<String>>> {
    let mut files = Vec::new();
    let mut filtered = false;
    let mut records = stats.split_terminator('\0');
    while let Some(record) = records.next() {
        let path = record.splitn(3, '\t').nth(2).ok_or_else(invalid)?;
        let (old, path) = if path.is_empty() {
            (
                Some(records.next().ok_or_else(invalid)?),
                records.next().ok_or_else(invalid)?,
            )
        } else {
            (None, path)
        };
        if authored.contains(path) || old.is_some_and(|s| authored.contains(s)) {
            files.push((path, old));
        } else {
            filtered = true;
        }
    }
    if !filtered {
        return Ok(vec![vec![]]);
    }
    files.sort_unstable();
    let mut batches = Vec::new();
    let mut batch = Vec::new();
    let mut length = 0;
    for (path, old) in files {
        let paths = old.into_iter().chain([path]);
        let size = paths
            .clone()
            .map(|s| s.encode_utf16().count() + 16)
            .sum::<usize>();
        if length + size > 24_000 && !batch.is_empty() {
            batches.push(std::mem::take(&mut batch));
            length = 0;
        }
        batch.extend(paths.map(|s| format!(":(top,literal){s}")));
        length += size;
    }
    if !batch.is_empty() {
        batches.push(batch);
    }
    Ok(batches)
}

async fn authored_paths(
    git: &Git<'_>,
    start: &Commit,
    end: &Commit,
    a: &str,
    b: &str,
) -> RpcResult<HashSet<String>> {
    let since = format!("--since=@{}", start.time);
    let recent = git
        .read(&["rev-list", &since, &format!("{a}..{b}"), "--"], "")
        .await?;
    let mut paths = HashSet::new();
    for cmd in [
        vec!["diff", a, &start.oid],
        vec!["diff", b, &end.oid],
        vec![
            "log",
            "--format=",
            "--diff-merges=remerge",
            &format!("{b}..{a}"),
        ],
    ] {
        add_paths(git, &mut paths, cmd, "").await?;
    }
    if !recent.is_empty() {
        let imported = imports(git, &since, a).await?;
        let own = recent
            .lines()
            .filter(|id| !imported.contains(*id))
            .collect::<Vec<_>>();
        if !own.is_empty() {
            add_paths(
                git,
                &mut paths,
                vec![
                    "log",
                    "--no-walk=unsorted",
                    "--stdin",
                    "--format=",
                    "--diff-merges=remerge",
                ],
                &format!("{}\n", own.join("\n")),
            )
            .await?;
        }
    }
    Ok(paths)
}

async fn add_paths(
    git: &Git<'_>,
    paths: &mut HashSet<String>,
    mut cmd: Vec<&str>,
    input: &str,
) -> RpcResult<()> {
    cmd.extend([
        "--name-only",
        "-z",
        "--no-renames",
        "--no-ext-diff",
        "--no-textconv",
    ]);
    let names = match git.read(&cmd, input).await {
        Ok(names) => names,
        Err(err) => {
            if let Some(slot) = cmd.iter_mut().find(|arg| **arg == "--diff-merges=remerge") {
                *slot = "--diff-merges=c";
                git.read(&cmd, input).await?
            } else {
                return Err(err);
            }
        }
    };
    paths.extend(
        names
            .split('\0')
            .filter(|s| !s.is_empty())
            .map(String::from),
    );
    Ok(())
}

async fn imports(git: &Git<'_>, since: &str, base: &str) -> RpcResult<HashSet<String>> {
    let log = git
        .read(
            &[
                "log",
                "--walk-reflogs",
                "--all",
                since,
                "--format=%H %gD %gs",
            ],
            "",
        )
        .await?;
    let moved=regex::Regex::new(r"(?i)^(?:$|(?:checkout|reset|branch|clone|fetch)\b|[^:]*\((?:start|finish|abort|reset)\): |(?:merge|pull|rebase|cherry-pick)\b[^()]*: fast-forward$)").map_err(|_|invalid())?;
    let mut tips = HashSet::new();
    let mut local = HashSet::new();
    for line in log.lines() {
        let mut fields = line.splitn(3, ' ');
        let id = fields.next().ok_or_else(invalid)?;
        let selector = fields.next().ok_or_else(invalid)?;
        let subject = fields.next().unwrap_or_default();
        if selector.starts_with("refs/remotes/") {
            if subject != "update by push" {
                tips.insert(id);
            }
        } else if !moved.is_match(subject) {
            local.insert(id);
        }
    }
    if tips.is_empty() {
        return Ok(HashSet::new());
    }
    let revisions = format!(
        "{}\n^{base}\n",
        tips.into_iter().collect::<Vec<_>>().join("\n")
    );
    let fetched = git
        .read(&["rev-list", since, "--stdin"], &revisions)
        .await?;
    Ok(fetched
        .lines()
        .filter(|id| !local.contains(*id))
        .map(String::from)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn truncates_only_overflow_at_utf8_boundary() {
        let mut out = "xx".to_string();
        assert!(!append(&mut out, b"0123456789abcdef", 18));
        assert_eq!(out.len(), 18);
        out = "xx中".into();
        assert!(append(&mut out, b"0123456789abcdef", 17));
        assert_eq!(out, format!("xx{MARKER}"));
    }
}
