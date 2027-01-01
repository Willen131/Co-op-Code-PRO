use super::*;
use coop_scm::{ForgeDriver, github::GitHubForgeDriver};
use std::process::Stdio;
use tokio::io::AsyncReadExt;

fn name(v: &str) -> RpcResult<&str> {
    if v.is_empty()
        || v.starts_with(['.', '-'])
        || v.ends_with('.')
        || v.contains("..")
        || !v
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err(bad("invalid repository name"));
    }
    Ok(v)
}

fn repository(v: &str) -> RpcResult<(&str, &str)> {
    let (owner, repo) = v
        .split_once('/')
        .ok_or_else(|| bad("expected owner/repository"))?;
    Ok((name(owner)?, name(repo)?))
}

async fn api(path: &str, params: &[&str]) -> RpcResult<Value> {
    let _slot = git::LIMIT.acquire().await.map_err(|_| unavailable())?;
    let mut cmd = coop_process_guard::silent_tokio_command("gh");
    cmd.args(["api", "--hostname", "github.com", path])
        .args(params)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn().map_err(|_| unavailable())?;
    tokio::time::timeout(Duration::from_secs(40), async {
        let mut data = Vec::new();
        child
            .stdout
            .take()
            .ok_or_else(unavailable)?
            .take(2_097_153)
            .read_to_end(&mut data)
            .await
            .map_err(|_| unavailable())?;
        if data.len() > 2_097_152 || !child.wait().await.map_err(|_| unavailable())?.success() {
            return Err(unavailable());
        }
        serde_json::from_slice(&data).map_err(|_| unavailable())
    })
    .await
    .map_err(|_| unavailable())?
}

fn info(raw: &Value, expected: &str) -> RpcResult<Value> {
    let full = required(raw, "full_name")?;
    repository(full)?;
    if !full.eq_ignore_ascii_case(expected) {
        return Err(denied());
    }
    Ok(
        json!({"provider":"github","nameWithOwner":full,"url":format!("https://github.com/{full}"),
        "sshUrl":format!("git@github.com:{full}.git")}),
    )
}

pub(super) async fn lookup(p: &Value) -> RpcResult<Value> {
    if required(p, "provider")? != "github" {
        return Err(bad("unsupported repository host"));
    }
    let full = required(p, "repository")?;
    repository(full)?;
    info(&api(&format!("repos/{full}"), &[]).await?, full)
}

pub(super) async fn publish(dir: &Path, p: &Value) -> RpcResult<Value> {
    if required(p, "provider")? != "github" {
        return Err(bad("unsupported repository host"));
    }
    let visibility = match required(p, "visibility")? {
        "private" => "private=true",
        "public" => "private=false",
        _ => return Err(bad("invalid visibility")),
    };
    let remote = name(p["remoteName"].as_str().unwrap_or("origin"))?;
    let protocol = p["protocol"].as_str().unwrap_or("auto");
    if !matches!(protocol, "https" | "ssh" | "auto") {
        return Err(bad("invalid protocol"));
    }
    if git::run(dir, &["remote"])
        .await?
        .lines()
        .any(|v| v == remote)
    {
        return Err(bad("remote already exists"));
    }
    let branch = refs::branch(dir)
        .await?
        .ok_or_else(|| bad("detached HEAD"))?;
    let has_commit = git::try_run(dir, &["rev-parse", "--verify", "--quiet", "HEAD"])
        .await?
        .is_some();
    let requested = required(p, "repository")?;
    if requested.contains('/') {
        repository(requested)?;
    } else {
        name(requested)?;
    }
    let user = api("user", &[]).await?;
    let login = name(required(&user, "login")?)?;
    let (owner, repo) = requested.split_once('/').unwrap_or((login, requested));
    let endpoint = if owner.eq_ignore_ascii_case(login) {
        "user/repos".into()
    } else {
        format!("orgs/{owner}/repos")
    };
    let created = api(
        &endpoint,
        &[
            "-X",
            "POST",
            "-f",
            &format!("name={repo}"),
            "-F",
            visibility,
        ],
    )
    .await?;
    let full = format!("{owner}/{repo}");
    let repository = info(&created, &full)?;
    let url = if protocol == "ssh" {
        format!("git@github.com:{full}.git")
    } else {
        format!("https://github.com/{full}.git")
    };
    git::run(dir, &["remote", "add", "--", remote, &url]).await?;
    if has_commit {
        let spec = format!("refs/heads/{branch}:refs/heads/{branch}");
        git::run(dir, &["push", "--set-upstream", "--", remote, &spec]).await?;
    }
    Ok(
        json!({"repository":repository,"remoteName":remote,"remoteUrl":url,"branch":branch,
        "status":if has_commit{"pushed"}else{"remote_added"}}),
    )
}

fn reference(remote: &str, value: &str) -> RpcResult<(String, u64)> {
    let repo = GitHubForgeDriver
        .recognize_remote(remote)
        .filter(|r| r.host == "github.com")
        .ok_or_else(denied)?;
    let full = format!("{}/{}", repo.owner, repo.repo);
    repository(&full)?;
    let n = if let Some((r, n)) = GitHubForgeDriver.parse_change_request_url(value) {
        if r.host != repo.host
            || !r.owner.eq_ignore_ascii_case(&repo.owner)
            || !r.repo.eq_ignore_ascii_case(&repo.repo)
        {
            return Err(denied());
        }
        n
    } else {
        value
            .strip_prefix('#')
            .unwrap_or(value)
            .parse::<u64>()
            .map_err(|_| bad("invalid pull request number"))?
    };
    if n == 0 || n > i32::MAX as u64 {
        return Err(bad("invalid pull request number"));
    }
    Ok((full, n))
}

fn resolved(raw: &Value, full: &str, n: u64) -> RpcResult<Value> {
    let url = required(raw, "html_url")?;
    if raw["number"] != n
        || !url.eq_ignore_ascii_case(&format!("https://github.com/{full}/pull/{n}"))
    {
        return Err(denied());
    }
    let state = match raw["state"].as_str() {
        Some("open") => "open",
        Some("closed") if raw["merged_at"].is_string() => "merged",
        Some("closed") => "closed",
        _ => return Err(unavailable()),
    };
    Ok(
        json!({"number":n,"title":required(raw,"title")?,"url":url,"baseBranch":required(&raw["base"],"ref")?,
        "headBranch":required(&raw["head"],"ref")?,"state":state}),
    )
}

async fn pull(dir: &Path, p: &Value) -> RpcResult<(Value, Value)> {
    let remote = git::run(dir, &["remote", "get-url", "origin"]).await?;
    let (full, n) = reference(remote.trim(), required(p, "reference")?)?;
    let raw = api(&format!("repos/{full}/pulls/{n}"), &[]).await?;
    Ok((resolved(&raw, &full, n)?, raw))
}

pub(super) async fn resolve(dir: &Path, p: &Value) -> RpcResult<Value> {
    Ok(json!({"pullRequest":pull(dir,p).await?.0}))
}

pub(super) async fn prepare(db: &Arc<SqliteKernel>, home: &Path, p: &Value) -> RpcResult<Value> {
    let mode = required(p, "mode")?;
    if !matches!(mode, "local" | "worktree") {
        return Err(bad("invalid PR thread mode"));
    }
    let ws = git::authorize(db, Path::new(required(p, "cwd")?)).await?;
    let dir = ws.repo.ok_or_else(denied)?;
    let _guard = locks::repository(&dir).await?.write_owned().await;
    let (pr, raw) = pull(&dir, p).await?;
    materialize(db, &dir, home, mode, &pr, required(&raw["head"], "sha")?).await
}

pub(super) async fn materialize(
    db: &Arc<SqliteKernel>,
    dir: &Path,
    home: &Path,
    mode: &str,
    pr: &Value,
    sha: &str,
) -> RpcResult<Value> {
    if !matches!(sha.len(), 40 | 64) || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad("invalid PR head"));
    }
    let n = pr["number"].as_u64().ok_or_else(unavailable)?;
    let refspec = format!("refs/pull/{n}/head");
    git::run(
        dir,
        &[
            "fetch",
            "--no-tags",
            "--no-recurse-submodules",
            "origin",
            &refspec,
        ],
    )
    .await?;
    if review::revision(dir, "FETCH_HEAD").await? != sha {
        return Err(bad("pull request changed during fetch"));
    }
    let branch = format!("coop/pr-{n}-{}", &sha[..8]);
    let local = format!("refs/heads/{branch}");
    let exists = git::try_run(dir, &["show-ref", "--verify", "--quiet", &local])
        .await?
        .is_some();
    if exists && review::revision(dir, &local).await? != sha {
        return Err(bad("local review branch has diverged"));
    }
    let target = if mode == "worktree" {
        let settings = crate::ws_rpc_settings::SettingsStore::open(home).snapshot();
        let parent = crate::workspace_roots::primary_worktrees_root(home, &settings)
            .map_err(|_| denied())?;
        tokio::fs::create_dir_all(&parent)
            .await
            .map_err(|_| unavailable())?;
        let managed = crate::workspace_roots::managed_worktree_roots(home, &settings);
        let records = git::worktree_porcelain_records(dir).await?;
        let branch_tag = format!("branch {local}");
        let known = records
            .iter()
            .find(|fields| fields.iter().any(|tag| tag == &branch_tag));
        if let Some(fields) = known {
            let path = fields
                .first()
                .and_then(|s| s.strip_prefix("worktree "))
                .ok_or_else(denied)?;
            let target = git::checked_directory(Path::new(path))?;
            if !managed
                .iter()
                .any(|root| crate::workspace_roots::path_within(&target, root))
            {
                return Err(denied());
            }
            git::verify_linked(dir, &target).await?;
            target
        } else {
            let repo_dir_name = dir
                .file_name()
                .and_then(|s| s.to_str())
                .map(|s| {
                    s.chars()
                        .map(|c| {
                            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                                c
                            } else {
                                '-'
                            }
                        })
                        .take(48)
                        .collect::<String>()
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| String::from("repo"));
            let repo_parent = parent.join(repo_dir_name);
            tokio::fs::create_dir_all(&repo_parent)
                .await
                .map_err(|_| unavailable())?;
            let target = repo_parent.join(format!("pr-{n}-{}", crate::auth::random_hex(10)));
            let path = git::display(&target);
            crate::scheduled::worktree::add_checkout(dir, &path, &branch, sha, !exists, false)
                .await
                .map_err(|_| unavailable())?;
            target
        }
    } else {
        if !git::run(dir, &["status", "--porcelain", "-z"])
            .await?
            .is_empty()
        {
            return Err(bad("local checkout contains edits"));
        }
        locks::ensure_idle(db, dir).await?;
        if exists {
            git::run(dir, &["switch", "--no-guess", "--", &branch]).await?;
        } else {
            git::run(dir, &["switch", "-c", &branch, "--", sha]).await?;
        }
        dir.to_owned()
    };
    let clean = git::run(&target, &["status", "--porcelain", "-z"])
        .await?
        .is_empty();
    let exact = clean && review::revision(&target, "HEAD").await? == sha;
    let _ = CHANGES.send(dir.to_owned());
    Ok(
        json!({"pullRequest":pr,"branch":branch,"worktreePath":(mode=="worktree").then(||git::display(&target)),"isOnPullRequestHead":exact}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_responses_and_references_must_match_the_requested_repository() -> RpcResult<()> {
        let remote = "git@github.com:owner/repo.git";
        let url = "https://github.com/owner/repo/pull/7";
        let (full, n) = reference(remote, url)?;
        assert_eq!(reference(remote, "#7")?, (full.clone(), n));
        assert!(reference(remote, "https://github.com/another/repo/pull/7").is_err());
        let data = json!({"full_name":full});
        assert_eq!(info(&data, &full)?["sshUrl"], remote);
        assert!(info(&data, "another/repo").is_err());
        let pr = json!({"html_url":url,"number":7,"state":"closed","merged_at":"2026-10-11T00:00:00Z",
            "title":"Test","head":{"ref":"feature"},"base":{"ref":"main"}});
        let result = resolved(&pr, &full, n)?;
        assert_eq!(result["state"], "merged");
        assert_eq!(result["headBranch"], "feature");
        assert!(resolved(&pr, &full, 9).is_err());
        Ok(())
    }
}
