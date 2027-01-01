use super::{Contents, Path, Result, VcsError, fs, inspect, invalid, io, unique_token};

#[cfg(windows)]
fn set_readonly(path: &Path, mut permissions: fs::Permissions, readonly: bool) -> io::Result<()> {
    permissions.set_readonly(readonly);
    fs::set_permissions(path, permissions)
}

/// Clear the Windows read-only attribute only for the final replace or unlink.
/// On a sharing violation the original file must keep its original attributes.
fn modify(
    path: &Path,
    _original: Option<&Contents>,
    action: impl FnOnce() -> io::Result<()>,
) -> Result<()> {
    #[cfg(windows)]
    let readonly = _original.filter(|c| c.permissions.readonly());
    #[cfg(windows)]
    if let Some(file) = readonly {
        set_readonly(path, file.permissions.clone(), false).map_err(|e| VcsError::io(path, e))?;
    }
    let result = action();
    #[cfg(windows)]
    if result.is_err()
        && let Some(file) = readonly
    {
        set_readonly(path, file.permissions.clone(), true).map_err(|e| VcsError::io(path, e))?;
    }
    result.map_err(|e| VcsError::io(path, e))
}

pub(super) fn remove_temp(path: &Path) {
    #[cfg(windows)]
    if let Ok(meta) = fs::symlink_metadata(path)
        && meta.is_file()
        && !super::is_symlink_or_reparse(&meta)
        && meta.permissions().readonly()
    {
        let _ = set_readonly(path, meta.permissions(), false);
    }
    let _ = fs::remove_file(path);
}

pub(super) fn install(
    path: &Path,
    original: Option<&Contents>,
    desired: Option<(&Path, &Contents)>,
) -> Result<()> {
    let Some((source, contents)) = desired else {
        return modify(path, original, || fs::remove_file(path));
    };
    match modify(path, original, || fs::rename(source, path)) {
        Err(VcsError::Io { source: error, .. })
            if error.kind() == io::ErrorKind::CrossesDevices =>
        {
            copy_and_replace(path, original, source, contents)
        }
        result => result,
    }
}

// A linked worktree and its per-worktree gitdir can live on different volumes.
// Stage on the destination filesystem and verify bytes before publishing.
fn copy_and_replace(
    path: &Path,
    original: Option<&Contents>,
    source: &Path,
    contents: &Contents,
) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid(path, "missing parent"))?;
    let name = format!(".coop-rewind-{}", unique_token());
    let temp = parent.join(&name);
    let mut output = fs::File::create_new(&temp).map_err(|e| VcsError::io(&temp, e))?;
    let result = (move || -> Result<()> {
        let mut input = fs::File::open(source).map_err(|e| VcsError::io(source, e))?;
        io::copy(&mut input, &mut output).map_err(|e| VcsError::io(parent, e))?;
        output
            .set_permissions(contents.permissions.clone())
            .map_err(|e| VcsError::io(parent, e))?;
        drop(output);
        let destination = path
            .file_name()
            .ok_or_else(|| invalid(path, "missing name"))?;
        if inspect(parent, Path::new(&name))?.as_ref() != Some(contents)
            || inspect(parent, Path::new(destination))?.as_ref() != original
        {
            return Err(invalid(path, "file changed during cross-volume rewind"));
        }
        modify(path, original, || fs::rename(parent.join(&name), path))
    })();
    if result.is_err() {
        remove_temp(&temp);
    }
    result
}

#[test]
fn cross_volume_copy_verifies_before_publishing()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(unique_token());
    fs::create_dir(&root)?;
    let destination = root.join("live");
    let source = root.join("staged");
    fs::write(&source, b"\0binary\xff")?;
    fs::write(&destination, b"before")?;
    let original = inspect(&root, Path::new("live"))?;
    let contents = inspect(&root, Path::new("staged"))?.ok_or("staged bytes missing")?;
    fs::write(&source, b"corrupted")?;
    assert!(copy_and_replace(&destination, original.as_ref(), &source, &contents).is_err());
    assert_eq!(fs::read(&destination)?, b"before");
    fs::write(&source, b"\0binary\xff")?;
    copy_and_replace(&destination, original.as_ref(), &source, &contents)?;
    assert_eq!(fs::read(&destination)?, b"\0binary\xff");
    assert_eq!(fs::read(&source)?, b"\0binary\xff");
    assert_eq!(fs::read_dir(&root)?.count(), 2);
    fs::remove_dir_all(root)?;
    Ok(())
}
