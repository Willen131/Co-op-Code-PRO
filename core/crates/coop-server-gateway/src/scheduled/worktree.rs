use crate::random_hex;
use sha2::{Digest, Sha256};
use std::{path::{Path, PathBuf}, process::Stdio, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub(crate) fn git_command(root: &Path) -> tokio::process::Command {
    let mut command = coop_process_guard::silent_tokio_command("git");
    command
        .arg("-C")
        .arg(root)
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=",
            "-c",
            "protocol.ext.allow=never",
            "-c",
            "safe.bareRepository=explicit",
        ])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_QUARANTINE_PATH",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
    ] {
        command.env_remove(key);
    }
    command
}

pub(crate) async fn git(root: &Path, args: &[&str]) -> Result<String, &'static str> {
    let timeout = if matches!(args.first().copied(), Some("fetch" | "worktree" | "submodule" | "checkout")) {
        Duration::from_secs(300)
    } else {
        Duration::from_secs(30)
    };
    git_with_stdin(root, args, None, timeout).await
}

async fn git_with_stdin(
    root: &Path,
    args: &[&str],
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
) -> Result<String, &'static str> {
    let failed = || "Git operation failed.";
    let mut cmd = git_command(root);
    if stdin_bytes.is_some() {
        cmd.stdin(Stdio::piped());
    }
    let mut child = cmd.args(args).spawn().map_err(|_| failed())?;
    tokio::time::timeout(timeout, async {
        if let Some(input) = stdin_bytes
            && let Some(mut pipe) = child.stdin.take()
        {
            pipe.write_all(input).await.map_err(|_| failed())?;
            pipe.shutdown().await.map_err(|_| failed())?;
        }
        let mut output = Vec::new();
        let mut stderr = Vec::new();
        const LIMIT: u64 = 8 * 1024 * 1024;
        let out_pipe = child.stdout.take().ok_or_else(failed)?;
        let mut limited_out = out_pipe.take(LIMIT + 1);
        let mut err_pipe = child.stderr.take();
        let (out_res, ()) = tokio::join!(
            limited_out.read_to_end(&mut output),
            async {
                if let Some(pipe) = err_pipe.as_mut() {
                    let _ = pipe.take(16 * 1024).read_to_end(&mut stderr).await;
                }
            }
        );
        out_res.map_err(|_| failed())?;
        if output.len() as u64 > LIMIT || !child.wait().await.map_err(|_| failed())?.success() {
            if !stderr.is_empty() {
                tracing::debug!(
                    stderr = %String::from_utf8_lossy(&stderr).trim(),
                    args = ?args,
                    "git worktree command failed"
                );
            }
            return Err(failed());
        }
        String::from_utf8(output).map_err(|_| failed())
    })
    .await
    .map_err(|_| failed())?
}

pub(crate) async fn checkout(
    home: &Path,
    directory: &Path,
    branch: &str,
    base: &str,
    start_from_origin: bool,
) -> Result<(String, String, bool), &'static str> {
    if base.starts_with('-') || base.contains(':') {
        return Err("Invalid base ref.");
    }
    let remote = start_from_origin
        && git(directory, &["remote"])
            .await?
            .lines()
            .any(|v| v == "origin");
    let reference = if remote {
        let name = base
            .strip_prefix("refs/remotes/origin/")
            .or_else(|| base.strip_prefix("origin/"))
            .unwrap_or(base);
        git(
            directory,
            &["check-ref-format", &format!("refs/heads/{name}")],
        )
        .await?;
        git(
            directory,
            &[
                "fetch",
                "--no-tags",
                "--no-recurse-submodules",
                "--no-write-fetch-head",
                "origin",
                &format!("+refs/heads/{name}:refs/remotes/origin/{name}"),
            ],
        )
        .await?;
        format!("refs/remotes/origin/{name}")
    } else {
        base.to_owned()
    };
    let sha = git(
        directory,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{reference}^{{commit}}"),
        ],
    )
    .await?;
    let sha = sha.trim();
    let settings = crate::ws_rpc_settings::SettingsStore::open(home).snapshot();
    let parent = crate::workspace_roots::primary_worktrees_root(home, &settings)?;
    tokio::fs::create_dir_all(&parent)
        .await
        .map_err(|_| "Invalid worktree directory.")?;
    let path = allocate_worktree_path(&parent, directory, branch).await?;
    let dest = path.to_str().ok_or("Invalid worktree directory.")?;
    let project_cfg = coop_vcs::load_coop_project_config(directory, Some(sha))
        .ok()
        .flatten()
        .or_else(|| coop_vcs::load_coop_project_config(directory, None).ok().flatten());
    let sparse_patterns = project_cfg
        .as_ref()
        .and_then(|cfg| cfg.worktree_sparse_patterns_path.as_deref())
        .and_then(|rel| coop_vcs::load_sparse_patterns_from_ref(directory, sha, rel).ok().flatten());
    if let Some(patterns) = sparse_patterns {
        git(
            directory,
            &["worktree", "add", "--no-checkout", "-b", branch, "--", dest, sha],
        )
        .await
        .map_err(|_| "Could not create the new worktree and branch.")?;
        let sparse_ok = async {
            git(&path, &["sparse-checkout", "init", "--no-cone"]).await?;
            git_with_stdin(
                &path,
                &["sparse-checkout", "set", "--no-cone", "--stdin"],
                Some(patterns.as_bytes()),
                Duration::from_secs(60),
            )
            .await?;
            git(&path, &["checkout"]).await
        }
        .await;
        if sparse_ok.is_err() {
            rollback(directory, dest, branch, sha).await;
            return Err("Could not apply worktree sparse checkout patterns.");
        }
    } else {
        git(
            directory,
            &["worktree", "add", "-b", branch, "--", dest, sha],
        )
        .await
        .map_err(|_| "Could not create the new worktree and branch.")?;
    }
    let submodules = project_cfg
        .as_ref()
        .and_then(|cfg| cfg.worktree_submodules)
        .or_else(|| {
            settings["worktreeSubmodules"]
                .as_str()
                .and_then(coop_vcs::WorktreeSubmodules::parse)
        });
    if let Some(mode) = submodules
        && !matches!(mode, coop_vcs::WorktreeSubmodules::None)
    {
        let args: &[&str] = match mode {
            coop_vcs::WorktreeSubmodules::Recursive => &["submodule", "update", "--init", "--recursive"],
            coop_vcs::WorktreeSubmodules::TopLevel => &["submodule", "update", "--init"],
            coop_vcs::WorktreeSubmodules::None => &[],
        };
        if !args.is_empty() && git(&path, args).await.is_err() {
            rollback(directory, dest, branch, sha).await;
            return Err("Could not initialize worktree submodules.");
        }
    }
    Ok((dest.to_owned(), sha.to_owned(), remote))
}

async fn allocate_worktree_path(
    parent: &Path,
    directory: &Path,
    branch: &str,
) -> Result<PathBuf, &'static str> {
    let sanitize = |raw: &str, max_len: usize, fallback: &str| -> String {
        let mut out = String::new();
        for ch in raw.chars() {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                out.push(ch);
            } else if !out.ends_with('-') && !out.is_empty() {
                out.push('-');
            }
            if out.len() >= max_len {
                break;
            }
        }
        let trimmed = out.trim_matches(['-', '_']);
        if trimmed.is_empty() {
            fallback.to_owned()
        } else {
            trimmed.to_owned()
        }
    };
    let repo_name = directory
        .file_name()
        .and_then(|s| s.to_str())
        .map(|s| sanitize(s, 48, "repo"))
        .unwrap_or_else(|| String::from("repo"));
    let repo_dir = parent.join(repo_name);
    tokio::fs::create_dir_all(&repo_dir)
        .await
        .map_err(|_| "Invalid worktree directory.")?;
    let common_key = coop_vcs::resolve_git_dir_layout(directory)
        .ok()
        .and_then(|l| crate::workspace_roots::canonical_key(&l.common_dir))
        .unwrap_or_else(|| directory.display().to_string());
    let digest = format!("{:x}", Sha256::digest(format!("{common_key}\0{branch}")));
    let prefix = sanitize(branch, 23, "wt");
    let base = format!("{prefix}-{}", &digest[..16]);
    let first = repo_dir.join(&base);
    if !first.exists() {
        return Ok(first);
    }
    for n in 2..=32u32 {
        let candidate = repo_dir.join(format!("{base}-{n}"));
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Ok(repo_dir.join(format!("{prefix}-{}", random_hex(8))))
}

pub(crate) async fn rollback(directory: &Path, dest: &str, branch: &str, sha: &str) {
    use coop_server_runtime::coop_sandbox::cleanup::{RemovalRetryPolicy, remove_dir_with_retry};
    let removed = git(directory, &["worktree", "remove", "--force", "--", dest])
        .await
        .is_ok();
    let target = Path::new(dest);
    if !removed && target.exists() {
        let _ = remove_dir_with_retry(target, RemovalRetryPolicy::default()).await;
        let _ = git(directory, &["worktree", "prune"]).await;
    } else if target.exists() {
        let _ = remove_dir_with_retry(target, RemovalRetryPolicy::default()).await;
    }
    let _ = git(
        directory,
        &["update-ref", "-d", &format!("refs/heads/{branch}"), sha],
    )
    .await;
}
