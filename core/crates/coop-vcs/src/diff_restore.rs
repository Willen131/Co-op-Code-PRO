use std::collections::HashMap;
use std::fs;
use std::path::Path;

use crate::error::VcsError;
use crate::process::GitRunner;
use crate::types::{CheckpointDiff, DiffFileKind, DiffFileStat};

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
        "--raw".to_string(),
        "--numstat".to_string(),
        "-z".to_string(),
        "--find-renames".to_string(),
        "--no-color".to_string(),
        "--no-ext-diff".to_string(),
        "--no-textconv".to_string(),
        "--submodule=short".to_string(),
        format!("{from_ref}^{{commit}}"),
        format!("{to_ref}^{{commit}}"),
        "--".to_string(),
    ];
    let out = runner.run_git(cwd, &args, &[], false).await?;
    let raw = out.stdout_str("git diff --raw --numstat -z")?;
    let (files, total_insertions, total_deletions) = parse_raw_numstat_z(raw)?;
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

pub(crate) fn parse_raw_numstat_z(raw: &str) -> Result<(Vec<DiffFileStat>, u64, u64), VcsError> {
    use VcsError::InvalidCheckpointDiff;

    if !raw.is_empty() && !raw.ends_with('\0') {
        return Err(InvalidCheckpointDiff);
    }
    let mut fields = raw.split_terminator('\0').peekable();
    let mut kinds = HashMap::new();
    // Git emits the raw records first. Match both names exactly, including whitespace,
    // so a malformed or missing record cannot shift the statuses of later files.
    while let Some(header) = fields.next_if(|s| s.starts_with(':')) {
        let kind = match header.split_ascii_whitespace().next_back() {
            Some("A") => DiffFileKind::Added,
            Some("D") => DiffFileKind::Deleted,
            Some("M" | "T") => DiffFileKind::Modified,
            Some(code) if code.starts_with('R') => DiffFileKind::Renamed,
            _ => return Err(InvalidCheckpointDiff),
        };
        let old_path = if kind == DiffFileKind::Renamed {
            Some(fields.next().ok_or(InvalidCheckpointDiff)?)
        } else {
            None
        };
        let path = fields.next().ok_or(InvalidCheckpointDiff)?;
        if path.is_empty() || old_path == Some("") || kinds.insert((old_path, path), kind).is_some()
        {
            return Err(InvalidCheckpointDiff);
        }
    }

    let mut files = Vec::with_capacity(kinds.len());
    let mut total_ins = 0u64;
    let mut total_del = 0u64;
    while let Some(row) = fields.next() {
        let (ins, rest) = row.split_once('\t').ok_or(InvalidCheckpointDiff)?;
        let (del, name) = rest.split_once('\t').ok_or(InvalidCheckpointDiff)?;
        // An empty name in -z numstat introduces two separate NUL-delimited names.
        let (old_path, path) = if name.is_empty() {
            let old = fields.next().ok_or(InvalidCheckpointDiff)?;
            (Some(old), fields.next().ok_or(InvalidCheckpointDiff)?)
        } else {
            (None, name)
        };
        let kind = kinds
            .remove(&(old_path, path))
            .ok_or(InvalidCheckpointDiff)?;
        let (insertions, deletions) = if (ins, del) == ("-", "-") {
            (None, None)
        } else {
            let ins = ins.parse().map_err(|_| InvalidCheckpointDiff)?;
            let del = del.parse().map_err(|_| InvalidCheckpointDiff)?;
            total_ins = total_ins.saturating_add(ins);
            total_del = total_del.saturating_add(del);
            (Some(ins), Some(del))
        };
        files.push(DiffFileStat {
            path: path.to_owned(),
            old_path: old_path.map(str::to_owned),
            kind,
            insertions,
            deletions,
            binary: insertions.is_none(),
        });
    }
    if !kinds.is_empty() {
        return Err(InvalidCheckpointDiff);
    }
    Ok((files, total_ins, total_del))
}

pub(crate) async fn resolve_checkpoint(
    runner: &GitRunner,
    cwd: &Path,
    checkpoint_ref: &str,
) -> Result<String, VcsError> {
    let valid = checkpoint_ref
        .strip_prefix("refs/coop/orchestration-v2/checkpoints/")
        .and_then(|path| path.split_once("/ordinal/"))
        .is_some_and(|(key, ordinal)| {
            !key.is_empty()
                && key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                && ordinal.parse::<u64>().is_ok()
        });
    if !valid {
        return Err(VcsError::RefNotFound {
            ref_name: checkpoint_ref.into(),
        });
    }
    let root = runner
        .run_git(
            cwd,
            &["rev-parse".into(), "--show-toplevel".into()],
            &[],
            false,
        )
        .await?;
    let root = Path::new(
        root.stdout_str("worktree root")?
            .trim_end_matches(['\r', '\n']),
    );
    if fs::canonicalize(root).map_err(|e| VcsError::io(root, e))?
        != fs::canonicalize(cwd).map_err(|e| VcsError::io(cwd, e))?
    {
        return Err(VcsError::InvalidPath {
            path: cwd.display().to_string(),
            reason: "checkpoint restore requires the checkout root".into(),
        });
    }
    runner
        .rev_parse_opt(cwd, &format!("{checkpoint_ref}^{{commit}}"), &[])
        .await?
        .ok_or_else(|| VcsError::RefNotFound {
            ref_name: checkpoint_ref.to_string(),
        })
}

pub(crate) async fn restore_checkpoint(
    runner: &GitRunner,
    cwd: &Path,
    checkpoint_ref: &str,
    allowed: Option<&(dyn Fn(&str) -> bool + Sync)>,
) -> Result<(), VcsError> {
    let commit_oid = resolve_checkpoint(runner, cwd, checkpoint_ref).await?;

    let plan = plan_targeted_restore(runner, cwd, &commit_oid, allowed.is_some()).await;
    if let Some(check) = allowed
        && !plan
            .as_ref()
            .is_some_and(|(tracked, other)| tracked.iter().chain(other).all(|path| check(path)))
    {
        return Err(VcsError::InvalidPath {
            path: cwd.display().to_string(),
            reason: "Cannot safely restore all checkpoint paths".into(),
        });
    }
    if let Some((tracked, untracked)) = plan {
        if !tracked.is_empty() {
            let mut args = vec![
                "--literal-pathspecs".into(),
                "restore".into(),
                format!("--source={commit_oid}"),
                "--worktree".into(),
                "--staged".into(),
                "--".into(),
            ];
            args.extend_from_slice(&tracked);
            runner.run_git(cwd, &args, &[], false).await?;
        }
        if !untracked.is_empty() {
            let mut args = vec![
                "--literal-pathspecs".into(),
                "clean".into(),
                "-fd".into(),
                "--".into(),
            ];
            args.extend(untracked);
            runner.run_git(cwd, &args, &[], false).await?;
        }
        if allowed.is_some() {
            // Leave the index outside the validated paths intact.
            if !tracked.is_empty() {
                let mut args = vec![
                    "--literal-pathspecs".into(),
                    "reset".into(),
                    "--quiet".into(),
                    "--".into(),
                ];
                args.extend(tracked);
                runner.run_git(cwd, &args, &[], false).await?;
            }
            return Ok(());
        }
        return reset_index(runner, cwd).await;
    }

    // Reuse the transactional rewind so a fallback never runs clean on the live tree.
    let engine = crate::VcsEngine {
        runner: runner.clone(),
    };
    let root = std::path::absolute(cwd).map_err(|e| VcsError::io(cwd, e))?;
    let mut plan = engine
        .prepare_rewind_at(&root, checkpoint_ref, commit_oid)
        .await?;
    if let Err(error) = plan.apply() {
        plan.compensate()?;
        return Err(error);
    }
    plan.commit();
    Ok(())
}

pub(crate) fn omitted_artifact(cwd: &Path, path: &str) -> Result<bool, VcsError> {
    let file = cwd.join(path);
    let info = match fs::symlink_metadata(&file) {
        Ok(info) => info,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(VcsError::io(file, e)),
    };
    Ok(!crate::scratch_index::is_symlink_or_reparse(&info)
        && info.is_file()
        && info.len() > crate::checkpoint::CHECKPOINT_MAX_UNTRACKED_FILE_BYTES)
}

pub(crate) async fn plan_targeted_restore(
    runner: &GitRunner,
    cwd: &Path,
    oid: &str,
    restricted: bool,
) -> Option<(Vec<String>, Vec<String>)> {
    let config = runner
        .run_git(
            cwd,
            &[
                "config".into(),
                "--bool".into(),
                "core.sparseCheckout".into(),
            ],
            &[],
            true,
        )
        .await
        .ok()?;
    if config.code != Some(1) && config.stdout_str("sparse").ok()?.trim() != "false" {
        return None;
    }
    let mut tracked = std::collections::BTreeSet::new();
    let mut others = Vec::new();
    let mut protected = Vec::new();
    for args in [
        vec![
            "diff",
            "--cached",
            "--raw",
            "--no-renames",
            "--no-ext-diff",
            "-z",
            oid,
            "--",
        ],
        vec!["diff-files", "--raw", "--no-renames", "-z", "--"],
        vec!["ls-files", "--others", "--exclude-standard", "-z"],
    ] {
        let raw = args[0] != "ls-files";
        let args = args.into_iter().map(String::from).collect::<Vec<_>>();
        let output = runner.run_git(cwd, &args, &[], false).await.ok()?;
        let mut records = output
            .stdout_str("restore plan")
            .ok()?
            .split_terminator('\0');
        while let Some(record) = records.next() {
            let path = if raw {
                let modes = record.strip_prefix(':')?;
                if modes
                    .split_whitespace()
                    .take(2)
                    .any(|mode| mode == "160000")
                    || (restricted && modes.split_whitespace().take(2).any(|m| m == "120000"))
                    || !matches!(modes.chars().last(), Some('A' | 'D' | 'M'))
                {
                    return None;
                }
                records.next()?
            } else {
                record
            };
            if raw {
                tracked.insert(path.to_owned());
            } else if omitted_artifact(cwd, path).ok()? {
                protected.push(path.to_owned());
            } else if !tracked.contains(path) {
                others.push(path.to_owned());
            }
            if tracked.len() + others.len() + protected.len() > 512 {
                return None;
            }
        }
    }
    let mut names = std::collections::BTreeSet::new();
    let mut bytes = 0;
    for path in tracked.iter().chain(&others).chain(&protected) {
        bytes += path.len() + 3;
        let folded = path.to_lowercase();
        if bytes > 24000
            || folded.split('/').any(|part| {
                matches!(
                    part,
                    "" | "." | ".." | ".git" | ".gitignore" | ".gitattributes" | ".gitmodules"
                )
            })
            || !names.insert(folded)
            || cwd.join(path).is_dir()
        {
            return None;
        }
    }
    if names.iter().any(|name| {
        name.match_indices('/')
            .any(|(i, _)| names.contains(&name[..i]))
    }) {
        return None;
    }
    Some((tracked.into_iter().collect(), others))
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
