//! Execute guarded, workspace-scoped Git operations.
use super::*;
use std::process::Stdio;
use tokio::{io::AsyncReadExt, process::Command, sync::Semaphore};

pub(super) static LIMIT: Semaphore = Semaphore::const_new(8);
const MAX_BYTES: u64 = 16 * 1024 * 1024;

async fn probe(kind: &str, label: &str, exe: &str, implemented: Option<bool>) -> Value {
    let mut cmd = Command::new(exe);
    if exe == "git" {
        cmd.args(["-c", "core.hooksPath=/dev/null"])
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_NO_LAZY_FETCH", "1");
    }
    cmd.arg("--version")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GLAB_CHECK_UPDATE", "false")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    let version = tokio::time::timeout(Duration::from_secs(5), async {
        let _slot = LIMIT.acquire().await.ok()?;
        let mut child = cmd.spawn().ok()?;
        let mut buf = String::new();
        child
            .stdout
            .take()?
            .take(8000)
            .read_to_string(&mut buf)
            .await
            .ok()?;
        if !child.wait().await.ok()?.success() {
            return None;
        }
        buf.lines()
            .map(str::trim)
            .find(|s| !s.is_empty())
            .map(String::from)
    })
    .await
    .ok()
    .flatten();
    let none = json!({"_tag":"None"});
    let mut item = json!({
        "kind":kind,"label":label,"executable":exe,
        "status":if version.is_some(){"available"}else{"missing"},
        "version":version.map(|v|json!({"_tag":"Some","value":v})).unwrap_or_else(||none.clone()),
        "installHint":format!("Install {label} and add {exe} to PATH."),"detail":none
    });
    if let Some(enabled) = implemented {
        item["implemented"] = json!(enabled)
    } else {
        item["auth"] = json!({"status":"unknown","account":none,"host":none,"detail":none})
    }
    item
}

pub(super) async fn discover() -> Value {
    let (git, jj, github, gitlab) = tokio::join!(
        probe("git", "Git", "git", Some(true)),
        probe("jj", "Jujutsu", "jj", Some(false)),
        probe("github", "GitHub", "gh", None),
        probe("gitlab", "GitLab", "glab", None)
    );
    json!({"versionControlSystems":[git,jj],"sourceControlProviders":[github,gitlab]})
}

pub(super) async fn try_run(cwd: &Path, args: &[&str]) -> RpcResult<Option<String>> {
    try_index(cwd, args, None).await
}

pub(super) async fn try_index(
    cwd: &Path,
    args: &[&str],
    index: Option<&Path>,
) -> RpcResult<Option<String>> {
    execute(cwd, args, index, false).await
}

async fn execute(
    cwd: &Path,
    args: &[&str],
    index: Option<&Path>,
    strict: bool,
) -> RpcResult<Option<String>> {
    let _slot = LIMIT.acquire().await.map_err(|_| unavailable())?;
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(cwd).args([
        "-c",
        "core.fsmonitor=false",
        "-c",
        "protocol.ext.allow=never",
        "-c",
        "safe.bareRepository=explicit",
        "-c",
        "core.longpaths=true",
    ]);
    cmd.args(["-c", "core.hooksPath=/dev/null"]);
    cmd.args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .stdout(Stdio::piped())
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
        cmd.env_remove(key);
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1");
    if let Some(path) = index {
        cmd.env("GIT_INDEX_FILE", path);
    }
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    let mut child = cmd.spawn().map_err(|_| unavailable())?;
    tokio::time::timeout(Duration::from_secs(30), async {
        let mut buf = Vec::new();
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(unavailable)?
            .take(MAX_BYTES + 1);
        let mut stderr = child.stderr.take().ok_or_else(unavailable)?;
        let mut detail = Vec::new();
        tokio::try_join!(
            async {
                stdout
                    .read_to_end(&mut buf)
                    .await
                    .map_err(|_| unavailable())?;
                if buf.len() as u64 > MAX_BYTES {
                    return Err(GatewayError::PayloadTooLarge {
                        max_bytes: MAX_BYTES as usize,
                    });
                }
                Ok::<_, GatewayError>(())
            },
            async {
                (&mut stderr)
                    .take(16 * 1024)
                    .read_to_end(&mut detail)
                    .await
                    .map_err(|_| unavailable())?;
                tokio::io::copy(&mut stderr, &mut tokio::io::sink())
                    .await
                    .map_err(|_| unavailable())
            }
        )?;
        if !child.wait().await.map_err(|_| unavailable())?.success() {
            if strict {
                // Porcelain push reports the rejection reason on stdout.
                if args.first() == Some(&"push") {
                    for line in buf.split(|byte| *byte == b'\n').filter(|line| line.starts_with(b"!\t")) {
                        let left = (16 * 1024usize).saturating_sub(detail.len());
                        if left <= 1 { break; }
                        detail.push(b'\n');
                        detail.extend_from_slice(&line[..line.len().min(left-1)]);
                    }
                }
                let message = String::from_utf8_lossy(&detail);
                let message = message.trim();
                if !message.is_empty() {
                    return Err(GatewayError::ServiceUnavailable {
                        reason: redact_git_error(message),
                    });
                }
            }
            return Ok(None);
        }
        Ok(Some(String::from_utf8(buf).map_err(|_| unavailable())?))
    })
    .await
    .map_err(|_| unavailable())?
}

fn redact_git_error(message: &str) -> String {
    static AUTH: LazyLock<Option<regex::Regex>> = LazyLock::new(||
        regex::Regex::new(r"(?i)(https?://)[^/\s@]+@").ok()
    );
    match AUTH.as_ref() {
        Some(pattern) => pattern.replace_all(message,"$1").into_owned(),
        None => "Git operation failed".into(),
    }
}

pub(super) async fn run(cwd: &Path, args: &[&str]) -> RpcResult<String> {
    execute(cwd, args, None, true)
        .await?
        .ok_or_else(unavailable)
}

pub(super) struct Workspace {
    pub cwd: PathBuf,
    pub repo: Option<PathBuf>,
}

fn canonical_dir(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let dir = path.canonicalize().ok()?;
    (dir.parent().is_some() && dir.is_dir()).then_some(dir)
}

pub(super) fn checked_directory(path: &Path) -> RpcResult<PathBuf> {
    if path.components().any(|part| {
        matches!(part, std::path::Component::ParentDir)
            || part.as_os_str().eq_ignore_ascii_case(".git")
    }) {
        return Err(denied());
    }
    #[cfg(windows)]
    if !matches!(path.components().next(),Some(std::path::Component::Prefix(prefix))
        if matches!(prefix.kind(),std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
    {
        return Err(denied());
    }
    let real = canonical_dir(path).ok_or_else(denied)?;
    if real
        .components()
        .any(|part| part.as_os_str().eq_ignore_ascii_case(".git"))
    {
        return Err(denied());
    }
    Ok(real)
}

pub(super) fn display(path: &Path) -> String {
    let raw = path.to_string_lossy();
    #[cfg(windows)]
    if let Some(local) = raw.strip_prefix(r"\\?\")
        && local.as_bytes().get(1) == Some(&b':')
    {
        return local.to_owned();
    }
    raw.into_owned()
}

fn registered(sqlite: &SqliteKernel, cwd: &Path) -> RpcResult<(Workspace, Option<PathBuf>)> {
    let projects = sqlite
        .read(|db| {
            let mut stmt = db.prepare(
                "SELECT workspace_root FROM projection_projects WHERE deleted_at IS NULL",
            )?;
            Ok(stmt
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .map_err(|_| denied())?;
    let cwd = checked_directory(cwd)?;
    for path in projects {
        let Some(project) = canonical_dir(Path::new(&path)) else {
            continue;
        };
        if !cwd.starts_with(&project) {
            continue;
        }
        let repo = cwd
            .ancestors()
            .take_while(|p| p.starts_with(&project))
            .find(|p| p.join(".git").exists())
            .map(Path::to_owned);
        if let Some(root) = &repo
            && !coop_vcs::has_git_root_marker(root)
        {
            continue;
        }
        return Ok((Workspace { cwd, repo }, None));
    }
    let linked = sqlite
        .read(|db| {
            let mut stmt = db.prepare(
                "SELECT DISTINCT p.workspace_root, json_extract(t.payload_json,'$.worktreePath')
             FROM orchestration_v2_projection_threads t
             JOIN projection_projects p ON p.project_id=t.project_id
             WHERE t.deleted_at IS NULL AND p.deleted_at IS NULL
               AND json_type(t.payload_json,'$.worktreePath')='text'",
            )?;
            let pairs =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            Ok(pairs.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .map_err(|_| denied())?;
    for (project, path) in linked {
        let Some(target) = canonical_dir(Path::new(&path)) else {
            continue;
        };
        if !cwd.starts_with(&target) {
            continue;
        }
        let Some(owner) = canonical_dir(Path::new(&project)) else {
            continue;
        };
        if coop_vcs::has_git_root_marker(&owner) {
            return Ok((
                Workspace {
                    cwd,
                    repo: Some(target),
                },
                Some(owner),
            ));
        }
    }
    Err(denied())
}

pub(super) async fn authorize(sqlite: &Arc<SqliteKernel>, cwd: &Path) -> RpcResult<Workspace> {
    let db = sqlite.clone();
    let path = cwd.to_owned();
    let (workspace, owner) = tokio::task::spawn_blocking(move || registered(&db, &path))
        .await
        .map_err(|_| denied())??;
    if let (Some(project), Some(target)) = (owner, workspace.repo.as_deref()) {
        verify_linked(&project, target).await?;
    }
    if let Some(root) = &workspace.repo {
        let actual = run(root, &["rev-parse", "--show-toplevel"]).await?;
        if canonical_dir(Path::new(actual.trim_end())).as_ref() != Some(root) {
            return Err(denied());
        }
    }
    Ok(workspace)
}

fn control_file(file: &Path) -> RpcResult<String> {
    let meta = file.symlink_metadata().map_err(|_| denied())?;
    if !meta.is_file() || meta.len() > 8192 || file.canonicalize().ok().as_deref() != Some(file) {
        return Err(denied());
    }
    std::fs::read_to_string(file).map_err(|_| denied())
}

pub(super) async fn worktree_porcelain_records(dir: &Path) -> RpcResult<Vec<Vec<String>>> {
    flight::worktrees(dir).await
}

pub(super) async fn read_worktrees(dir: &Path) -> RpcResult<Vec<Vec<String>>> {
    if let Some(nul_output) = try_run(dir, &["worktree", "list", "--porcelain", "-z"]).await? {
        return Ok(crate::workspace_roots::parse_worktree_porcelain_nul(
            &nul_output,
        ));
    }
    let line_output = run(dir, &["worktree", "list", "--porcelain"]).await?;
    Ok(crate::workspace_roots::parse_worktree_porcelain_lines(
        &line_output,
    ))
}

pub(super) async fn verify_linked(dir: &Path, target: &Path) -> RpcResult<PathBuf> {
    let marker = target.join(".git");
    if dir.starts_with(target) || !marker.is_file() || marker.is_symlink() {
        return Err(denied());
    }
    let records = worktree_porcelain_records(dir).await?;
    let known = records.iter().skip(1).any(|fields| {
        let Some(path) = fields.first().and_then(|v| v.strip_prefix("worktree ")) else {
            return false;
        };
        canonical_dir(Path::new(path)).as_deref() == Some(target)
    });
    if !known {
        return Err(denied());
    }
    let common = run(
        dir,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .await?;
    let root = canonical_dir(Path::new(common.trim_end())).ok_or_else(denied)?;
    let text = control_file(&marker)?;
    let gitdir = text
        .trim_end()
        .strip_prefix("gitdir: ")
        .ok_or_else(denied)?;
    let admin = canonical_dir(&target.join(gitdir)).ok_or_else(denied)?;
    if admin.parent() != Some(root.join("worktrees").as_path()) {
        return Err(denied());
    }
    let common = control_file(&admin.join("commondir"))?;
    if canonical_dir(&admin.join(common.trim_end())).as_deref() != Some(root.as_path()) {
        return Err(denied());
    }
    let backlink = control_file(&admin.join("gitdir"))?;
    if admin.join(backlink.trim_end()).canonicalize().ok().as_ref() != Some(&marker) {
        return Err(denied());
    }
    Ok(admin)
}

pub(super) async fn remove_worktree(
    dir: &Path, input: &Value, expected: &Path, db: Arc<SqliteKernel>,
) -> RpcResult<PathBuf> {
    let path = Path::new(required(input, "path")?);
    let target = checked_directory(path)?;
    if target != expected || !crate::workspace_roots::same_path(path, &target) {
        return Err(denied());
    }
    let admin = verify_linked(dir, &target).await?;
    if admin.join("locked").try_exists().map_err(|_| denied())? {
        return Err(bad("worktree is locked"));
    }
    let checkout = target.clone();
    if tokio::task::spawn_blocking(move || super::has_active_worktree_thread(&db, &checkout))
        .await.map_err(|_| unavailable())??
    {
        return Err(bad("Worktree is still in use by an active thread"));
    }
    let force = flag(input, "force")?;
    let mut args = vec!["worktree", "remove"];
    if force {
        args.push("--force")
    }
    let name = display(&target);
    args.extend(["--", &name]);
    // Git may refuse a newly locked or replaced checkout after our preflight.
    // A recursive filesystem fallback would bypass that last ownership check.
    run(dir, &args).await?;
    Ok(target)
}

#[cfg(test)]
mod worktree_porcelain_tests {
    use crate::workspace_roots::{parse_worktree_porcelain_lines, parse_worktree_porcelain_nul};

    #[test]
    fn parses_nul_and_newline_porcelain_worktree_records_equivalently() {
        let nul_sample = concat!(
            "worktree /repo/my project\0HEAD 1111\0branch refs/heads/main\0\0",
            "worktree /repo/.worktrees/wt 1\0HEAD 2222\0branch refs/heads/feat\0\0",
            "worktree /repo/.worktrees/wt2\0HEAD 3333\0detached\0\0",
        );
        let lf_sample = concat!(
            "worktree /repo/my project\nHEAD 1111\nbranch refs/heads/main\n\n",
            "worktree /repo/.worktrees/wt 1\nHEAD 2222\nbranch refs/heads/feat\n\n",
            "worktree /repo/.worktrees/wt2\nHEAD 3333\ndetached\n",
        );
        let crlf_sample = lf_sample.replace('\n', "\r\n");

        let expected = vec![
            vec![
                "worktree /repo/my project".to_owned(),
                "HEAD 1111".to_owned(),
                "branch refs/heads/main".to_owned(),
            ],
            vec![
                "worktree /repo/.worktrees/wt 1".to_owned(),
                "HEAD 2222".to_owned(),
                "branch refs/heads/feat".to_owned(),
            ],
            vec![
                "worktree /repo/.worktrees/wt2".to_owned(),
                "HEAD 3333".to_owned(),
                "detached".to_owned(),
            ],
        ];

        assert_eq!(parse_worktree_porcelain_nul(nul_sample), expected);
        assert_eq!(parse_worktree_porcelain_lines(lf_sample), expected);
        assert_eq!(parse_worktree_porcelain_lines(&crlf_sample), expected);
        assert_eq!(parse_worktree_porcelain_nul("").len(), 0);
        assert_eq!(parse_worktree_porcelain_lines("\n\r\n").len(), 0);
    }
}
