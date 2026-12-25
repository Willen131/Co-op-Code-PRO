use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use sha2::{Digest, Sha256};

use crate::error::VcsError;
use crate::process::GitRunner;
use crate::status::{read_porcelain_status, to_posix_relative};
use crate::types::{BaselineFileEntry, DirtySyncReport};

pub(crate) const DEFAULT_DIRTY_SYNC_MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;

struct SyncOp {
    rel_path: String,
    deleted: bool,
}

pub(crate) async fn sync_dirty_worktree(
    runner: &GitRunner,
    parent_cwd: &Path,
    child_cwd: &Path,
) -> Result<DirtySyncReport, VcsError> {
    let parent = fs::canonicalize(parent_cwd).map_err(|e| VcsError::io(parent_cwd, e))?;
    let child = fs::canonicalize(child_cwd).map_err(|e| VcsError::io(child_cwd, e))?;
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

    let mut synced_files = Vec::new();
    let mut deleted_files = Vec::new();
    let mut skipped_large_files = Vec::new();
    let mut skipped_unsafe_files = Vec::new();

    for delete_pass in [true, false] {
        for op in ops.iter().filter(|o| o.deleted == delete_pass) {
            match sync_one_entry(&parent, &child, op, DEFAULT_DIRTY_SYNC_MAX_FILE_BYTES) {
                Some(Outcome::Synced) => synced_files.push(op.rel_path.clone()),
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
        let sha256 = if entry.deleted {
            None
        } else {
            hash_file_or_stat(&child.join(&entry.rel_path))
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

enum Outcome {
    Synced,
    Deleted,
    Large,
    Unsafe,
}

fn sync_one_entry(parent: &Path, child: &Path, op: &SyncOp, limit: u64) -> Option<Outcome> {
    let Some(rel) = to_posix_relative(&op.rel_path) else {
        return Some(Outcome::Unsafe);
    };
    let src = parent.join(&rel);
    let dst = child.join(&rel);
    if !is_strictly_inside(parent, &src) || !safe_destination(child, &dst) {
        return Some(Outcome::Unsafe);
    }

    if op.deleted {
        return match fs::remove_file(&dst) {
            Ok(()) => Some(Outcome::Deleted),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => Some(Outcome::Unsafe),
        };
    }

    let meta = match fs::symlink_metadata(&src) {
        Ok(m) => m,
        Err(_) => return Some(Outcome::Unsafe),
    };
    if is_symlink_or_reparse(&meta) || !meta.is_file() {
        return Some(Outcome::Unsafe);
    }
    let real_src = match fs::canonicalize(&src) {
        Ok(p) => p,
        Err(_) => return Some(Outcome::Unsafe),
    };
    if !is_strictly_inside(parent, &real_src) {
        return Some(Outcome::Unsafe);
    }
    if meta.len() > limit {
        return Some(Outcome::Large);
    }
    if let Some(dir) = dst.parent()
        && fs::create_dir_all(dir).is_err()
    {
        return Some(Outcome::Unsafe);
    }
    let Ok(mut source) = fs::File::open(&src) else {
        return Some(Outcome::Unsafe);
    };
    if !safe_destination(child, &dst) {
        return Some(Outcome::Unsafe);
    }
    if copy_to_new_file(&mut source, &dst, meta.permissions()).is_err() {
        return Some(Outcome::Unsafe);
    }
    Some(Outcome::Synced)
}

fn copy_to_new_file(
    source: &mut fs::File,
    dst: &Path,
    permissions: fs::Permissions,
) -> std::io::Result<()> {
    match fs::symlink_metadata(dst) {
        Ok(meta) if meta.is_dir() => return Err(std::io::ErrorKind::IsADirectory.into()),
        Ok(_) => fs::remove_file(dst)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let mut target = fs::OpenOptions::new().write(true).create_new(true).open(dst)?;
    std::io::copy(source, &mut target)?;
    target.set_permissions(permissions)
}

pub(crate) fn safe_destination(root: &Path, dst: &Path) -> bool {
    if !is_strictly_inside(root, dst) {
        return false;
    }
    let Ok(rel) = dst.strip_prefix(root) else {
        return false;
    };
    let mut cursor = root.to_path_buf();
    for comp in rel.components() {
        let Component::Normal(part) = comp else {
            return false;
        };
        cursor.push(part);
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if is_symlink_or_reparse(&meta) {
                    return false;
                }
                if cursor == dst {
                    return meta.is_file() && has_single_hardlink(&meta);
                }
                if !meta.is_dir() {
                    return false;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return true,
            Err(_) => return false,
        }
    }
    false
}

fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

fn has_single_hardlink(meta: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.nlink() == 1
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        true
    }
}

fn normalize_for_prefix(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    let stripped = text
        .strip_prefix(r"\\?\UNC\")
        .map(|s| format!(r"\\{s}"))
        .or_else(|| text.strip_prefix(r"\\?\").map(|s| s.to_string()))
        .unwrap_or_else(|| text.to_string());
    #[cfg(windows)]
    {
        PathBuf::from(stripped.to_ascii_lowercase())
    }
    #[cfg(not(windows))]
    {
        PathBuf::from(stripped)
    }
}

fn is_strictly_inside(root: &Path, candidate: &Path) -> bool {
    let root_norm = normalize_for_prefix(root);
    let cand_norm = normalize_for_prefix(candidate);
    let Ok(rel) = cand_norm.strip_prefix(&root_norm) else {
        return false;
    };
    !rel.as_os_str().is_empty()
        && rel.components().all(|c| matches!(c, Component::Normal(_)))
}

fn hash_file_or_stat(path: &Path) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if is_symlink_or_reparse(&meta) || !meta.is_file() {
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
    let bytes = fs::read(path).ok()?;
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
