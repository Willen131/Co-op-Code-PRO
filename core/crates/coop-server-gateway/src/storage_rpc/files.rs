//! Check file identities, ownership and active writers before cleanup.
use crate::mobile_files_fs::{
    is_reparse_or_symlink, open_regular_nofollow, verify_post_read_toctou,
};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub(super) fn directory(home: &Path, relative: &Path) -> io::Result<Option<PathBuf>> {
    let mut path = home.canonicalize()?;
    for part in relative {
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() && !is_reparse_or_symlink(&meta) => {}
            Ok(_) => return Err(io::Error::other("Unsafe storage directory")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        }
    }
    if path.canonicalize()? != path {
        return Err(io::Error::other("Storage directory changed"));
    }
    Ok(Some(path))
}

pub(super) fn visit(
    root: &Path,
    recursive: bool,
    mut file: impl FnMut(&Path, &fs::Metadata) -> io::Result<()>,
) -> io::Result<()> {
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        if dir.canonicalize()? != dir {
            return Err(io::Error::other("Storage directory changed"));
        }
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            let meta = match fs::symlink_metadata(&path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                result => result?,
            };
            if is_reparse_or_symlink(&meta) {
                continue;
            }
            if meta.is_file() {
                file(&path, &meta)?;
            } else if recursive && meta.is_dir() {
                pending.push(path);
            }
        }
    }
    Ok(())
}

pub(super) fn remove(
    root: &Path,
    path: &Path,
    meta: &fs::Metadata,
    preview: bool,
) -> io::Result<()> {
    let changed = || io::Error::other("Storage file is linked, busy or changed");
    // A byte-range lock alone does not exclude a writer with an existing Windows handle.
    #[cfg(windows)]
    let _deny_writers = {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        const FILE_SHARE_DELETE: u32 = 4;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?
    };
    let (file, id) = open_regular_nofollow(path).map_err(|_| changed())?;
    file.try_lock().map_err(|_| changed())?;
    if id.size != meta.len() || file.metadata()?.modified()? != meta.modified()? {
        return Err(changed());
    }
    verify_post_read_toctou(root, path, &file, &id).map_err(|_| changed())?;
    if !preview {
        fs::remove_file(path)?;
    }
    Ok(())
}
