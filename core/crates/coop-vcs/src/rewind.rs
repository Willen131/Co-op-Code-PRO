//! A checkpoint is a filtered Git tree. Compensation needs the original bytes,
//! including CRLF, unstaged edits, untracked files and the worktree's own index.
use crate::{
    VcsEngine, VcsError, checkpoint::unique_token, diff_restore,
    scratch_index::is_symlink_or_reparse,
};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

mod replace;
mod whole_tree;

type Result<T> = std::result::Result<T, VcsError>;

fn invalid(path: &Path, reason: &str) -> VcsError {
    VcsError::InvalidPath {
        path: path.display().to_string(),
        reason: reason.into(),
    }
}

struct IndexLock(PathBuf);
impl Drop for IndexLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[derive(PartialEq)]
struct Contents {
    hash: [u8; 32],
    permissions: fs::Permissions,
}

// Reject reparse points in the entire path, including parents of absent files.
fn inspect(root: &Path, relative: &Path) -> Result<Option<Contents>> {
    let mut path = root.to_owned();
    for component in relative.components() {
        let std::path::Component::Normal(name) = component else {
            return Err(invalid(relative, "unsafe rewind path"));
        };
        path.push(name);
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(VcsError::io(path, e)),
        };
        if is_symlink_or_reparse(&meta) || (!meta.is_dir() && !meta.is_file()) {
            return Err(invalid(&path, "unsafe rewind entry"));
        }
        if meta.is_file() {
            if path != root.join(relative) {
                return Err(invalid(&path, "rewind path blocked by file"));
            }
            let mut hash = Sha256::new();
            let mut file = fs::File::open(&path).map_err(|e| VcsError::io(&path, e))?;
            io::copy(&mut file, &mut hash).map_err(|e| VcsError::io(&path, e))?;
            return Ok(Some(Contents {
                hash: hash.finalize().into(),
                permissions: meta.permissions(),
            }));
        }
    }
    Err(invalid(&path, "rewind would replace a directory"))
}

struct Change {
    root: PathBuf,
    relative: PathBuf,
    backup: PathBuf,
    incoming: PathBuf,
    before: Option<Contents>,
    after: Option<Contents>,
}

impl Change {
    fn snapshot(root: &Path, relative: &Path, directory: &Path, key: &Path) -> Result<Self> {
        let before = inspect(root, relative)?;
        let backup = directory.join("before").join(key);
        if before.is_some() {
            copy(&root.join(relative), &backup)?;
            if inspect(&directory.join("before"), key)? != before {
                return Err(invalid(&backup, "pre-rewind backup verification failed"));
            }
        }
        Ok(Self {
            root: root.into(),
            relative: relative.into(),
            backup,
            incoming: directory.join("after").join(key),
            before,
            after: None,
        })
    }

    fn replace(&self, undo: bool, created: &mut Vec<PathBuf>, directory: &Path) -> Result<()> {
        let (expected, desired, source) = if undo {
            (&self.after, &self.before, &self.backup)
        } else {
            (&self.before, &self.after, &self.incoming)
        };
        let path = self.root.join(&self.relative);
        // Neither an edited staging file nor a damaged backup is safe to install.
        let staged = [(&self.backup, &self.before), (&self.incoming, &self.after)];
        for (file, contents) in staged.into_iter().take(if undo { 1 } else { 2 }) {
            if contents.is_some()
                && inspect(
                    directory,
                    file.strip_prefix(directory)
                        .map_err(|_| invalid(file, "invalid staging path"))?,
                )? != *contents
            {
                return Err(invalid(file, "rewind staging file changed"));
            }
        }
        if inspect(&self.root, &self.relative)? != *expected {
            return Err(invalid(&path, "file changed during rewind"));
        }
        if desired.is_some() && !undo && expected.is_none() {
            let mut parent = self.root.clone();
            for part in self
                .relative
                .parent()
                .into_iter()
                .flat_map(Path::components)
            {
                parent.push(part);
                match fs::create_dir(&parent) {
                    Ok(()) => created.push(parent.clone()),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(VcsError::io(parent, e)),
                }
            }
        }
        replace::install(
            &path,
            expected.as_ref(),
            desired
                .as_ref()
                .map(|contents| (source.as_path(), contents)),
        )
    }
}

fn copy(from: &Path, to: &Path) -> Result<()> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent).map_err(|e| VcsError::io(parent, e))?;
    }
    fs::copy(from, to).map_err(|e| VcsError::io(to, e))?;
    Ok(())
}

/// Holds the Git write lock from preflight to the durable rollback result.
/// An abandoned future compensates synchronously. On conflict the recovery
/// directory stays intact and the newer user edit wins.
#[must_use]
pub struct PreparedRewind {
    _lock: IndexLock,
    directory: PathBuf,
    changes: Vec<Change>,
    applied: usize,
    created: Vec<PathBuf>,
    retain: bool,
}

impl PreparedRewind {
    pub fn apply(&mut self) -> Result<()> {
        for change in &self.changes[self.applied..] {
            change.replace(false, &mut self.created, &self.directory)?;
            self.applied += 1;
        }
        Ok(())
    }

    pub fn commit(mut self) {
        self.applied = 0;
        self.created.clear();
    }

    pub fn compensate(mut self) -> Result<()> {
        self.undo()
    }

    fn undo(&mut self) -> Result<()> {
        while self.applied > 0 {
            self.applied -= 1;
            if self.changes[self.applied]
                .replace(true, &mut self.created, &self.directory)
                .is_err()
            {
                self.retain = true;
            }
        }
        for directory in self.created.drain(..).rev() {
            // Never recurse into a directory populated while the provider ran.
            let _ = fs::remove_dir(directory);
        }
        if self.retain {
            return Err(invalid(
                &self.directory,
                "rewind compensation incomplete, recovery files retained",
            ));
        }
        Ok(())
    }
}

impl Drop for PreparedRewind {
    fn drop(&mut self) {
        let _ = self.undo();
        if !self.retain {
            #[cfg(windows)]
            for change in &self.changes {
                if change
                    .before
                    .as_ref()
                    .is_some_and(|c| c.permissions.readonly())
                {
                    replace::remove_temp(&change.backup);
                }
            }
            let _ = fs::remove_dir_all(&self.directory);
        }
    }
}

impl VcsEngine {
    /// Materialize the pinned target under the per-worktree gitdir. Nothing in
    /// the checkout changes until all backups and the replacement index exist.
    pub async fn prepare_rewind(&self, cwd: &Path, reference: &str) -> Result<PreparedRewind> {
        if !cwd.is_absolute() {
            return Err(invalid(cwd, "rewind requires an absolute checkout path"));
        }
        let oid = diff_restore::resolve_checkpoint(&self.runner, cwd, reference).await?;
        self.prepare_rewind_at(cwd, reference, oid).await
    }

    pub(crate) async fn prepare_rewind_at(
        &self,
        cwd: &Path,
        reference: &str,
        oid: String,
    ) -> Result<PreparedRewind> {
        let runner = &self.runner;
        let git = Self::resolve_git_dir_layout(cwd)?.git_dir;
        let lock = git.join("index.lock");
        fs::File::create_new(&lock).map_err(|e| VcsError::io(&lock, e))?;
        let lock = IndexLock(lock);
        // diff-files silently omits skip-worktree and assume-unchanged entries.
        let entries = runner
            .run_git(cwd, &["ls-files", "-v", "-z"].map(String::from), &[], false)
            .await?;
        if entries
            .stdout
            .split(|&b| b == 0)
            .any(|record| !record.is_empty() && !record.starts_with(b"H "))
        {
            return Err(invalid(
                cwd,
                "rewind requires a fully visible, merged index",
            ));
        }
        let targeted = diff_restore::plan_targeted_restore(runner, cwd, &oid, true).await;
        let whole_tree = targeted.is_none();
        let (tracked, untracked) = match targeted {
            Some(paths) => paths,
            None => whole_tree::paths(runner, cwd, &oid).await?,
        };
        if !whole_tree && !tracked.is_empty() {
            // An ignored file can collide with a path present only in the target.
            let mut args = [
                "--literal-pathspecs",
                "ls-files",
                "--others",
                "--ignored",
                "--exclude-standard",
                "-z",
                "--",
            ]
            .map(String::from)
            .to_vec();
            args.extend_from_slice(&tracked);
            if !runner
                .run_git(cwd, &args, &[], false)
                .await?
                .stdout
                .is_empty()
            {
                return Err(invalid(cwd, "checkpoint would overwrite ignored files"));
            }
        }

        let directory = git.join(format!("coop-pre-rewind-{}", unique_token()));
        let builder = &mut fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .create(&directory)
            .map_err(|e| VcsError::io(&directory, e))?;
        let mut plan = PreparedRewind {
            _lock: lock,
            directory,
            changes: Vec::new(),
            applied: 0,
            created: Vec::new(),
            retain: false,
        };
        let dir = &plan.directory;
        let index = Path::new("index");
        let mut original = Change::snapshot(&git, index, dir, index)?;
        if original.before.is_some() {
            copy(&original.backup, &original.incoming)?;
        }
        let after = dir.join("after");
        let tree = after.join("worktree");
        fs::create_dir_all(&tree).map_err(|e| VcsError::io(&tree, e))?;
        let manifest = dir.join("paths.z");
        let mut paths = fs::File::create_new(&manifest).map_err(|e| VcsError::io(&manifest, e))?;
        for name in tracked.iter().chain(&untracked) {
            let path = Path::new(name);
            let change = Change::snapshot(cwd, path, dir, &Path::new("worktree").join(path))?;
            write!(paths, "{name}\0").map_err(|e| VcsError::io(&manifest, e))?;
            plan.changes.push(change);
        }
        drop(paths);
        let env = [
            (
                "GIT_INDEX_FILE",
                original.incoming.to_string_lossy().into_owned(),
            ),
            ("GIT_WORK_TREE", tree.to_string_lossy().into_owned()),
        ];
        if !tracked.is_empty() {
            let mut args = vec![
                "--literal-pathspecs".into(),
                "restore".into(),
                format!("--source={oid}"),
                "--worktree".into(),
                "--staged".into(),
                "--".into(),
            ];
            if whole_tree {
                args.push(".".into());
            } else {
                args.extend(tracked);
            }
            runner.run_git(cwd, &args, &env, false).await?;
        }
        // Successful rollback leaves restored changes unstaged, like restore_checkpoint.
        let reset = ["reset", "--quiet", "--", "."].map(String::from);
        runner.run_git(cwd, &reset, &env, false).await?;
        for change in &mut plan.changes {
            change.after = inspect(&tree, &change.relative)?;
        }
        original.after = inspect(&after, index)?;
        plan.changes.push(original);
        plan.changes.retain(|change| {
            #[cfg(windows)]
            if change.before == change.after
                && change
                    .before
                    .as_ref()
                    .is_some_and(|c| c.permissions.readonly())
            {
                replace::remove_temp(&change.backup);
            }
            change.before != change.after
        });
        if runner
            .rev_parse_opt(cwd, &format!("{reference}^{{commit}}"), &[])
            .await?
            .as_ref()
            != Some(&oid)
        {
            return Err(invalid(cwd, "checkpoint changed during rewind preflight"));
        }
        Ok(plan)
    }
}
