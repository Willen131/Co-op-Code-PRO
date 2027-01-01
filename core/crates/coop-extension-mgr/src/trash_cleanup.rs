//! `.trash-<uuid>` atomic directory rename and exponential backoff deletion.
//! Clears read-only attributes before retries; sweeps leftover `.trash-*` directories safely.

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

// A sweep must never unlink the rollback copy while a swap is in progress.
static TRASH_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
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
    parent.join(format!(
        "{TRASH_PREFIX}{stem}-{}",
        generate_trash_uuid_hex()
    ))
}

pub(crate) fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

pub fn clear_readonly_recursive(path: &Path) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if is_link(&meta) {
        return;
    }
    clear_readonly_single(path, &meta);
    if meta.is_dir()
        && let Ok(entries) = fs::read_dir(path)
    {
        for entry in entries.flatten() {
            clear_readonly_recursive(&entry.path());
        }
    }
}

#[cfg(windows)]
fn set_windows_readonly(path: &Path, readonly: bool) -> std::io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    let file = fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let meta = file.metadata()?;
    if is_link(&meta) {
        return Ok(());
    }
    let mut perms = meta.permissions();
    perms.set_readonly(readonly);
    file.set_permissions(perms)
}

fn clear_readonly_single(path: &Path, meta: &fs::Metadata) {
    #[cfg(windows)]
    {
        if meta.permissions().readonly() {
            let _ = set_windows_readonly(path, false);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if !meta.is_dir() && meta.nlink() > 1 {
            return;
        }
        let mut perms = meta.permissions();
        let mode = perms.mode();
        let required = if meta.is_dir() { 0o700 } else { 0o200 };
        if mode & required != required {
            perms.set_mode(mode | required);
            let _ = fs::set_permissions(path, perms);
        }
    }
}

fn remove_path_once(path: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            #[cfg(windows)]
            {
                use std::os::windows::fs::FileTypeExt;
                if meta.file_type().is_symlink_dir() {
                    return fs::remove_dir(path);
                }
            }
            if meta.is_dir() && !is_link(&meta) {
                fs::remove_dir_all(path)
            } else if meta.is_dir() {
                fs::remove_dir(path)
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

fn retry_rename(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut delays = TRASH_BACKOFF_MS.into_iter();
    loop {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => return Err(err),
            Err(err) => {
                let Some(delay) = delays.next() else {
                    return Err(err);
                };
                #[cfg(windows)]
                if err.kind() == ErrorKind::PermissionDenied
                    && let Ok(meta) = fs::symlink_metadata(to)
                    && !is_link(&meta)
                    && meta.is_file()
                    && meta.permissions().readonly()
                    && set_windows_readonly(to, false).is_ok()
                {
                    match fs::rename(from, to) {
                        Ok(()) => return Ok(()),
                        Err(_) => set_windows_readonly(to, true)?,
                    }
                }
                std::thread::sleep(Duration::from_millis(delay));
            }
        }
    }
}

pub fn rename_with_backoff(from: &Path, to: &Path) -> Result<(), ExtensionError> {
    retry_rename(from, to).map_err(|err| io_err(to, err))
}

/// Atomically renames `target_dir` to sibling `.trash-<label>-<uuid>` and removes it with backoff.
pub fn atomic_trash_and_remove_dir(
    target_dir: &Path,
    label: &str,
) -> Result<Option<PathBuf>, ExtensionError> {
    let guard = TRASH_LOCK.lock();
    let parent = target_dir
        .parent()
        .ok_or_else(|| ExtensionError::InvalidState {
            reason: format!(
                "cannot compute sibling trash path for `{}`",
                target_dir.display()
            ),
        })?;
    let trash_dir = make_trash_dir_path(parent, label);
    match retry_rename(target_dir, &trash_dir) {
        Ok(()) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(io_err(target_dir, err)),
    }
    drop(guard);
    remove_path_with_backoff(&trash_dir)?;
    Ok(Some(trash_dir))
}

/// Replaces `final_dir` with `staging_dir` by atomically parking any existing directory into `.trash-*`.
pub fn atomic_swap_dir(
    staging_dir: &Path,
    final_dir: &Path,
    label: &str,
) -> Result<(), ExtensionError> {
    let guard = TRASH_LOCK.lock();
    match fs::symlink_metadata(final_dir) {
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return rename_with_backoff(staging_dir, final_dir);
        }
        Err(err) => return Err(io_err(final_dir, err)),
        Ok(_) => {}
    }
    let parent = final_dir
        .parent()
        .ok_or_else(|| ExtensionError::InvalidState {
            reason: format!(
                "cannot compute sibling trash path for `{}`",
                final_dir.display()
            ),
        })?;
    let trash_dir = make_trash_dir_path(parent, label);
    rename_with_backoff(final_dir, &trash_dir)?;
    if let Err(err) = rename_with_backoff(staging_dir, final_dir) {
        let _ = rename_with_backoff(&trash_dir, final_dir);
        return Err(err);
    }
    drop(guard);
    let _ = remove_path_with_backoff(&trash_dir);
    Ok(())
}

/// Sweeps any leftover `.trash-*` directories/files under `dir` using exponential backoff.
pub fn sweep_leftover_trash(dir: &Path) -> Result<Vec<PathBuf>, ExtensionError> {
    let _guard = TRASH_LOCK.lock();
    match fs::symlink_metadata(dir) {
        Ok(meta) if !meta.is_dir() || is_link(&meta) => return Ok(Vec::new()),
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(io_err(dir, err)),
        Ok(_) => {}
    }
    let mut removed = Vec::new();
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(removed),
        Err(err) => return Err(io_err(dir, err)),
    };
    for entry_res in entries {
        let entry = match entry_res {
            Ok(entry) => entry,
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(err) => return Err(io_err(dir, err)),
        };
        let name = entry.file_name();
        if name.to_string_lossy().starts_with(TRASH_PREFIX) {
            let path = entry.path();
            remove_path_with_backoff(&path)?;
            removed.push(path);
        }
    }
    Ok(removed)
}

pub fn write_file_atomic(
    target: &Path,
    content: &[u8],
    _label: &str,
) -> Result<(), ExtensionError> {
    let parent = target
        .parent()
        .ok_or_else(|| ExtensionError::InvalidState {
            reason: format!("missing parent directory for `{}`", target.display()),
        })?;
    fs::create_dir_all(parent).map_err(|err| io_err(parent, err))?;
    let tmp = parent.join(format!(".tmp-{}", generate_trash_uuid_hex()));
    let mut file = fs::File::create_new(&tmp).map_err(|err| io_err(&tmp, err))?;
    let result = std::io::Write::write_all(&mut file, content);
    drop(file);
    if let Err(err) = result {
        let _ = fs::remove_file(&tmp);
        return Err(io_err(&tmp, err));
    }
    if let Err(err) = rename_with_backoff(&tmp, target) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}
