use crate::random_hex;
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub(crate) fn git_command(root: &Path) -> tokio::process::Command {
    let mut command = coop_process_guard::silent_tokio_command("git");
    #[cfg(windows)]
    command.args(["-c", "core.longpaths=true"]);
    command
        .arg("-C")
        .arg(root)
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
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
    let timeout = if matches!(
        args.first().copied(),
        Some("fetch" | "worktree" | "submodule" | "checkout")
    ) {
        Duration::from_secs(300)
    } else {
        Duration::from_secs(30)
    };
    git_with_stdin(root, args, None, timeout).await
}

async fn drain_stderr(mut pipe: impl tokio::io::AsyncRead + Unpin) -> std::io::Result<Vec<u8>> {
    let mut prefix = Vec::new();
    (&mut pipe).take(16 * 1024).read_to_end(&mut prefix).await?;
    tokio::io::copy(&mut pipe, &mut tokio::io::sink()).await?;
    Ok(prefix)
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
        let mut output = Vec::new();
        const LIMIT: u64 = 8 * 1024 * 1024;
        let out_pipe = child.stdout.take().ok_or_else(failed)?;
        let err_pipe = child.stderr.take().ok_or_else(failed)?;
        let stdin = child.stdin.take();
        let (_, stderr, _) = tokio::try_join!(
            async {
                if let (Some(input), Some(mut pipe)) = (stdin_bytes, stdin) {
                    pipe.write_all(input).await?;
                    pipe.shutdown().await?;
                }
                Ok(())
            },
            drain_stderr(err_pipe),
            async {
                out_pipe.take(LIMIT + 1).read_to_end(&mut output).await?;
                if output.len() as u64 > LIMIT {
                    return Err(std::io::Error::other("Git output too large"));
                }
                Ok(())
            }
        )
        .map_err(|_| failed())?;
        if !child.wait().await.map_err(|_| failed())?.success() {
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

#[tokio::test]
async fn stderr_drains_past_diagnostic_limit() -> std::io::Result<()> {
    let (mut writer, reader) = tokio::io::duplex(4096);
    let input = vec![b'x'; 512 * 1024];
    let (_, prefix) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::try_join!(
            async {
                writer.write_all(&input).await?;
                writer.shutdown().await
            },
            drain_stderr(reader)
        )
    })
    .await??;
    assert_eq!(prefix, &input[..16 * 1024]);
    Ok(())
}

#[cfg(windows)]
#[test]
fn git_enables_long_paths_per_command() {
    let cmd = git_command(Path::new("."));
    assert!(
        cmd.as_std()
            .get_args()
            .any(|arg| arg == "core.longpaths=true")
    );
}

pub(crate) async fn checkout(
    home: &Path,
    directory: &Path,
    branch: &str,
    base: &str,
    start_from_origin: bool,
) -> Result<(String, String, bool), &'static str> {
    checkout_with_config(home, directory, branch, base, start_from_origin, true).await
}

/// External workers cannot opt into repository setup or implicit network fetches.
pub(crate) async fn direct_checkout(
    home: &Path,
    directory: &Path,
    branch: &str,
) -> Result<(String, String, bool), &'static str> {
    checkout_with_config(home, directory, branch, "HEAD", false, false).await
}

async fn checkout_with_config(
    home: &Path,
    directory: &Path,
    branch: &str,
    base: &str,
    start_from_origin: bool,
    use_project_config: bool,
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
    if !use_project_config {
        add_checkout(directory, dest, branch, sha, true, false)
            .await
            .map_err(|_| "Could not create the direct worktree.")?;
        return Ok((dest.to_owned(), sha.to_owned(), false));
    }
    let project_cfg = coop_vcs::load_coop_project_config(directory, Some(sha))
        .ok()
        .flatten()
        .or_else(|| {
            coop_vcs::load_coop_project_config(directory, None)
                .ok()
                .flatten()
        });
    let sparse_patterns = project_cfg
        .as_ref()
        .and_then(|cfg| cfg.worktree_sparse_patterns_path.as_deref())
        .and_then(|rel| {
            coop_vcs::load_sparse_patterns_from_ref(directory, sha, rel)
                .ok()
                .flatten()
        });
    add_checkout(
        directory,
        dest,
        branch,
        sha,
        true,
        sparse_patterns.is_some(),
    )
    .await
    .map_err(|_| "Could not create the new worktree and branch.")?;
    if let Some(patterns) = sparse_patterns {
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
            coop_vcs::WorktreeSubmodules::Recursive => {
                &["submodule", "update", "--init", "--recursive"]
            }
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

/// Reserve the destination and create the branch separately so a failed add
/// cannot make an existing same-tip branch look like one we own.
pub(crate) async fn add_checkout(
    directory: &Path,
    dest: &str,
    branch: &str,
    sha: &str,
    create_branch: bool,
    sparse: bool,
) -> Result<(), &'static str> {
    tokio::fs::create_dir(dest)
        .await
        .map_err(|_| "Worktree destination is unavailable.")?;
    if create_branch
        && let Err(err) = git(directory, &["branch", "--no-track", "--", branch, sha]).await
    {
        if let Err(error) = tokio::fs::remove_dir(dest).await {
            tracing::warn!(%error, "Could not remove empty worktree reservation");
        }
        return Err(err);
    }
    let mut args = vec!["-c", "submodule.recurse=false", "worktree", "add"];
    if sparse {
        args.push("--no-checkout");
    }
    args.extend(["--", dest, branch]);
    if let Err(err) = git_with_stdin(directory, &args, None, Duration::from_secs(300)).await {
        remove_checkout(directory, dest).await;
        if create_branch {
            remove_branch(directory, branch, sha).await;
        }
        return Err(err);
    }
    Ok(())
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
    remove_checkout(directory, dest).await;
    remove_branch(directory, branch, sha).await;
}

async fn remove_checkout(directory: &Path, dest: &str) {
    use coop_server_runtime::coop_sandbox::cleanup::{RemovalRetryPolicy, remove_dir_with_retry};
    let target = Path::new(dest);
    if git(directory, &["worktree", "remove", "--force", "--", dest])
        .await
        .is_err()
        && target.exists()
        && let Err(error) = remove_dir_with_retry(target, RemovalRetryPolicy::default()).await
    {
        tracing::warn!(?error, "Could not remove failed checkout");
    }
}

async fn remove_branch(directory: &Path, branch: &str, sha: &str) {
    let reference = format!("refs/heads/{branch}");
    if git(
        directory,
        &["update-ref", "--no-deref", "-d", &reference, sha],
    )
    .await
    .is_err()
    {
        tracing::warn!(%reference, "Could not remove failed checkout branch at original tip");
    }
}

#[tokio::test]
async fn failed_add_removes_only_its_own_branch_and_checkout()
-> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("coop-add-{}", random_hex(12)));
    let repo = root.join("repo");
    std::fs::create_dir_all(&repo)?;
    git(&repo, &["init", "-b", "main"]).await?;
    git(&repo, &["config", "user.name", "Test"]).await?;
    git(&repo, &["config", "user.email", "test@example.invalid"]).await?;
    std::fs::write(repo.join(".gitattributes"), b"file filter=blocked\n")?;
    std::fs::write(repo.join("file"), b"data")?;
    git(&repo, &["add", "."]).await?;
    git(&repo, &["commit", "-m", "base"]).await?;
    let head = git(&repo, &["rev-parse", "HEAD"]).await?;
    let sha = head.trim();
    let target = root.join("checkout");
    let dest = target.to_str().ok_or("invalid path")?;
    git(&repo, &["config", "filter.blocked.required", "true"]).await?;
    git(&repo, &["config", "filter.blocked.smudge", "exit 1"]).await?;
    assert!(
        add_checkout(&repo, dest, "topic", sha, true, false)
            .await
            .is_err()
    );
    assert!(!target.exists());
    assert!(
        git(&repo, &["show-ref", "--verify", "refs/heads/topic"])
            .await
            .is_err()
    );
    assert_eq!(git(&repo, &["worktree", "list"]).await?.lines().count(), 1);
    git(&repo, &["branch", "topic", sha]).await?;
    for create in [true, false] {
        assert!(
            add_checkout(&repo, dest, "topic", sha, create, false)
                .await
                .is_err()
        );
        assert!(!target.exists());
        assert_eq!(git(&repo, &["rev-parse", "refs/heads/topic"]).await?, head);
    }
    git(&repo, &["config", "--remove-section", "filter.blocked"]).await?;
    add_checkout(&repo, dest, "fresh", sha, true, false).await?;
    assert_eq!(std::fs::read(target.join("file"))?, b"data");
    assert!(
        add_checkout(&repo, dest, "other", sha, true, false)
            .await
            .is_err()
    );
    assert_eq!(std::fs::read(target.join("file"))?, b"data");
    rollback(&repo, dest, "fresh", sha).await;
    std::fs::remove_dir_all(root)?;
    Ok(())
}
