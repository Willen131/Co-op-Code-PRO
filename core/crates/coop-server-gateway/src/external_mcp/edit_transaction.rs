//! Keep original directory entries until the activity transaction commits.
use super::*;
use std::io::Write;

enum Undo {
    RemoveFile(PathBuf, Vec<u8>),
    Restore {
        backup: PathBuf,
        original: PathBuf,
    },
    Rename {
        from: PathBuf,
        to: PathBuf,
        contents: Vec<u8>,
    },
    RemoveDir(PathBuf),
}

#[derive(Default)]
pub(super) struct EditTransaction {
    undo: Vec<Undo>,
    // Keep handles so a move cannot redirect a deferred attribute change.
    #[cfg(windows)]
    readonly: HashMap<(u64, u64), fs::File>,
}

#[cfg(windows)]
fn file_key(file: &fs::File) -> io::Result<(u64, u64)> {
    let meta = file.metadata()?;
    if !meta.is_file() || is_reparse_or_symlink(&meta) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let id = crate::mobile_files_fs::file_identity_from_open_file(Path::new(""), file, &meta)
        .map_err(|_| io::ErrorKind::PermissionDenied)?;
    if id.nlink != 1 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok((id.dev, id.ino))
}

// Without FILE_SHARE_DELETE these handles pin existing ancestors through each mutation.
#[cfg(windows)]
fn pin_parents(path: &Path) -> io::Result<Vec<fs::File>> {
    use std::os::windows::fs::OpenOptionsExt;
    let mut handles = Vec::new();
    let ancestors: Vec<_> = path.ancestors().skip(1).collect();
    for dir in ancestors.into_iter().rev().skip(1) {
        let file = match fs::OpenOptions::new()
            .access_mode(0x80)
            .share_mode(3)
            .custom_flags(0x0220_0000)
            .open(dir)
        {
            Err(e) if e.kind() == io::ErrorKind::NotFound => break,
            result => result?,
        };
        if is_reparse_or_symlink(&file.metadata()?) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        handles.push(file);
    }
    Ok(handles)
}

pub(super) fn open_source(path: &Path) -> Result<fs::File, McpError> {
    #[cfg(windows)]
    let _pins = pin_parents(path).map_err(error)?;
    tools_workspace::workspace_access::check_no_symlink_ancestors(path)?;
    // Approval digests, patch previews and undo checks must reject hard links too.
    crate::mobile_files_fs::open_regular_nofollow(path)
        .map(|(file, _)| file)
        .map_err(|_| direct::denied())
}

pub(super) fn read_source(path: &Path, limit: u64) -> Result<Vec<u8>, McpError> {
    use std::io::Read;
    let mut contents = Vec::new();
    open_source(path)?
        .take(limit + 1)
        .read_to_end(&mut contents)
        .map_err(error)?;
    if contents.len() as u64 > limit {
        return Err(error("File exceeds edit backup limit"));
    }
    Ok(contents)
}

fn verify(path: &Path, expected: Option<&[u8]>) -> Result<(), McpError> {
    tools_workspace::workspace_access::check_no_symlink_ancestors(
        path.parent().ok_or_else(direct::denied)?,
    )?;
    match fs::symlink_metadata(path) {
        Err(e) if expected.is_none() && e.kind() == io::ErrorKind::NotFound => Ok(()),
        Ok(m) if is_reparse_or_symlink(&m) => Err(symlink_err()),
        Ok(m)
            if m.is_file()
                && let Some(prev) = expected
                && m.len() == prev.len() as u64
                && read_source(path, m.len())? == prev =>
        {
            Ok(())
        }
        _ => Err(error(
            "File changed since edit validation. Review the workspace and retry.",
        )),
    }
}

fn rename(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    let _pins = (pin_parents(from)?, pin_parents(to)?);
    for path in [from, to] {
        let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        tools_workspace::workspace_access::check_no_symlink_ancestors(parent)
            .map_err(|_| io::ErrorKind::PermissionDenied)?;
    }
    fs::rename(from, to)
}

impl EditTransaction {
    fn parents(&mut self, root: &Path, path: &Path) -> Result<(), McpError> {
        let parent = path.parent().ok_or_else(direct::denied)?;
        let mut cur = root.to_path_buf();
        tools_workspace::workspace_access::check_no_symlink_ancestors(root)?;
        for comp in parent
            .strip_prefix(root)
            .map_err(|_| direct::denied())?
            .components()
        {
            cur.push(comp);
            match fs::symlink_metadata(&cur) {
                Ok(m) if is_reparse_or_symlink(&m) => return Err(symlink_err()),
                Ok(m) if !m.is_dir() => return Err(error("Parent path is not a directory")),
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    fs::create_dir(&cur).map_err(error)?;
                    self.undo.push(Undo::RemoveDir(cur.clone()));
                }
                Err(e) => return Err(error(e)),
            }
        }
        Ok(())
    }

    fn backup(&mut self, path: &Path, prev: &[u8]) -> Result<fs::Permissions, McpError> {
        verify(path, Some(prev))?;
        let permissions = fs::symlink_metadata(path).map_err(error)?.permissions();
        #[cfg(windows)]
        let permissions = {
            let mut permissions = permissions;
            if !self.readonly.is_empty() {
                let key = file_key(&open_source(path)?).map_err(error)?;
                if self.readonly.remove(&key).is_some() {
                    permissions.set_readonly(true);
                }
            }
            permissions
        };
        let backup = path.with_file_name(format!(".coop-edit-{}", crate::auth::random_hex(16)));
        rename(path, &backup).map_err(error)?;
        self.undo.push(Undo::Restore {
            backup,
            original: path.to_path_buf(),
        });
        Ok(permissions)
    }

    pub(super) fn apply(&mut self, root: &Path, op: DiskOp) -> Result<(), McpError> {
        #[cfg(windows)]
        let _pins = match &op {
            DiskOp::Write { abs, .. } | DiskOp::Delete { abs, .. } => pin_parents(abs),
            DiskOp::Move { from, .. } => pin_parents(from),
        }
        .map_err(error)?;
        match op {
            DiskOp::Write {
                abs,
                new_bytes,
                prev,
            } => {
                self.parents(root, &abs)?;
                #[cfg(windows)]
                let _new_parents = pin_parents(&abs).map_err(error)?;
                let permissions = if let Some(prev) = prev {
                    Some(self.backup(&abs, &prev)?)
                } else {
                    verify(&abs, None)?;
                    None
                };
                let mut options = fs::OpenOptions::new();
                options.create_new(true).write(true);
                #[cfg(unix)]
                if let Some(original) = &permissions {
                    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
                    options.mode(original.mode() & 0o777);
                }
                let mut file = options.open(&abs).map_err(error)?;
                if let Err(e) = file.write_all(&new_bytes) {
                    drop(file);
                    remove(&abs, false).map_err(error)?;
                    return Err(error(e));
                }
                self.undo.push(Undo::RemoveFile(abs, new_bytes));
                if let Some(permissions) = permissions {
                    #[cfg(windows)]
                    if permissions.readonly() {
                        self.readonly.insert(file_key(&file).map_err(error)?, file);
                        return Ok(());
                    }
                    file.set_permissions(permissions).map_err(error)?;
                }
            }
            DiskOp::Move { from, to } => {
                self.parents(root, &to)?;
                let meta = fs::symlink_metadata(&from).map_err(error)?;
                if is_reparse_or_symlink(&meta) || !meta.is_file() {
                    return Err(direct::denied());
                }
                if !cfg!(windows)
                    || !from
                        .to_string_lossy()
                        .eq_ignore_ascii_case(&to.to_string_lossy())
                {
                    verify(&to, None)?;
                }
                if meta.len() > MAX_BACKUP_BYTES {
                    return Err(error("Move exceeds backup limit"));
                }
                let contents = read_source(&from, MAX_BACKUP_BYTES)?;
                rename(&from, &to).map_err(error)?;
                self.undo.push(Undo::Rename {
                    from: to,
                    to: from,
                    contents,
                });
            }
            DiskOp::Delete { abs, prev } => {
                self.backup(&abs, &prev)?;
            }
        }
        Ok(())
    }

    pub(super) fn commit(mut self) {
        #[cfg(windows)]
        for (_, file) in self.readonly.drain() {
            if set_readonly(&file, true).is_err() {
                tracing::error!("Could not restore a direct edit read-only attribute");
            }
        }
        for action in self.undo.drain(..) {
            if let Undo::Restore { backup, .. } = action
                && remove(&backup, false).is_err()
            {
                tracing::warn!("Could not remove a direct edit backup");
            }
        }
    }
}

#[cfg(windows)]
fn set_readonly(file: &fs::File, readonly: bool) -> io::Result<()> {
    file_key(file)?;
    let mut permissions = file.metadata()?.permissions();
    permissions.set_readonly(readonly);
    file.set_permissions(permissions)
}

#[cfg(windows)]
fn remove_readonly(path: &Path, original: io::Error) -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    // FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES, FILE_FLAG_OPEN_REPARSE_POINT.
    let file = fs::OpenOptions::new()
        .access_mode(0x180)
        .custom_flags(0x0020_0000)
        .open(path)?;
    if !file.metadata()?.permissions().readonly() {
        return Err(original);
    }
    set_readonly(&file, false)?;
    if let Err(e) = fs::remove_file(path) {
        set_readonly(&file, true)?;
        return Err(e);
    }
    Ok(())
}

fn remove(path: &Path, dir: bool) -> io::Result<()> {
    #[cfg(windows)]
    let _pins = pin_parents(path)?;
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    tools_workspace::workspace_access::check_no_symlink_ancestors(parent)
        .map_err(|_| io::ErrorKind::PermissionDenied)?;
    if dir {
        fs::remove_dir(path)
    } else {
        match fs::remove_file(path) {
            #[cfg(windows)]
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => remove_readonly(path, e),
            result => result,
        }
    }
}

impl Drop for EditTransaction {
    fn drop(&mut self) {
        #[cfg(windows)]
        self.readonly.clear();
        for action in self.undo.drain(..).rev() {
            let result = match action {
                Undo::RemoveFile(path, bytes) => verify(&path, Some(&bytes))
                    .map_err(io::Error::other)
                    .and_then(|_| remove(&path, false)),
                Undo::Restore { backup, original } => restore(&backup, &original),
                Undo::Rename { from, to, contents } => verify(&from, Some(&contents))
                    .map_err(io::Error::other)
                    .and_then(|_| restore(&from, &to)),
                Undo::RemoveDir(path) => remove(&path, true),
            };
            if result.is_err() {
                tracing::error!("Could not reverse a direct edit step");
            }
        }
    }
}

fn restore(from: &Path, to: &Path) -> io::Result<()> {
    if !cfg!(windows)
        || !from
            .to_string_lossy()
            .eq_ignore_ascii_case(&to.to_string_lossy())
    {
        verify(to, None).map_err(io::Error::other)?;
    }
    rename(from, to)
}

#[cfg(test)]
#[path = "edit_transaction_tests.rs"]
mod tests;
