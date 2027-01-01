use std::{collections::HashSet, path::Path, process::Stdio, time::Duration};

use super::*;
use crate::scheduled::worktree::git_command;

pub(super) async fn git(root: &Path, args: &[&str]) -> Result<String, McpError> {
    crate::scheduled::worktree::git(root, args)
        .await
        .map_err(invalid)
}

pub(super) async fn list(workspace: &Value, args: &Value) -> ResultValue {
    let root = Path::new(field(workspace, "root")?);
    if !root.is_absolute() {
        return Err(denied());
    }
    if !tokio::fs::try_exists(root.join(".git"))
        .await
        .map_err(|_| invalid("Project is unavailable."))?
    {
        return Ok(
            json!({"refs":[],"isRepo":false,"hasPrimaryRemote":false,"nextCursor":null,"totalCount":0}),
        );
    }
    // Only run Git at the registered project root. The thread path merely selects its current ref.
    let rows = git(
        root,
        &[
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname)%00%(symref)%00%(upstream)%00%(worktreepath)%00%(HEAD)",
            "refs/heads",
            "refs/remotes",
        ],
    )
    .await?;
    let remotes = git(root, &["remote"]).await?;
    Ok(page(
        &rows,
        &remotes,
        workspace["worktreePath"].as_str(),
        args,
    ))
}

fn page(rows: &str, remotes: &str, attached: Option<&str>, args: &Value) -> Value {
    let locals: HashSet<_> = rows
        .lines()
        .filter_map(|line| line.split('\0').next()?.strip_prefix("refs/heads/"))
        .collect();
    let default = rows
        .lines()
        .find_map(|line| {
            line.strip_prefix("refs/remotes/origin/HEAD\0refs/remotes/origin/")?
                .split('\0')
                .next()
        })
        .or_else(|| {
            ["main", "master"]
                .into_iter()
                .find(|name| locals.contains(name))
        });
    let query = args["query"].as_str().unwrap_or_default().to_lowercase();
    let mut refs = Vec::new();
    for row in rows.lines() {
        let mut fields = row.split('\0');
        let (Some(name), Some(""), Some(upstream), Some(path), Some(head)) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            continue;
        };
        let (remote, name) = if let Some(name) = name.strip_prefix("refs/heads/") {
            (false, name)
        } else if let Some(name) = name.strip_prefix("refs/remotes/") {
            (true, name)
        } else {
            continue;
        };
        if (remote && args["refKind"] == "local")
            || (!remote && args["refKind"] == "remote")
            || !name.to_lowercase().contains(&query)
        {
            continue;
        }
        let origin = remote.then(|| name.strip_prefix("origin/")).flatten();
        if origin.is_some_and(|n| locals.contains(n)) && args["includeMatchingRemoteRefs"] != true {
            continue;
        }
        let current = !remote && attached.map_or(head == "*", |p| Path::new(path) == Path::new(p));
        let is_default =
            default.is_some_and(|d| if remote { origin == Some(d) } else { name == d });
        let mut entry = json!({"name":name,"current":current,"isRemote":remote,"isDefault":is_default,
            "worktreePath":(!remote && !path.is_empty()).then_some(path)});
        if remote
            && let Some(r) = remotes
                .lines()
                .filter(|r| name.strip_prefix(r).is_some_and(|s| s.starts_with('/')))
                .max_by_key(|r| r.len())
        {
            entry["remoteName"] = json!(r);
        }
        if !upstream.is_empty() {
            entry["upstreamRef"] = json!(upstream);
        }
        refs.push(((!current, !is_default, remote), entry));
    }
    refs.sort_by_key(|(key, _)| *key);
    let total = refs.len();
    let cursor = args["cursor"].as_u64().unwrap_or(0).min(total as u64) as usize;
    let limit = args["limit"].as_u64().unwrap_or(100).clamp(1, 200) as usize;
    let page: Vec<_> = refs
        .into_iter()
        .skip(cursor)
        .take(limit)
        .map(|(_, v)| v)
        .collect();
    let next = cursor + page.len();
    json!({"isAtRepositoryRoot":true,"refs":page,"isRepo":true,"hasPrimaryRemote":!remotes.trim().is_empty(),
        "nextCursor":(next<total).then_some(next),"totalCount":total})
}

pub(super) fn clone_plan(home: &Path, args: &Value) -> ResultValue {
    let bad = || {
        invalid("Expected a GitHub owner/repository or HTTPS URL and a new managed project folder.")
    };
    let repo = match (args["repository"].as_str(), args["remoteUrl"].as_str()) {
        (Some(name), None) => name,
        (None, Some(url)) => {
            let name = url.strip_prefix("https://github.com/").ok_or_else(bad)?;
            name.strip_suffix(".git").unwrap_or(name)
        }
        _ => return Err(bad()),
    };
    let (owner, name) = repo.split_once('/').ok_or_else(bad)?;
    if [owner, name].iter().any(|part| {
        part.is_empty()
            || part.starts_with(['.', '-'])
            || !part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    }) {
        return Err(bad());
    }
    let parent = home.join("projects");
    let requested = Path::new(field(args, "destinationPath")?);
    let leaf = requested
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(bad)?;
    if (requested != Path::new(leaf) && requested != parent.join(leaf))
        || leaf.ends_with(['.', ' '])
        || leaf.contains([':', '\\', '/'])
        || coop_primitives::is_windows_reserved_device_name(leaf)
    {
        return Err(bad());
    }
    let url = format!("https://github.com/{repo}");
    Ok(
        json!({"cwd":parent.join(leaf),"remoteUrl":format!("{url}.git"),
        "repository":{"provider":"github","nameWithOwner":repo,"url":url,
            "sshUrl":format!("git@github.com:{repo}.git")}}),
    )
}

pub(super) async fn clone_repository(plan: &Value) -> ResultValue {
    let path = Path::new(field(plan, "cwd")?);
    let parent = path.parent().ok_or_else(denied)?;
    let home = parent.parent().ok_or_else(denied)?;
    let failed = || invalid("Unable to clone the public GitHub repository.");
    tokio::fs::create_dir_all(parent)
        .await
        .map_err(|_| failed())?;
    if tokio::fs::canonicalize(parent)
        .await
        .map_err(|_| failed())?
        != tokio::fs::canonicalize(home)
            .await
            .map_err(|_| failed())?
            .join("projects")
    {
        return Err(denied());
    }
    tokio::fs::create_dir(path)
        .await
        .map_err(|_| invalid("Clone destination must be new."))?;
    let mut command = git_command(path);
    command
        .env("GIT_ALLOW_PROTOCOL", "https")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_CEILING_DIRECTORIES", parent)
        .env_remove("GIT_ASKPASS")
        .env_remove("SSH_ASKPASS")
        .env_remove("GIT_CONFIG")
        .args([
            "-c",
            "credential.helper=",
            "-c",
            "http.followRedirects=false",
            "clone",
            "--template=",
            "--no-recurse-submodules",
            "--",
            field(plan, "remoteUrl")?,
            ".",
        ])
        .stdout(Stdio::null());
    let status = tokio::time::timeout(Duration::from_secs(300), command.status()).await;
    if !matches!(status, Ok(Ok(exit)) if exit.success()) {
        let _ = tokio::fs::remove_dir(path).await;
        return Err(failed());
    }
    Ok(plan.clone())
}

#[test]
fn remote_matches_and_current_checkout_are_resolved_before_paging() {
    let rows = "refs/heads/main\0\0\0/repo\0*\nrefs/heads/topic\0\0\0/other\0 \nrefs/remotes/origin/main\0\0\0\0 \nrefs/remotes/origin/HEAD\0refs/remotes/origin/main\0\0\0 \n";
    let first = page(rows, "origin\n", Some("/other"), &json!({"limit":1}));
    assert_eq!(first["totalCount"], 2);
    assert_eq!(first["nextCursor"], 1);
    assert_eq!(first["refs"][0]["name"], "topic");
    assert_eq!(first["refs"][0]["current"], true);
    let remote = page(
        rows,
        "origin\n",
        None,
        &json!({"refKind":"remote","includeMatchingRemoteRefs":true}),
    );
    assert_eq!(remote["totalCount"], 1);
    assert_eq!(remote["refs"][0]["remoteName"], "origin");
    assert_eq!(remote["refs"][0]["isDefault"], true);
}
