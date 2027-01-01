//! Safe `.tar.zst` archive extractor with path-traversal, symlink/hardlink escape, and size guards.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use coop_primitives::is_windows_reserved_device_name;
use tar::{Archive, EntryType};
use zstd::stream::read::Decoder as ZstdDecoder;

use crate::{ExtensionError, io_err};

const DEFAULT_MAX_EXTRACTED_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const COPY_BUF_BYTES: usize = 64 * 1024;

pub fn extract_tar_zst_safely(
    archive_path: &Path,
    target_dir: &Path,
) -> Result<Vec<PathBuf>, ExtensionError> {
    extract_tar_zst_safely_with_limit(
        crate::verify::EMBEDDED_BROWSER_CEF_ID,
        archive_path,
        target_dir,
        DEFAULT_MAX_EXTRACTED_BYTES,
    )
}

pub(crate) fn extract_tar_zst_safely_with_limit(
    id: &str,
    archive_path: &Path,
    target_dir: &Path,
    max_extracted_bytes: u64,
) -> Result<Vec<PathBuf>, ExtensionError> {
    fs::create_dir_all(target_dir).map_err(|err| io_err(target_dir, err))?;
    let meta = fs::symlink_metadata(target_dir).map_err(|err| io_err(target_dir, err))?;
    if !meta.is_dir()
        || crate::trash_cleanup::is_link(&meta)
        || fs::read_dir(target_dir)
            .map_err(|err| io_err(target_dir, err))?
            .next()
            .is_some()
    {
        return Err(ExtensionError::UnsafePath {
            path: target_dir.display().to_string(),
            reason: "extraction requires an empty, unlinked directory".into(),
        });
    }
    let result = extract_inner(id, archive_path, target_dir, max_extracted_bytes);
    if result.is_err() {
        let _ = fs::remove_dir_all(target_dir);
    }
    result
}

fn extract_inner(
    id: &str,
    archive_path: &Path,
    target_dir: &Path,
    max_extracted_bytes: u64,
) -> Result<Vec<PathBuf>, ExtensionError> {
    let file = File::open(archive_path).map_err(|err| io_err(archive_path, err))?;
    let decoder = ZstdDecoder::new(file).map_err(|err| ExtensionError::ArchiveExtraction {
        id: id.to_owned(),
        reason: format!("invalid zstd stream: {err}"),
    })?;
    let mut archive = Archive::new(decoder);
    let entries = archive
        .entries()
        .map_err(|err| ExtensionError::ArchiveExtraction {
            id: id.to_owned(),
            reason: format!("failed to read tar entries: {err}"),
        })?;

    let mut extracted = Vec::new();
    let mut paths = HashMap::new();
    let mut regular = HashSet::new();
    let mut symlinks = Vec::new();
    let mut total_bytes = 0u64;
    let mut copy_buf = vec![0u8; COPY_BUF_BYTES];

    for entry_res in entries {
        let mut entry = entry_res.map_err(|err| ExtensionError::ArchiveExtraction {
            id: id.to_owned(),
            reason: format!("corrupt tar entry: {err}"),
        })?;
        let entry_type = entry.header().entry_type();
        let raw_path = entry
            .path()
            .map_err(|err| ExtensionError::UnsafePath {
                path: "<invalid-utf8>".to_owned(),
                reason: err.to_string(),
            })?
            .into_owned();
        let rel_path = validate_relative_archive_path(&raw_path)?;
        register_path(&rel_path, entry_type.is_dir(), &mut paths)?;
        let dest = target_dir.join(&rel_path);

        match entry_type {
            EntryType::Directory => {
                fs::create_dir_all(&dest).map_err(|err| io_err(&dest, err))?;
            }
            EntryType::Regular | EntryType::GNUSparse => {
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent).map_err(|err| io_err(parent, err))?;
                }
                let written = copy_bounded(
                    &mut entry,
                    &dest,
                    max_extracted_bytes,
                    &mut total_bytes,
                    &mut copy_buf,
                    id,
                )?;
                let _ = written;
                apply_unix_mode(&entry, &dest);
                regular.insert(rel_path);
                extracted.push(dest);
            }
            EntryType::Symlink => {
                let target = entry
                    .link_name()
                    .map_err(|err| ExtensionError::UnsafePath {
                        path: raw_path.display().to_string(),
                        reason: err.to_string(),
                    })?
                    .ok_or_else(|| ExtensionError::UnsafePath {
                        path: raw_path.display().to_string(),
                        reason: "symlink missing link target".to_owned(),
                    })?
                    .into_owned();
                let parent = rel_path.parent().unwrap_or_else(|| Path::new(""));
                validate_link_target(&raw_path, parent, &target)?;
                symlinks.push((dest.clone(), target));
                extracted.push(dest);
            }
            EntryType::Link => {
                let target = entry
                    .link_name()
                    .map_err(|err| ExtensionError::UnsafePath {
                        path: raw_path.display().to_string(),
                        reason: err.to_string(),
                    })?
                    .ok_or_else(|| ExtensionError::UnsafePath {
                        path: raw_path.display().to_string(),
                        reason: "hardlink missing link target".to_owned(),
                    })?
                    .into_owned();
                let resolved_rel = validate_relative_archive_path(&target)?;
                if !regular.contains(&resolved_rel) {
                    return Err(ExtensionError::UnsafePath {
                        path: raw_path.display().to_string(),
                        reason: "hardlink must reference a previously extracted regular file"
                            .into(),
                    });
                }
                let resolved_src = target_dir.join(&resolved_rel);
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent).map_err(|err| io_err(parent, err))?;
                }
                fs::hard_link(&resolved_src, &dest).map_err(|err| {
                    ExtensionError::ArchiveExtraction {
                        id: id.to_owned(),
                        reason: format!("hardlink `{}` failed: {err}", raw_path.display()),
                    }
                })?;
                extracted.push(dest);
            }
            _ => {
                return Err(ExtensionError::UnsafePath {
                    path: raw_path.display().to_string(),
                    reason: format!("disallowed archive entry type: {entry_type:?}"),
                });
            }
        }
    }
    // Validate every target before creating the first symlink. This also
    // checks components later cancelled by ".." against a link-free tree.
    for (dest, _) in &symlinks {
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|err| io_err(parent, err))?;
        }
    }
    for (dest, target) in &symlinks {
        let parent = dest.parent().unwrap_or(target_dir);
        if fs::symlink_metadata(parent.join(target)).is_err() {
            return Err(ExtensionError::UnsafePath {
                path: dest.display().to_string(),
                reason: "dangling or chained symlink target".into(),
            });
        }
    }
    for (dest, target) in symlinks {
        create_symlink(&target, &dest, id)?;
    }
    Ok(extracted)
}

pub(crate) fn bundle_archive_path(dir: &Path, filename: &str) -> Result<PathBuf, ExtensionError> {
    let unsafe_name = || ExtensionError::UnsafePath {
        path: filename.to_owned(),
        reason: "archiveFilename must name a regular file directly inside the bundle".into(),
    };
    if filename.contains(['/', '\\']) || filename.ends_with(['.', ' ']) {
        return Err(unsafe_name());
    }
    let path = dir.join(validate_relative_archive_path(Path::new(filename))?);
    let metadata = fs::symlink_metadata(&path).map_err(|err| io_err(&path, err))?;
    if !metadata.is_file() {
        return Err(unsafe_name());
    }
    Ok(path)
}

fn validate_relative_archive_path(raw: &Path) -> Result<PathBuf, ExtensionError> {
    let raw_str = raw.to_string_lossy();
    if raw_str.is_empty() || raw_str.contains('\0') {
        return Err(ExtensionError::UnsafePath {
            path: raw_str.into_owned(),
            reason: "empty path or NUL byte".to_owned(),
        });
    }
    if raw_str.starts_with('/') || raw_str.starts_with('\\') || raw_str.contains(':') {
        return Err(ExtensionError::UnsafePath {
            path: raw_str.into_owned(),
            reason: "absolute path or drive prefix".to_owned(),
        });
    }
    let mut normalized = PathBuf::new();
    for segment in raw_str.split(['/', '\\']) {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            return Err(ExtensionError::UnsafePath {
                path: raw_str.into_owned(),
                reason: "parent directory traversal".to_owned(),
            });
        }
        if segment.ends_with(['.', ' ']) || is_windows_reserved_device_name(segment) {
            let reason = format!("reserved device name `{segment}`");
            return Err(ExtensionError::UnsafePath {
                path: raw_str.into_owned(),
                reason,
            });
        }
        normalized.push(segment);
    }
    if normalized.as_os_str().is_empty() {
        return Err(ExtensionError::UnsafePath {
            path: raw_str.into_owned(),
            reason: "path resolves to empty".to_owned(),
        });
    }
    Ok(normalized)
}

fn validate_link_target(
    entry_path: &Path,
    base_dir: &Path,
    target: &Path,
) -> Result<(), ExtensionError> {
    let target_str = target.to_string_lossy();
    if target_str.is_empty()
        || target_str.contains('\0')
        || target_str.starts_with('/')
        || target_str.contains('\\')
        || target_str.contains(':')
    {
        return Err(ExtensionError::UnsafePath {
            path: entry_path.display().to_string(),
            reason: format!("link target `{target_str}` is absolute or invalid"),
        });
    }
    let mut depth = base_dir.components().count();
    for segment in target_str.split(['/', '\\']) {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            if depth == 0 {
                return Err(ExtensionError::UnsafePath {
                    path: entry_path.display().to_string(),
                    reason: format!("link target `{target_str}` escapes extraction root"),
                });
            }
            depth -= 1;
        } else if segment.ends_with(['.', ' ']) || is_windows_reserved_device_name(segment) {
            return Err(ExtensionError::UnsafePath {
                path: entry_path.display().to_string(),
                reason: format!("link target uses reserved device name `{segment}`"),
            });
        } else {
            depth += 1;
        }
    }
    Ok(())
}

// Record implicit directories too, so a later link cannot replace a parent,
// even on a filesystem with different case sensitivity from the build host.
fn register_path(
    path: &Path,
    directory: bool,
    paths: &mut HashMap<String, (PathBuf, bool)>,
) -> Result<(), ExtensionError> {
    let mut prefix = PathBuf::new();
    for part in path.components() {
        prefix.push(part);
        let is_dir = prefix != path || directory;
        let key = prefix.to_string_lossy().to_uppercase();
        if let Some((previous, was_dir)) = paths.get(&key) {
            if previous != &prefix || !was_dir || !is_dir {
                return Err(ExtensionError::UnsafePath {
                    path: path.display().to_string(),
                    reason: "duplicate, case alias or non-directory ancestor".into(),
                });
            }
        } else {
            paths.insert(key, (prefix.clone(), is_dir));
        }
    }
    Ok(())
}

fn copy_bounded<R: Read>(
    reader: &mut R,
    dest: &Path,
    max_extracted_bytes: u64,
    total_bytes: &mut u64,
    buf: &mut [u8],
    id: &str,
) -> Result<u64, ExtensionError> {
    let mut out = File::create_new(dest).map_err(|err| io_err(dest, err))?;
    let mut written = 0u64;
    loop {
        let n = reader
            .read(buf)
            .map_err(|err| ExtensionError::ArchiveExtraction {
                id: id.to_owned(),
                reason: format!("read error: {err}"),
            })?;
        if n == 0 {
            break;
        }
        *total_bytes =
            total_bytes
                .checked_add(n as u64)
                .ok_or_else(|| ExtensionError::ArchiveExtraction {
                    id: id.to_owned(),
                    reason: "extracted size overflow".to_owned(),
                })?;
        if *total_bytes > max_extracted_bytes {
            return Err(ExtensionError::ArchiveExtraction {
                id: id.to_owned(),
                reason: format!("extracted archive exceeds limit of {max_extracted_bytes} bytes"),
            });
        }
        let slice = buf.get(..n).ok_or_else(|| ExtensionError::InvalidState {
            reason: "archive buffer read exceeded length".to_owned(),
        })?;
        out.write_all(slice).map_err(|err| io_err(dest, err))?;
        written = written.saturating_add(n as u64);
    }
    out.flush().map_err(|err| io_err(dest, err))?;
    Ok(written)
}

#[cfg(unix)]
fn create_symlink(target: &Path, dest: &Path, id: &str) -> Result<(), ExtensionError> {
    std::os::unix::fs::symlink(target, dest).map_err(|err| ExtensionError::ArchiveExtraction {
        id: id.to_owned(),
        reason: format!("symlink `{}` failed: {err}", dest.display()),
    })
}

#[cfg(windows)]
fn create_symlink(_target: &Path, dest: &Path, id: &str) -> Result<(), ExtensionError> {
    Err(ExtensionError::ArchiveExtraction {
        id: id.to_owned(),
        reason: format!(
            "symlinks are not supported in Windows extension archives: `{}`",
            dest.display()
        ),
    })
}

#[cfg(unix)]
fn apply_unix_mode<R: Read>(entry: &tar::Entry<'_, R>, dest: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(mode) = entry.header().mode() {
        let safe_mode = mode & 0o755;
        let _ = fs::set_permissions(dest, fs::Permissions::from_mode(safe_mode));
    }
}

#[cfg(not(unix))]
fn apply_unix_mode<R: Read>(_entry: &tar::Entry<'_, R>, _dest: &Path) {}
