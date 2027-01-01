use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use sha2::{Digest, Sha256};

use crate::error::VcsError;
use crate::process::GitRunner;
use crate::project_config::{
    is_safe_repo_rel_path, is_symlink_or_reparse, load_coop_project_config,
};
use crate::status::read_porcelain_status;
use crate::types::{BaselineFileEntry, DirtySyncReport};

pub(crate) const DEFAULT_DIRTY_SYNC_MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const DIRTY_SYNC_MAX_TOTAL_BYTES: u64 = 32 * 1024 * 1024;

struct SyncOp {
    rel_path: String,
    deleted: bool,
}

pub(crate) async fn sync_dirty_worktree(
    runner: &GitRunner,
    parent_cwd: &Path,
    child_cwd: &Path,
) -> Result<DirtySyncReport, VcsError> {
    let parent = worktree_root(parent_cwd)?;
    let child = worktree_root(child_cwd)?;
    let status = read_porcelain_status(runner, &parent).await?;

    let mut ops = Vec::new();
    for entry in &status.entries {
        if entry.status.contains('R')
            && let Some(ref orig) = entry.orig_path
        {
            ops.push(SyncOp {
                rel_path: orig.clone(),
                deleted: true,
            });
        }
        ops.push(SyncOp {
            rel_path: entry.rel_path.clone(),
            deleted: entry.deleted,
        });
    }

    // Ignored files never appear in porcelain. Only the parent's local config can opt them in.
    if let Some(config) = load_coop_project_config(&parent, None)? {
        for rel_path in config.worktree_copy_files {
            if !ops.iter().any(|op| op.rel_path == rel_path) {
                ops.push(SyncOp {
                    rel_path,
                    deleted: false,
                });
            }
        }
    }

    let mut remaining = DIRTY_SYNC_MAX_TOTAL_BYTES;
    let mut synced_files = Vec::new();
    let mut deleted_files = Vec::new();
    let mut skipped_large_files = Vec::new();
    let mut skipped_unsafe_files = Vec::new();

    for delete_pass in [true, false] {
        for op in ops.iter().filter(|o| o.deleted == delete_pass) {
            let limit = remaining.min(DEFAULT_DIRTY_SYNC_MAX_FILE_BYTES);
            match sync_one_entry(&parent, &child, op, limit) {
                Some(Outcome::Synced(bytes)) => {
                    remaining -= bytes;
                    synced_files.push(op.rel_path.clone());
                }
                Some(Outcome::Deleted) => deleted_files.push(op.rel_path.clone()),
                Some(Outcome::Large) => skipped_large_files.push(op.rel_path.clone()),
                Some(Outcome::Unsafe) => skipped_unsafe_files.push(op.rel_path.clone()),
                None => {}
            }
        }
    }

    let child_status = read_porcelain_status(runner, &child).await?;
    let mut baseline_files = BTreeMap::new();
    for entry in child_status.entries {
        let sha256 = if entry.deleted || !is_safe_repo_rel_path(&entry.rel_path) {
            None
        } else {
            hash_file_or_stat(&child, &child.join(&entry.rel_path))
        };
        baseline_files.insert(
            entry.rel_path,
            BaselineFileEntry {
                status: entry.status,
                sha256,
            },
        );
    }

    Ok(DirtySyncReport {
        synced_files,
        deleted_files,
        skipped_large_files,
        skipped_unsafe_files,
        baseline_head_oid: child_status.head_oid,
        baseline_files,
    })
}

fn worktree_root(path: &Path) -> Result<PathBuf, VcsError> {
    let meta = fs::symlink_metadata(path).map_err(|e| VcsError::io(path, e))?;
    if !meta.is_dir() || is_symlink_or_reparse(&meta) {
        return Err(VcsError::InvalidPath {
            path: path.display().to_string(),
            reason: "worktree root must be a non-link directory".to_string(),
        });
    }
    fs::canonicalize(path).map_err(|e| VcsError::io(path, e))
}

enum Outcome {
    Synced(u64),
    Deleted,
    Large,
    Unsafe,
}

fn sync_one_entry(parent: &Path, child: &Path, op: &SyncOp, limit: u64) -> Option<Outcome> {
    if !is_safe_repo_rel_path(&op.rel_path) {
        return Some(Outcome::Unsafe);
    }
    let src = parent.join(&op.rel_path);
    let dst = child.join(&op.rel_path);
    let Ok(meta) = checked_entry(parent, &src, false) else {
        return Some(Outcome::Unsafe);
    };
    if !safe_destination(child, &dst) {
        return Some(Outcome::Unsafe);
    }

    if op.deleted {
        return match fs::remove_file(&dst) {
            Ok(()) => Some(Outcome::Deleted),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => Some(Outcome::Unsafe),
        };
    }

    let meta = meta?;
    if !meta.is_file() {
        return Some(Outcome::Unsafe);
    }
    if meta.len() > limit {
        return Some(Outcome::Large);
    }
    // Bound the actual read too. A growing source must not partially replace the destination.
    let Ok(bytes) = read_bounded(parent, &src, limit) else {
        return Some(Outcome::Unsafe);
    };
    let size = bytes.len() as u64;
    if size > limit {
        return Some(Outcome::Large);
    }
    if !check_destination(child, &dst, true) {
        return Some(Outcome::Unsafe);
    }
    if copy_to_new_file(&mut bytes.as_slice(), &dst, meta.permissions()).is_err() {
        return Some(Outcome::Unsafe);
    }
    Some(Outcome::Synced(size))
}

fn read_bounded(root: &Path, path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Pin the opened entry against replacement and do not follow the final reparse point.
        opts.share_mode(1).custom_flags(0x0020_0000);
    }
    let file = opts.open(path)?;
    let opened = file.metadata()?;
    let current = checked_entry(root, path, false)?.ok_or(io::ErrorKind::InvalidInput)?;
    if !current.is_file() || !opened.is_file() || is_symlink_or_reparse(&opened) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if current.dev() != opened.dev() || current.ino() != opened.ino() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn copy_to_new_file(
    source: &mut impl Read,
    dst: &Path,
    permissions: fs::Permissions,
) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let tmp = dst.with_file_name(format!(
        ".coop-sync-{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut options = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut target = options.write(true).create_new(true).open(&tmp)?;
    let result = (|| {
        io::copy(source, &mut target)?;
        target.set_permissions(permissions)?;
        drop(target);
        fs::rename(&tmp, dst)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

pub(crate) fn safe_destination(root: &Path, dst: &Path) -> bool {
    check_destination(root, dst, false)
}

fn check_destination(root: &Path, dst: &Path, create_dirs: bool) -> bool {
    match checked_entry(root, dst, create_dirs) {
        Ok(Some(meta)) => meta.is_file(),
        Ok(None) => true,
        Err(_) => false,
    }
}

// Missing components are safe to skip for reads. Create and verify each directory
// individually for writes so no unchecked ancestor is passed to create_dir_all.
fn checked_entry(root: &Path, path: &Path, create_dirs: bool) -> io::Result<Option<fs::Metadata>> {
    let invalid = io::ErrorKind::InvalidInput;
    let rel = path.strip_prefix(root).map_err(|_| invalid)?;
    if rel.as_os_str().is_empty() || !rel.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(invalid.into());
    }
    let mut cursor = root.to_path_buf();
    for component in rel.components() {
        cursor.push(component);
        let last = cursor == path;
        let meta = match fs::symlink_metadata(&cursor) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if last || !create_dirs {
                    return Ok(None);
                }
                fs::create_dir(&cursor)?;
                fs::symlink_metadata(&cursor)?
            }
            Err(e) => return Err(e),
        };
        if is_symlink_or_reparse(&meta) {
            return Err(invalid.into());
        }
        let real = fs::canonicalize(&cursor)?;
        let suffix = real.strip_prefix(root).map_err(|_| invalid)?;
        if suffix.as_os_str().is_empty()
            || suffix
                .components()
                .any(|c| c.as_os_str().eq_ignore_ascii_case(".git"))
        {
            return Err(invalid.into());
        }
        if last {
            // A tracked file may have become a directory on the source side of a deletion.
            if !meta.is_dir() && (!meta.is_file() || !has_single_hardlink(&cursor, &meta)) {
                return Err(invalid.into());
            }
            return Ok(Some(meta));
        }
        if !meta.is_dir() {
            return Err(invalid.into());
        }
    }
    Err(invalid.into())
}

#[cfg(unix)]
fn has_single_hardlink(_path: &Path, meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.nlink() == 1
}

#[cfg(windows)]
fn has_single_hardlink(path: &Path, _meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;

    #[repr(C)]
    #[derive(Default)]
    struct FileStandardInfo {
        allocation_size: i64,
        end_of_file: i64,
        number_of_links: u32,
        delete_pending: u8,
        directory: u8,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandleEx(
            handle: *mut core::ffi::c_void,
            class: i32,
            info: *mut FileStandardInfo,
            size: u32,
        ) -> i32;
    }

    const FILE_STANDARD_INFO: i32 = 1;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    let Ok(file) = fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    else {
        return false;
    };
    let mut info = FileStandardInfo::default();
    // SAFETY: The file owns the live handle and the output matches Win32 FILE_STANDARD_INFO.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FILE_STANDARD_INFO,
            &mut info,
            size_of::<FileStandardInfo>() as u32,
        )
    };
    ok != 0 && info.number_of_links == 1
}

#[cfg(not(any(unix, windows)))]
fn has_single_hardlink(_path: &Path, _meta: &fs::Metadata) -> bool {
    false
}

fn hash_file_or_stat(root: &Path, path: &Path) -> Option<String> {
    let meta = checked_entry(root, path, false).ok()??;
    if !meta.is_file() {
        return None;
    }
    if meta.len() > DEFAULT_DIRTY_SYNC_MAX_FILE_BYTES {
        let ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis())
            .unwrap_or(0);
        return Some(format!("stat:{}:{ms}", meta.len()));
    }
    let bytes = read_bounded(root, path, DEFAULT_DIRTY_SYNC_MAX_FILE_BYTES).ok()?;
    if bytes.len() as u64 > DEFAULT_DIRTY_SYNC_MAX_FILE_BYTES {
        return None;
    }
    let digest = Sha256::digest(&bytes);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    Some(out)
}

#[cfg(test)]
#[test]
fn replacing_destination_does_not_truncate_a_linked_file() -> std::io::Result<()> {
    let dir = std::env::temp_dir().join(format!("dirty-sync-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let src = dir.join("source");
    let other = dir.join("other");
    let dst = dir.join("destination");
    fs::write(&src, b"changed")?;
    fs::write(&other, b"unchanged")?;
    assert!(safe_destination(&dir, &dst));
    fs::hard_link(&other, &dst)?;
    let mut source = fs::File::open(&src)?;
    let permissions = source.metadata()?.permissions();
    copy_to_new_file(&mut source, &dst, permissions.clone())?;
    assert_eq!(fs::read(&dst)?, b"changed");
    assert_eq!(fs::read(&other)?, b"unchanged");
    fs::remove_file(&dst)?;
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&other, &dst)?;
        copy_to_new_file(&mut fs::File::open(&src)?, &dst, permissions)?;
        assert_eq!(fs::read(&other)?, b"unchanged");
        assert_eq!(fs::read(&dst)?, b"changed");
        fs::remove_file(&dst)?;
    }
    drop(source);
    fs::remove_file(other)?;
    fs::remove_file(src)?;
    fs::remove_dir(dir)
}
