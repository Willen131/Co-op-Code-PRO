//! Stage the checkpoint in a private index, including ordinary untracked files.
use super::{CHECKPOINT_MAX_UNTRACKED_FILE_BYTES, isolation_git_config, run_git_nolock};
use crate::VcsError;
use crate::process::{GitOutput, GitRunner};
use crate::scratch_index::{self, ScratchIndexLease, is_symlink_or_reparse};
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::Path;

const MAX_PATHSPEC_CLI_BYTES: usize = 16 * 1024;
const MAX_INDIVIDUAL_OVERSIZED_WARNINGS: usize = 16;

pub(super) async fn stage(
    runner: &GitRunner,
    cwd: &Path,
    lease: &ScratchIndexLease,
    env: &[(&str, String)],
    temp_objdir: &Path,
    warn: fn(&str, u64),
) -> Result<String, VcsError> {
    let iso_cfg = isolation_git_config();
    let oversized = find_oversized_untracked_files(runner, cwd).await?;
    for (path, size) in oversized.iter().take(MAX_INDIVIDUAL_OVERSIZED_WARNINGS) {
        warn(path, *size);
    }
    let excluded_paths: Vec<_> = oversized.into_iter().map(|(path, _)| path).collect();

    // A previous snapshot may have tracked files that the user now ignores.
    // Conversely, Git must keep currently tracked files even when ignored.
    let mut remove = excluded_paths.clone();
    if !lease.was_seeded() {
        let cached = ignored_entries(runner, cwd, env).await?;
        let tracked = ignored_entries(runner, cwd, &[]).await?;
        remove.extend(cached.difference(&tracked).cloned());
        let mut added = Vec::new();
        for path in tracked.difference(&cached) {
            match fs::symlink_metadata(cwd.join(path)) {
                Ok(meta) if meta.is_file() || meta.is_symlink() => added.push(path.clone()),
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(VcsError::io(cwd.join(path), e)),
            }
        }
        stage_paths(
            runner,
            cwd,
            &iso_cfg,
            env,
            &["update-index", "--add"],
            &added,
        )
        .await?;
    }
    if !remove.is_empty() && lease.index_path().exists() {
        let rm = ["rm", "--cached", "--ignore-unmatch", "-f", "-r"];
        stage_paths(runner, cwd, &iso_cfg, env, &rm, &remove).await?;
    }

    let add_args = build_add_pathspec_args(
        &iso_cfg,
        &excluded_paths,
        temp_objdir,
        MAX_PATHSPEC_CLI_BYTES,
    )?;
    run_git_scratch_with_retry(runner, cwd, &add_args, env).await?;

    let mut wt_args = iso_cfg;
    wt_args.push("write-tree".to_string());
    let tree_oid = run_git_scratch_with_retry(runner, cwd, &wt_args, env)
        .await?
        .stdout_str("git write-tree")?
        .trim()
        .to_string();
    if tree_oid.is_empty() {
        return Err(VcsError::CheckpointFailed {
            reason: "git write-tree returned an empty tree oid".to_string(),
        });
    }

    Ok(tree_oid)
}

async fn run_git_scratch_with_retry(
    runner: &GitRunner,
    cwd: &Path,
    args: &[String],
    extra_env: &[(&str, String)],
) -> Result<GitOutput, VcsError> {
    let mut attempt = 0usize;
    loop {
        let out = run_git_nolock(runner, cwd, args, extra_env, true).await?;
        if out.code == Some(0) {
            return Ok(out);
        }
        let stderr = out.stderr_lossy();
        if scratch_index::is_windows_git_lock_contention(&stderr)
            && let Some(delay) = scratch_index::windows_retry_backoff(attempt)
        {
            attempt += 1;
            tokio::time::sleep(delay).await;
            continue;
        }
        return Err(VcsError::GitCommandFailed {
            command: format!("git {}", args.join(" ")),
            code: out.code,
            stderr,
        });
    }
}

async fn find_oversized_untracked_files(
    runner: &GitRunner,
    cwd: &Path,
) -> Result<Vec<(String, u64)>, VcsError> {
    let args = ["ls-files", "--others", "--exclude-standard", "-z"].map(String::from);
    let out = run_git_nolock(runner, cwd, &args, &[], false).await?;
    let mut oversized = Vec::new();
    for raw in out.stdout.split(|&b| b == 0).filter(|s| !s.is_empty()) {
        let meta = match symlink_metadata_raw(cwd, raw) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(VcsError::io(
                    cwd.join(String::from_utf8_lossy(raw).as_ref()),
                    e,
                ));
            }
        };
        if is_symlink_or_reparse(&meta)
            || !meta.is_file()
            || meta.len() <= CHECKPOINT_MAX_UNTRACKED_FILE_BYTES
        {
            continue;
        }
        match std::str::from_utf8(raw) {
            Ok(rel) => oversized.push((rel.to_string(), meta.len())),
            Err(_) => {
                let lossy = String::from_utf8_lossy(raw).into_owned();
                return Err(VcsError::InvalidPath {
                    path: lossy,
                    reason: format!(
                        "untracked file exceeds {CHECKPOINT_MAX_UNTRACKED_FILE_BYTES} bytes and has a non-UTF-8 path"
                    ),
                });
            }
        }
    }
    Ok(oversized)
}

async fn ignored_entries(
    runner: &GitRunner,
    cwd: &Path,
    env: &[(&str, String)],
) -> Result<BTreeSet<String>, VcsError> {
    let args = [
        "ls-files",
        "--cached",
        "--ignored",
        "--exclude-standard",
        "-z",
    ]
    .map(String::from);
    let out = run_git_nolock(runner, cwd, &args, env, false).await?;
    Ok(out
        .stdout_str("ignored checkpoint paths")?
        .split_terminator('\0')
        .map(str::to_owned)
        .collect())
}

async fn stage_paths(
    runner: &GitRunner,
    cwd: &Path,
    iso_cfg: &[String],
    scratch_env: &[(&str, String)],
    command: &[&str],
    paths: &[String],
) -> Result<(), VcsError> {
    for chunk in chunk_paths_by_bytes(paths, MAX_PATHSPEC_CLI_BYTES) {
        let mut args = Vec::with_capacity(1 + iso_cfg.len() + 6 + chunk.len());
        args.push("--literal-pathspecs".to_string());
        args.extend(iso_cfg.iter().cloned());
        args.extend(command.iter().copied().map(String::from));
        args.push("--".into());
        args.extend(chunk.iter().cloned());
        run_git_scratch_with_retry(runner, cwd, &args, scratch_env).await?;
    }
    Ok(())
}

#[cfg(unix)]
fn symlink_metadata_raw(cwd: &Path, raw: &[u8]) -> io::Result<fs::Metadata> {
    use std::os::unix::ffi::OsStrExt;
    fs::symlink_metadata(cwd.join(std::ffi::OsStr::from_bytes(raw)))
}
#[cfg(not(unix))]
fn symlink_metadata_raw(cwd: &Path, raw: &[u8]) -> io::Result<fs::Metadata> {
    let rel = std::str::from_utf8(raw)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-utf8 path"))?;
    fs::symlink_metadata(cwd.join(rel))
}

fn chunk_paths_by_bytes(paths: &[String], max_bytes: usize) -> Vec<&[String]> {
    let (mut chunks, mut start, mut bytes) = (Vec::new(), 0usize, 0usize);
    for (idx, path) in paths.iter().enumerate() {
        let cost = path.len() + 4;
        if idx > start && bytes + cost > max_bytes {
            chunks.push(&paths[start..idx]);
            start = idx;
            bytes = 0;
        }
        bytes += cost;
    }
    if start < paths.len() {
        chunks.push(&paths[start..]);
    }
    chunks
}

fn build_add_pathspec_args(
    iso_cfg: &[String],
    excluded_paths: &[String],
    temp_objdir: &Path,
    max_cli_bytes: usize,
) -> Result<Vec<String>, VcsError> {
    let mut args = iso_cfg.to_vec();
    args.extend(["add".to_string(), "-A".to_string()]);
    if excluded_paths.is_empty() {
        args.extend(["--".to_string(), ".".to_string()]);
        return Ok(args);
    }
    let excludes: Vec<String> = excluded_paths
        .iter()
        .map(|p| format!(":(exclude,literal){p}"))
        .collect();
    let total_bytes: usize = excludes.iter().map(|s| s.len() + 4).sum();
    if total_bytes <= max_cli_bytes {
        args.extend(["--".to_string(), ".".to_string()]);
        args.extend(excludes);
        return Ok(args);
    }
    let spec_file = temp_objdir.join("coop-pathspecs.nul");
    let mut payload = Vec::with_capacity(total_bytes + 4);
    payload.extend_from_slice(b".\0");
    for item in &excludes {
        payload.extend_from_slice(item.as_bytes());
        payload.push(0);
    }
    fs::write(&spec_file, &payload).map_err(|e| VcsError::io(&spec_file, e))?;
    args.extend([
        format!("--pathspec-from-file={}", spec_file.to_string_lossy()),
        "--pathspec-file-nul".to_string(),
    ]);
    Ok(args)
}
