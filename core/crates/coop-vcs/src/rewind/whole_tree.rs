use super::{Path, Result, VcsError, diff_restore, invalid};
use crate::process::GitRunner;
use std::collections::BTreeSet;

/// Enumerate both sides, including deleted/staged paths and untracked additions.
/// Only regular files can be compensated by the byte-and-permission snapshots.
pub(super) async fn paths(
    runner: &GitRunner,
    cwd: &Path,
    oid: &str,
) -> Result<(Vec<String>, Vec<String>)> {
    let mut tracked = BTreeSet::new();
    let mut target_only = BTreeSet::new();
    for args in [
        vec!["ls-files", "--stage", "-z"],
        vec!["ls-tree", "-r", "-z", oid],
    ] {
        let target = args[0] == "ls-tree";
        let args = args.into_iter().map(String::from).collect::<Vec<_>>();
        let output = runner.run_git(cwd, &args, &[], false).await?;
        for entry in output.stdout_str("rewind tree")?.split_terminator('\0') {
            let (fields, path) = entry
                .split_once('\t')
                .ok_or_else(|| invalid(cwd, "invalid tree entry"))?;
            if !matches!(fields.split_whitespace().next(), Some("100644" | "100755")) {
                return Err(invalid(cwd, "rewind requires regular files"));
            }
            if tracked.insert(path.to_owned()) && target {
                target_only.insert(path.to_owned());
            }
        }
    }
    let mut untracked = Vec::new();
    let args = ["ls-files", "--others", "--exclude-standard", "-z"].map(String::from);
    let output = runner.run_git(cwd, &args, &[], false).await?;
    for path in output
        .stdout_str("rewind additions")?
        .split_terminator('\0')
    {
        if !diff_restore::omitted_artifact(cwd, path)? {
            target_only.remove(path);
            if !tracked.contains(path) {
                untracked.push(path.to_owned());
            }
        }
    }
    let mut folded = BTreeSet::new();
    for path in tracked.iter().chain(&untracked) {
        let name = path.to_lowercase();
        if name
            .split('/')
            .any(|s| matches!(s, "" | "." | ".." | ".git"))
            || cfg!(windows) && name.contains([':', '\\'])
            || !folded.insert(name)
        {
            return Err(VcsError::InvalidPath {
                path: path.clone(),
                reason: "ambiguous rewind path".into(),
            });
        }
    }
    if folded.iter().any(|name| {
        name.match_indices('/')
            .any(|(i, _)| folded.contains(&name[..i]))
    }) {
        return Err(invalid(cwd, "rewind file and directory conflict"));
    }
    // Existing target-only files absent from the visible, size-limited list
    // are protected. Do not enumerate ignored build directories.
    for path in target_only {
        let file = cwd.join(path);
        // A dangling link still occupies the destination. On Unix, a file in
        // an ancestor slot reports ENOTDIR before the snapshot walk reaches it.
        match std::fs::symlink_metadata(&file) {
            Ok(_) => return Err(invalid(&file, "rewind would overwrite a protected file")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotADirectory => {
                return Err(invalid(&file, "rewind path blocked by file"));
            }
            Err(e) => return Err(VcsError::io(&file, e)),
        }
    }
    Ok((tracked.into_iter().collect(), untracked))
}
