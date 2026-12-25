//! @layer L3
//! @purpose Lock-free `.trash-<uuid>` atomic directory rename and exponential backoff deletion.
//! @invariants Clears read-only attributes before retries; sweeps leftover `.trash-*` directories safely.
//! @public-surface TRASH_PREFIX, TRASH_BACKOFF_MS, atomic_swap_dir, atomic_trash_and_remove_dir, remove_path_with_backoff, sweep_leftover_trash, write_file_atomic

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::verify::hex_encode;
use crate::{ExtensionError, io_err};

pub const TRASH_PREFIX: &str = ".trash-";
pub const TRASH_BACKOFF_MS: [u64; 7] = [15, 30, 60, 120, 240, 480, 960];

static TRASH_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn generate_trash_uuid_hex() -> String {
    let seq = TRASH_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let pid = std::process::id();
    let mut hasher = Sha256::new();
    hasher.update(pid.to_le_bytes());
    hasher.update(nanos.to_le_bytes());
    hasher.update(seq.to_le_bytes());
    let digest = hasher.finalize();
    let uuid_bytes = digest.get(..16).unwrap_or(digest.as_slice());
    hex_encode(uuid_bytes)
}

pub fn make_trash_dir_path(parent: &Path, label: &str) -> PathBuf {
    let safe_label: String = label
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .collect();
    let stem = if safe_label.is_empty() {
        "ext"
    } else {
        safe_label.as_str()
    };
    parent.join(format!("{TRASH_PREFIX}{stem}-{}", generate_trash_uuid_hex()))
}

pub fn clear_readonly_recursive(path: &Path) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    clear_readonly_single(path, &meta);
    if !meta.file_type().is_symlink() && meta.is_dir() {
        if let Ok(entries) = fs::read_dir(path) {
            for entry in entries.flatten() {
                clear_readonly_recursive(&entry.path());
            }
        }
        clear_readonly_single(path, &meta);
    }
}

fn clear_readonly_single(path: &Path, meta: &fs::Metadata) {
    #[cfg(windows)]
    {
        let mut perms = meta.permissions();
        if perms.readonly() {
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            let _ = fs::set_permissions(path, perms);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = meta.permissions();
        let mode = perms.mode();
        if mode & 0o200 == 0 {
            perms.set_mode(mode | 0o200);
            let _ = fs::set_permissions(path, perms);
        }
    }
}

fn remove_path_once(path: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.is_dir() && !meta.file_type().is_symlink() {
                fs::remove_dir_all(path)
            } else {
                fs::remove_file(path)
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

pub fn remove_path_with_backoff(path: &Path) -> Result<(), ExtensionError> {
    let mut last_err = match remove_path_once(path) {
        Ok(()) => return Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => err,
    };
    for &delay_ms in &TRASH_BACKOFF_MS {
        clear_readonly_recursive(path);
        std::thread::sleep(Duration::from_millis(delay_ms));
        match remove_path_once(path) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
            Err(err) => last_err = err,
        }
    }
    Err(io_err(path, last_err))
}

pub fn rename_with_backoff(from: &Path, to: &Path) -> Result<(), ExtensionError> {
    let mut last_err = match fs::rename(from, to) {
        Ok(()) => return Ok(()),
        Err(err) => err,
    };
    for &delay_ms in &TRASH_BACKOFF_MS {
        clear_readonly_recursive(from);
        std::thread::sleep(Duration::from_millis(delay_ms));
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(err) => last_err = err,
        }
    }
    Err(io_err(to, last_err))
}

/// Atomically renames `target_dir` to sibling `.trash-<label>-<uuid>` and removes it with backoff.
pub fn atomic_trash_and_remove_dir(
    target_dir: &Path,
    label: &str,
) -> Result<Option<PathBuf>, ExtensionError> {
    match fs::symlink_metadata(target_dir) {
        Ok(_) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(io_err(target_dir, err)),
    }
    let parent = target_dir.parent().ok_or_else(|| ExtensionError::InvalidState {
        reason: format!("cannot compute sibling trash path for `{}`", target_dir.display()),
    })?;
    let trash_dir = make_trash_dir_path(parent, label);
    rename_with_backoff(target_dir, &trash_dir)?;
    remove_path_with_backoff(&trash_dir)?;
    Ok(Some(trash_dir))
}

/// Replaces `final_dir` with `staging_dir` by atomically parking any existing directory into `.trash-*`.
pub fn atomic_swap_dir(
    staging_dir: &Path,
    final_dir: &Path,
    label: &str,
) -> Result<(), ExtensionError> {
    match fs::symlink_metadata(final_dir) {
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return rename_with_backoff(staging_dir, final_dir);
        }
        Err(err) => return Err(io_err(final_dir, err)),
        Ok(_) => {}
    }
    let parent = final_dir.parent().ok_or_else(|| ExtensionError::InvalidState {
        reason: format!("cannot compute sibling trash path for `{}`", final_dir.display()),
    })?;
    let trash_dir = make_trash_dir_path(parent, label);
    rename_with_backoff(final_dir, &trash_dir)?;
    if let Err(err) = rename_with_backoff(staging_dir, final_dir) {
        let _ = rename_with_backoff(&trash_dir, final_dir);
        return Err(err);
    }
    let _ = remove_path_with_backoff(&trash_dir);
    Ok(())
}

/// Sweeps any leftover `.trash-*` directories/files under `dir` using exponential backoff.
pub fn sweep_leftover_trash(dir: &Path) -> Result<Vec<PathBuf>, ExtensionError> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut removed = Vec::new();
    let entries = fs::read_dir(dir).map_err(|err| io_err(dir, err))?;
    for entry_res in entries {
        let entry = entry_res.map_err(|err| io_err(dir, err))?;
        let name = entry.file_name();
        if name.to_string_lossy().starts_with(TRASH_PREFIX) {
            let path = entry.path();
            remove_path_with_backoff(&path)?;
            removed.push(path);
        }
    }
    Ok(removed)
}

pub fn write_file_atomic(target: &Path, content: &[u8], label: &str) -> Result<(), ExtensionError> {
    let parent = target.parent().ok_or_else(|| ExtensionError::InvalidState {
        reason: format!("missing parent directory for `{}`", target.display()),
    })?;
    fs::create_dir_all(parent).map_err(|err| io_err(parent, err))?;
    let tmp = parent.join(format!(".tmp-{label}-{}", generate_trash_uuid_hex()));
    fs::write(&tmp, content).map_err(|err| io_err(&tmp, err))?;
    if let Err(err) = rename_with_backoff(&tmp, target) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}
