//! Collect branch and working tree status for VCS responses and subscriptions.
use super::*;
use coop_scm::ForgeDriver;
use coop_vcs::WorkspaceStatus;
use std::collections::BTreeMap;

fn provider(url: &str) -> Option<Value> {
    let drivers: [&dyn ForgeDriver; 7] = [
        &coop_scm::github::GitHubForgeDriver,
        &coop_scm::gitlab::GitLabForgeDriver,
        &coop_scm::bitbucket::BitbucketForgeDriver,
        &coop_scm::azure::AzureDevOpsForgeDriver,
        &coop_scm::gitcafe::GitCafeForgeDriver,
        &coop_scm::forgejo::ForgejoForgeDriver,
        &coop_scm::cursor_origin::CursorOriginForgeDriver,
    ];
    drivers.iter().find_map(|driver|{
        let remote=driver.recognize_remote(url)?;
        Some(json!({"kind":driver.kind(),"name":driver.display_name(),"baseUrl":format!("https://{}",remote.host)}))
    })
}

fn numstat(raw: &str) -> BTreeMap<String, (u64, u64)> {
    let mut stats = BTreeMap::new();
    let mut rows = raw.split_terminator('\0');
    while let Some(row) = rows.next() {
        let mut fields = row.splitn(3, '\t');
        let (Some(plus), Some(minus), Some(mut name)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if name.is_empty() {
            let _old = rows.next();
            let Some(new) = rows.next() else { break };
            name = new;
        }
        stats.insert(
            name.into(),
            (plus.parse().unwrap_or(0), minus.parse().unwrap_or(0)),
        );
    }
    stats
}

async fn working_tree(dir: &Path, status: &WorkspaceStatus) -> RpcResult<Value> {
    let mut stats = if status.entries.iter().any(|e| !e.untracked) {
        let base = if status.head_oid.is_some() {
            "HEAD"
        } else {
            "--cached"
        };
        numstat(
            &git::run(
                dir,
                &[
                    "diff",
                    "--no-ext-diff",
                    "--no-textconv",
                    "-M",
                    "--numstat",
                    "-z",
                    base,
                    "--",
                ],
            )
            .await?,
        )
    } else {
        BTreeMap::new()
    };
    for entry in &status.entries {
        stats.entry(entry.rel_path.clone()).or_default();
    }
    let mut insertions = 0;
    let mut deletions = 0;
    let files: Vec<_> = stats
        .into_iter()
        .map(|(path, (add, del))| {
            insertions += add;
            deletions += del;
            json!({"path":path,"insertions":add,"deletions":del})
        })
        .collect();
    Ok(
        json!({"rootPath":git::display(dir),"files":files,"insertions":insertions,"deletions":deletions}),
    )
}

pub(super) async fn snapshot(
    root: Option<&Path>,
    branch_only: bool,
    include_remote: bool,
) -> RpcResult<Value> {
    if branch_only {
        let name = match root {
            Some(dir) => refs::branch(dir).await?,
            None => None,
        };
        return Ok(json!({"refName":name,"isRepo":root.is_some()}));
    }
    let mut local = json!({"isRepo":false,"hasPrimaryRemote":false,"isDefaultRef":false,"refName":null,
        "hasWorkingTreeChanges":false,"workingTree":{"files":[],"insertions":0,"deletions":0}});
    let mut remote = json!({"hasUpstream":false,"aheadCount":0,"behindCount":0,"pr":null});
    if let Some(dir) = root {
        let (status, default, remotes) = tokio::try_join!(
            flight::status(dir),
            refs::default_branch(dir),
            git::run(dir, &["remote", "-v"])
        )?;
        let is_default = status.branch.as_deref().is_some_and(|name| {
            default
                .as_ref()
                .map_or(matches!(name, "main" | "master"), |d| name == d)
        });
        local = json!({"isRepo":true,"hasPrimaryRemote":!remotes.is_empty(),"isDefaultRef":is_default,
            "refName":status.branch,"hasWorkingTreeChanges":status.is_dirty(),"workingTree":working_tree(dir,&status).await?});
        if let Some(info) = remotes
            .lines()
            .filter_map(|row| {
                let (name, url) = row.split_once('\t')?;
                Some((name != "origin", provider(url.strip_suffix(" (fetch)")?)?))
            })
            .min_by_key(|(other, _)| *other)
            .map(|(_, info)| info)
        {
            local["sourceControlProvider"] = info
        }
        remote = json!({"hasUpstream":status.upstream.is_some(),"aheadCount":status.ahead,"behindCount":status.behind,"pr":null});
        if include_remote
            && let Some(branch) = status.branch.as_deref()
            && (!is_default || status.upstream.is_some())
            && let Some(repo) = remotes.lines().find_map(|line| {
                let url = line.strip_prefix("origin\t")?.strip_suffix(" (fetch)")?;
                crate::forge_rpc::routes::recognize(url)
            })
        {
            remote["pr"] = Box::pin(pr::current(&repo, branch)).await;
        }
        if !is_default
            && status.head_oid.is_some()
            && let Some(base) = default
            && let Some(count) = git::try_run(
                dir,
                &["rev-list", "--count", &format!("refs/heads/{base}..HEAD")],
            )
            .await?
            && let Ok(ahead) = count.trim().parse::<u64>()
        {
            remote["aheadOfDefaultCount"] = json!(ahead);
            if status.upstream.is_none() {
                remote["aheadCount"] = json!(ahead)
            }
        }
    }
    Ok(json!({"_tag":"snapshot","local":local,"remote":remote}))
}

pub(super) async fn combined(root: Option<&Path>, include_remote: bool) -> RpcResult<Value> {
    let mut snapshot = snapshot(root, false, include_remote).await?;
    let mut local = snapshot["local"].take();
    if let (Some(fields), Value::Object(remote)) =
        (local.as_object_mut(), snapshot["remote"].take())
    {
        fields.extend(remote)
    }
    Ok(local)
}
