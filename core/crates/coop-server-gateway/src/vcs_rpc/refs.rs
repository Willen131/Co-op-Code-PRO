//! Resolve, create and switch repository references and validate worktrees.
use super::*;
use std::collections::HashSet;

pub(super) async fn branch(dir: &Path) -> RpcResult<Option<String>> {
    Ok(
        git::try_run(dir, &["symbolic-ref", "-q", "--short", "HEAD"])
            .await?
            .map(|s| s.trim_end().to_owned()),
    )
}

pub(super) async fn commits(root: Option<&Path>, input: &Value) -> RpcResult<Value> {
    let empty = json!({"commits":[],"truncated":false});
    let Some(dir) = root else { return Ok(empty) };
    if git::try_run(dir, &["rev-parse", "--verify", "--quiet", "HEAD"])
        .await?
        .is_none()
    {
        return Ok(empty);
    }
    let base = if input.get("baseRef").is_some() {
        required(input, "baseRef")?.to_owned()
    } else if let Some(name) = default_branch(dir).await? {
        name
    } else {
        "@{upstream}".into()
    };
    let base_id = git::try_run(
        dir,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{base}^{{commit}}"),
        ],
    )
    .await?
    .ok_or_else(|| bad("unknown base ref"))?;
    let merge = git::run(dir, &["merge-base", base_id.trim_end(), "HEAD"]).await?;
    let range = format!("{}..HEAD", merge.trim_end());
    let rows = git::run(
        dir,
        &[
            "log",
            "-z",
            "--no-notes",
            "--no-show-signature",
            "--format=%H%x00%s%x00%cI",
            "--max-count=101",
            &range,
            "--",
        ],
    )
    .await?;
    let mut fields = rows.split_terminator('\0');
    let mut commits = Vec::new();
    while let Some(sha) = fields.next() {
        let subject = fields
            .next()
            .ok_or_else(unavailable)?
            .chars()
            .take(300)
            .collect::<String>();
        let date = fields.next().ok_or_else(unavailable)?;
        commits.push(json!({"sha":sha,"subject":subject,"committedAt":date}));
    }
    let truncated = commits.len() > 100;
    commits.truncate(100);
    Ok(json!({"commits":commits,"truncated":truncated}))
}

pub(super) async fn default_branch(dir: &Path) -> RpcResult<Option<String>> {
    if let Some(head) =
        git::try_run(dir, &["symbolic-ref", "-q", "refs/remotes/origin/HEAD"]).await?
    {
        return Ok(head
            .trim_end()
            .strip_prefix("refs/remotes/origin/")
            .map(String::from));
    }
    let names = git::run(
        dir,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/heads/main",
            "refs/heads/master",
        ],
    )
    .await?;
    Ok(names.lines().find_map(|name| match name {
        "refs/heads/main" => Some("main".into()),
        "refs/heads/master" => Some("master".into()),
        _ => None,
    }))
}

fn integer(input: &Value, key: &str, default: usize) -> RpcResult<usize> {
    match input.get(key) {
        None => Ok(default),
        Some(n) => n
            .as_u64()
            .and_then(|i| usize::try_from(i).ok())
            .ok_or_else(|| bad("invalid pagination")),
    }
}

pub(super) async fn list(workspace: &git::Workspace, input: &Value) -> RpcResult<Value> {
    let cursor = integer(input, "cursor", 0)?;
    let limit = integer(input, "limit", 100)?;
    let kind = input
        .get("refKind")
        .map_or(Some("all"), Value::as_str)
        .ok_or_else(|| bad("invalid refKind"))?;
    let query = if input.get("query").is_some() {
        required(input, "query")?.to_lowercase()
    } else {
        String::new()
    };
    if !(1..=200).contains(&limit)
        || !matches!(kind, "all" | "local" | "remote")
        || query.chars().count() > 256
    {
        return Err(bad("invalid ref query"));
    }
    let include = flag(input, "includeMatchingRemoteRefs")?;
    let refresh = flag(input, "refresh")?;
    let Some(dir) = workspace.repo.as_deref() else {
        return Ok(
            json!({"refs":[],"isRepo":false,"hasPrimaryRemote":false,"nextCursor":null,"totalCount":0}),
        );
    };
    if refresh {
        flight::fetch(dir).await?;
    }
    let (rows, remotes, current, default) = tokio::try_join!(
        git::run(
            dir,
            &[
                "for-each-ref",
                "--sort=-committerdate",
                "--format=%(refname)%00%(symref)%00%(upstream)%00%(worktreepath)",
                "refs/heads",
                "refs/remotes"
            ]
        ),
        git::run(dir, &["remote"]),
        branch(dir),
        default_branch(dir)
    )?;
    let locals: HashSet<_> = rows
        .lines()
        .filter_map(|line| line.split('\0').next()?.strip_prefix("refs/heads/"))
        .collect();
    let mut refs = Vec::new();
    for row in rows.lines() {
        let mut fields = row.split('\0');
        let (Some(full), Some(""), Some(upstream), Some(path)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let (remote, name) = if let Some(name) = full.strip_prefix("refs/heads/") {
            (false, name)
        } else if let Some(name) = full.strip_prefix("refs/remotes/") {
            (true, name)
        } else {
            continue;
        };
        if (remote && kind == "local")
            || (!remote && kind == "remote")
            || !name.to_lowercase().contains(&query)
        {
            continue;
        }
        let remote_name = remotes
            .lines()
            .filter(|r| name.strip_prefix(r).is_some_and(|s| s.starts_with('/')))
            .max_by_key(|r| r.len());
        let origin = remote && remote_name == Some("origin");
        let local_name = if origin {
            name.strip_prefix("origin/").unwrap_or(name)
        } else {
            name
        };
        if !include && origin && locals.contains(local_name) {
            continue;
        }
        let active = !remote && current.as_deref() == Some(name);
        let is_default = (!remote || origin) && default.as_deref() == Some(local_name);
        let worktree = if active {
            Some(git::display(dir))
        } else if !remote && !path.is_empty() {
            Some(path.to_owned())
        } else {
            None
        };
        let mut entry = json!({"name":name,"current":active,"isRemote":remote,"isDefault":is_default,"worktreePath":worktree});
        if remote && let Some(r) = remote_name {
            entry["remoteName"] = json!(r)
        }
        if !upstream.is_empty() {
            entry["upstreamRef"] = json!(upstream)
        }
        refs.push(((!active, !is_default, remote), entry));
    }
    refs.sort_by_key(|r| r.0);
    let total = refs.len();
    let page: Vec<_> = refs
        .into_iter()
        .skip(cursor)
        .take(limit)
        .map(|(_, v)| v)
        .collect();
    let next = cursor.saturating_add(page.len());
    Ok(
        json!({"isAtRepositoryRoot":workspace.cwd==dir,"refs":page,"totalCount":total,"isRepo":true,"hasPrimaryRemote":!remotes.trim().is_empty(),"nextCursor":(next<total).then_some(next)}),
    )
}

pub(super) async fn change(dir: &Path, input: &Value, create: bool) -> RpcResult<Value> {
    let name = required(input, "refName")?;
    if name.starts_with('-')
        || name == "HEAD"
        || name.contains("@{")
        || git::try_run(dir, &["check-ref-format", "--branch", name])
            .await?
            .is_none()
    {
        return Err(bad("invalid branch name"));
    }
    if create {
        if flag(input, "switchRef")? {
            git::run(dir, &["switch", "-c", name]).await?;
        } else {
            git::run(dir, &["branch", "--", name]).await?;
        }
        Ok(json!({"refName":name}))
    } else {
        let local = format!("refs/heads/{name}");
        let remote = format!("refs/remotes/{name}");
        if git::try_run(dir, &["show-ref", "--verify", "--quiet", &local])
            .await?
            .is_some()
        {
            git::run(dir, &["switch", "--no-guess", "--", name]).await?;
        } else if git::try_run(dir, &["show-ref", "--verify", "--quiet", &remote])
            .await?
            .is_some()
        {
            git::run(dir, &["switch", "--track", "--", &remote]).await?;
        } else {
            return Err(bad("unknown Git branch"));
        }
        Ok(json!({"refName":branch(dir).await?}))
    }
}

pub(super) async fn pull(dir: &Path) -> RpcResult<Value> {
    let name = branch(dir).await?.ok_or_else(|| bad("no current branch"))?;
    let upstream = git::run(dir, &["rev-parse", "--abbrev-ref", "@{upstream}"]).await?;
    let before = git::run(dir, &["rev-parse", "HEAD"]).await?;
    git::run(
        dir,
        &[
            "pull",
            "--no-rebase",
            "--ff-only",
            "--no-recurse-submodules",
        ],
    )
    .await?;
    let after = git::run(dir, &["rev-parse", "HEAD"]).await?;
    Ok(
        json!({"status":if before==after{"skipped_up_to_date"}else{"pulled"},"refName":name,"upstreamRef":upstream.trim_end()}),
    )
}
