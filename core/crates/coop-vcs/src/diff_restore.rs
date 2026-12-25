use std::fs;
use std::path::Path;

use crate::error::VcsError;
use crate::process::GitRunner;
use crate::types::{CheckpointDiff, DiffFileStat};

pub(crate) async fn diff_checkpoints(
    runner: &GitRunner,
    cwd: &Path,
    from_ref: &str,
    to_ref: &str,
) -> Result<CheckpointDiff, VcsError> {
    let args = vec![
        "-c".to_string(),
        "diff.relative=false".to_string(),
        "-c".to_string(),
        "diff.suppressBlankEmpty=false".to_string(),
        "diff".to_string(),
        "--numstat".to_string(),
        "-z".to_string(),
        "--no-color".to_string(),
        "--no-ext-diff".to_string(),
        "--no-textconv".to_string(),
        "--submodule=short".to_string(),
        format!("{from_ref}^{{commit}}"),
        format!("{to_ref}^{{commit}}"),
    ];
    let out = runner.run_git(cwd, &args, &[], false).await?;
    let raw = out.stdout_str("git diff --numstat -z")?;
    let (files, total_insertions, total_deletions) = parse_numstat_z(raw);
    Ok(CheckpointDiff {
        from_ref: from_ref.to_string(),
        to_ref: to_ref.to_string(),
        files,
        total_insertions,
        total_deletions,
        // Retain empty field for wire compatibility without duplicating parsed `files`.
        raw_numstat: String::new(),
    })
}

pub(crate) fn parse_numstat_z(raw: &str) -> (Vec<DiffFileStat>, u64, u64) {
    let mut files = Vec::new();
    let mut total_ins = 0u64;
    let mut total_del = 0u64;
    let tokens: Vec<&str> = raw.split('\0').collect();
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i];
        i += 1;
        if tok.is_empty() {
            continue;
        }
        let mut parts = tok.splitn(3, '\t');
        let (Some(ins_s), Some(del_s), Some(path_s)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let binary = ins_s == "-" || del_s == "-";
        let insertions = if binary { None } else { ins_s.parse::<u64>().ok() };
        let deletions = if binary { None } else { del_s.parse::<u64>().ok() };
        if let Some(n) = insertions {
            total_ins = total_ins.saturating_add(n);
        }
        if let Some(n) = deletions {
            total_del = total_del.saturating_add(n);
        }
        let (old_path, path) = if path_s.is_empty() {
            let old = tokens.get(i).copied().unwrap_or("");
            let new = tokens.get(i + 1).copied().unwrap_or("");
            i += 2;
            (Some(old.to_string()), new.to_string())
        } else {
            (None, path_s.to_string())
        };
        files.push(DiffFileStat {
            path,
            old_path,
            insertions,
            deletions,
            binary,
        });
    }
    (files, total_ins, total_del)
}

pub(crate) async fn restore_checkpoint(
    runner: &GitRunner,
    cwd: &Path,
    checkpoint_ref: &str,
) -> Result<(), VcsError> {
    let valid = checkpoint_ref
        .strip_prefix("refs/coop/orchestration-v2/checkpoints/")
        .and_then(|path| path.split_once("/ordinal/"))
        .is_some_and(|(key, ordinal)| {
            !key.is_empty()
                && key.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                && ordinal.parse::<u64>().is_ok()
        });
    if !valid {
        return Err(VcsError::RefNotFound { ref_name: checkpoint_ref.into() });
    }
    let root = runner.run_git(cwd, &["rev-parse".into(), "--show-toplevel".into()], &[], false).await?;
    let root = Path::new(root.stdout_str("worktree root")?.trim_end_matches(['\r','\n']));
    if fs::canonicalize(root).map_err(|e| VcsError::io(root,e))?
        != fs::canonicalize(cwd).map_err(|e| VcsError::io(cwd,e))?
    {
        return Err(VcsError::InvalidPath {
            path: cwd.display().to_string(),
            reason: "checkpoint restore requires the checkout root".into(),
        });
    }
    let commit_oid = runner
        .rev_parse_opt(cwd, &format!("{checkpoint_ref}^{{commit}}"), &[])
        .await?
        .ok_or_else(|| VcsError::RefNotFound {
            ref_name: checkpoint_ref.to_string(),
        })?;

    let ls_args = vec![
        "ls-files".to_string(),
        "--cached".to_string(),
        format!("--with-tree={commit_oid}"),
        "-z".to_string(),
        "--".to_string(),
        ".".to_string(),
    ];
    let tracked = runner.run_git(cwd, &ls_args, &[], false).await?;

    if !tracked.stdout.is_empty() {
        let sparse_args = vec![
            "config".to_string(),
            "--bool".to_string(),
            "core.sparseCheckout".to_string(),
        ];
        let sparse_out = runner.run_git(cwd, &sparse_args, &[], true).await?;
        let sparse = sparse_out
            .stdout_str("sparseCheckout")
            .map(|s| s.trim() == "true")
            .unwrap_or(false);

        let mut restore_args = vec![
            "restore".to_string(),
            "--source".to_string(),
            commit_oid,
            "--worktree".to_string(),
            "--staged".to_string(),
        ];
        if !sparse {
            restore_args.push("--ignore-skip-worktree-bits".to_string());
        }
        restore_args.extend(["--".to_string(), ".".to_string()]);
        runner.run_git(cwd, &restore_args, &[], false).await?;
    }

    fs::create_dir_all(cwd).map_err(|e| VcsError::io(cwd, e))?;

    let clean_args = vec![
        "clean".to_string(),
        "-fd".to_string(),
        "--".to_string(),
        ".".to_string(),
    ];
    let clean_env = [("LC_ALL", "C".to_string())];
    let mut cleaned = runner.run_git(cwd, &clean_args, &clean_env, true).await?;

    let mut pass = 1usize;
    while cleaned.code == Some(0) {
        let (removing, removing_dot_slash) = {
            let stdout = cleaned.stdout_str("git clean")?;
            (has_removing_line(stdout), has_removing_dot_slash(stdout))
        };
        if !removing || removing_dot_slash {
            break;
        }
        if pass < 4 {
            pass += 1;
            cleaned = runner.run_git(cwd, &clean_args, &clean_env, true).await?;
            continue;
        }
        let check_args = vec![
            "clean".to_string(),
            "-dn".to_string(),
            "--".to_string(),
            ".".to_string(),
        ];
        let remaining = runner.run_git(cwd, &check_args, &clean_env, false).await?;
        let rem_out = remaining.stdout_str("git clean -dn")?;
        if rem_out.lines().any(|l| l.starts_with("Would remove ")) {
            reset_index(runner, cwd).await?;
            return Err(VcsError::GitCommandFailed {
                command: "git clean -fd -- .".to_string(),
                code: Some(0),
                stderr: "Could not clean the checkpoint workspace: untracked files remain."
                    .to_string(),
            });
        }
        break;
    }

    if cleaned.code != Some(0) {
        let stderr = cleaned.stderr_lossy();
        let emptied = cleaned.code == Some(1)
            && stderr.starts_with("warning: failed to remove ./:")
            && !stderr.contains('\n')
            && fs::read_dir(cwd).map(|mut it| it.next().is_none()).unwrap_or(false);
        if !emptied {
            reset_index(runner, cwd).await?;
            return Err(VcsError::GitCommandFailed {
                command: "git clean -fd -- .".to_string(),
                code: cleaned.code,
                stderr,
            });
        }
    }

    reset_index(runner, cwd).await
}

async fn reset_index(runner: &GitRunner, cwd: &Path) -> Result<(), VcsError> {
    fs::create_dir_all(cwd).map_err(|e| VcsError::io(cwd, e))?;
    let args = vec![
        "reset".to_string(),
        "--quiet".to_string(),
        "--".to_string(),
        ".".to_string(),
    ];
    runner.run_git(cwd, &args, &[], false).await?;
    Ok(())
}

fn has_removing_line(stdout: &str) -> bool {
    stdout.lines().any(|l| l.starts_with("Removing "))
}

fn has_removing_dot_slash(stdout: &str) -> bool {
    stdout.lines().any(|l| l.trim_end_matches('\r') == "Removing ./")
}
