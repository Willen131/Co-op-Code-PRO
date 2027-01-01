//! Internal cross-platform filesystem helpers for link safety and path resolution.

use std::fs::{self, Metadata};
use std::io;
use std::path::{Component, Path, PathBuf};

/// Returns true if `meta` is a symlink or a Windows NTFS reparse point (including junctions).
pub(crate) fn is_symlink_or_reparse_point(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

/// Returns `Ok(None)` when `path` does not exist; otherwise returns `lstat` metadata.
pub(crate) fn lstat_optional(path: &Path) -> io::Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// Removes a file, symlink, or Windows directory junction without following its target.
pub(crate) fn remove_entry_without_following(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => {
            let needs_rmdir = err.kind() == io::ErrorKind::PermissionDenied
                || err.kind() == io::ErrorKind::IsADirectory
                || cfg!(windows);
            if !needs_rmdir {
                return Err(err);
            }
            match fs::remove_dir(path) {
                Ok(()) => Ok(()),
                Err(dir_err) if dir_err.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(_) => Err(err),
            }
        }
    }
}

/// Resolves the current user's home directory without external crates.
pub(crate) fn home_directory() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Some(profile) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(profile));
        }
        if let (Some(drive), Some(path)) = (std::env::var_os("HOMEDRIVE"), std::env::var_os("HOMEPATH"))
        {
            let mut combined = drive;
            combined.push(path);
            if !combined.is_empty() {
                return Some(PathBuf::from(combined));
            }
        }
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }
}

/// Lexically resolves `path` against `base` (collapsing `.` and `..`) without touching disk.
pub(crate) fn lexical_resolve(base: &Path, path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    };
    let mut out = PathBuf::new();
    for comp in joined.components() {
        match comp {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                }
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    out
}

/// Resolves `path` against the current working directory lexically.
pub(crate) fn resolve_against_cwd(path: &Path) -> PathBuf {
    if path.is_absolute() {
        lexical_resolve(Path::new(""), path)
    } else if let Ok(cwd) = std::env::current_dir() {
        lexical_resolve(&cwd, path)
    } else {
        lexical_resolve(Path::new(""), path)
    }
}

const MAX_SYMLINK_HOPS: usize = 16;

fn has_windows_drive_prefix(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || bytes[2] == b'/' || bytes[2] == b'\\')
}

fn is_bare_drive(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn is_drive_root(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'/'
}

fn collapse_slashes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_slash = false;
    for ch in input.chars() {
        if ch == '/' {
            if !prev_slash {
                out.push('/');
            }
            prev_slash = true;
        } else {
            out.push(ch);
            prev_slash = false;
        }
    }
    out
}

fn try_realpath(target: &Path) -> Option<PathBuf> {
    let canonical = fs::canonicalize(target).ok()?;
    let raw = canonical.to_string_lossy();
    Some(PathBuf::from(
        coop_primitives::strip_win32_verbatim_prefix(&raw).into_owned(),
    ))
}

fn resolve_following_links(initial: PathBuf) -> PathBuf {
    let mut current = initial;
    for _ in 0..MAX_SYMLINK_HOPS {
        if let Some(direct) = try_realpath(&current) {
            return direct;
        }
        let mut tail: Vec<std::ffi::OsString> = Vec::new();
        let mut cursor = current.clone();
        let redirected = loop {
            if let Some(real) = try_realpath(&cursor) {
                let mut out = real;
                for seg in tail.into_iter().rev() {
                    out.push(seg);
                }
                return out;
            }
            if let Ok(meta) = fs::symlink_metadata(&cursor)
                && is_symlink_or_reparse_point(&meta)
                && let Ok(target) = fs::read_link(&cursor)
            {
                let parent = cursor.parent().unwrap_or_else(|| Path::new(""));
                let mut next = lexical_resolve(parent, &target);
                for seg in tail.into_iter().rev() {
                    next.push(seg);
                }
                break Some(next);
            }
            let Some(parent) = cursor.parent() else {
                return current;
            };
            if parent == cursor {
                return current;
            }
            if let Some(name) = cursor.file_name() {
                tail.push(name.to_os_string());
            }
            cursor = parent.to_path_buf();
        };
        match redirected {
            Some(next) => current = next,
            None => return current,
        }
    }
    current
}

#[cfg(not(windows))]
fn normalize_foreign_windows_drive_path(raw: &str) -> String {
    let unified = raw.replace('\\', "/");
    let drive = unified[..2].to_ascii_lowercase();
    let rest = unified.get(2..).unwrap_or("");
    let mut parts: Vec<&str> = Vec::new();
    for seg in rest.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                let _ = parts.pop();
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        format!("{drive}/")
    } else {
        format!("{drive}/{}", parts.join("/").to_lowercase())
    }
}

/// Canonicalizes or lexically resolves `path`, strips Win32 `\\?\` verbatim prefixes,
/// unifies separators to `/`, and lowercases Windows paths for safe cross-drive comparison.
pub fn canonical_path_key(path: &Path) -> Option<String> {
    if path.as_os_str().is_empty() {
        return None;
    }
    let raw = path.to_string_lossy();
    let stripped = coop_primitives::strip_win32_verbatim_prefix(raw.as_ref());
    if stripped.trim().is_empty() {
        return None;
    }
    #[cfg(not(windows))]
    if has_windows_drive_prefix(stripped.as_ref()) {
        return Some(normalize_foreign_windows_drive_path(stripped.as_ref()));
    }
    let resolved = resolve_against_cwd(Path::new(stripped.as_ref()));
    let real = resolve_following_links(resolved);
    let real_str = real.to_string_lossy();
    let clean = coop_primitives::strip_win32_verbatim_prefix(real_str.as_ref());
    let mut unified = clean.replace('\\', "/");
    if unified.starts_with("//") {
        let tail = collapse_slashes(&unified[2..]);
        unified = format!("//{tail}");
    } else {
        unified = collapse_slashes(&unified);
    }
    if cfg!(windows) || has_windows_drive_prefix(&unified) {
        unified = unified.to_lowercase();
    }
    if is_bare_drive(&unified) {
        return Some(format!("{unified}/"));
    }
    while unified.len() > 1 && unified.ends_with('/') && !is_drive_root(&unified) && unified != "//"
    {
        unified.pop();
    }
    if unified.is_empty() {
        None
    } else {
        Some(unified)
    }
}

/// Returns true when `candidate` lies at depth 1 (`<root>/<id>`) or depth 2
/// (`<root>/<repo>/<branch-hash>`) under any `managed_roots` entry, allowing the roots
/// themselves to sit under symlinks or mount points while blocking escapes outside `root`.
pub fn is_managed_worktree_checkout(candidate: &Path, managed_roots: &[PathBuf]) -> bool {
    let Some(cand_key) = canonical_path_key(candidate) else {
        return false;
    };
    if let Ok(Some(meta)) = lstat_optional(candidate)
        && is_symlink_or_reparse_point(&meta)
    {
        return false;
    }
    for root in managed_roots {
        let Some(root_key) = canonical_path_key(root) else {
            continue;
        };
        let rel = if root_key.ends_with('/') {
            cand_key.strip_prefix(&root_key)
        } else {
            cand_key
                .strip_prefix(&root_key)
                .and_then(|rest| rest.strip_prefix('/'))
        };
        let Some(rel) = rel else {
            continue;
        };
        let segments: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
        if !matches!(segments.len(), 1 | 2)
            || segments.iter().any(|s| *s == "." || *s == "..")
        {
            continue;
        }
        if let Some(real_root) = try_realpath(root) {
            let mut cursor = real_root;
            let mut internal_link = false;
            for seg in &segments {
                cursor.push(seg);
                if let Ok(Some(meta)) = lstat_optional(&cursor)
                    && is_symlink_or_reparse_point(&meta)
                {
                    internal_link = true;
                    break;
                }
            }
            if internal_link {
                continue;
            }
        }
        return true;
    }
    false
}

/// Recursively unlinks symlinks and Windows directory junctions inside `root`
/// without following them or deleting external targets.
pub fn unlink_internal_links(root: &Path) -> io::Result<()> {
    let Some(root_meta) = lstat_optional(root)? else {
        return Ok(());
    };
    if is_symlink_or_reparse_point(&root_meta) || !root_meta.is_dir() {
        return Ok(());
    }
    let root_real = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let Some(root_key) = canonical_path_key(&root_real) else {
        return Ok(());
    };
    let root_prefix = if root_key.ends_with('/') {
        root_key
    } else {
        format!("{root_key}/")
    };

    let mut pending: Vec<PathBuf> = Vec::new();
    for entry in fs::read_dir(&root_real)? {
        pending.push(entry?.path());
    }
    while let Some(current) = pending.pop() {
        let Some(meta) = lstat_optional(&current)? else {
            continue;
        };
        let is_link = is_symlink_or_reparse_point(&meta);
        let escapes = !is_link
            && meta.is_dir()
            && canonical_path_key(&current).is_none_or(|key| !key.starts_with(&root_prefix));
        if is_link || escapes {
            remove_entry_without_following(&current)?;
            continue;
        }
        if meta.is_dir()
            && canonical_path_key(&current).is_some_and(|key| key.starts_with(&root_prefix))
        {
            for entry in fs::read_dir(&current)? {
                pending.push(entry?.path());
            }
        }
    }
    Ok(())
}
