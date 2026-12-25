//! 16-hop symlink-aware path normalization and containment checks.

use std::fs;
use std::path::{Path, PathBuf};

use coop_primitives::strip_win32_verbatim_prefix;

use crate::fs_util::{is_symlink_or_reparse_point, lexical_resolve, resolve_against_cwd};
use crate::readonly_guard::MAX_SYMLINK_HOPS;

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

fn try_realpath(target: &Path) -> Option<PathBuf> {
    let canonical = fs::canonicalize(target).ok()?;
    let raw = canonical.to_string_lossy();
    Some(PathBuf::from(strip_win32_verbatim_prefix(&raw).into_owned()))
}

fn resolve_path_following_symlinks(resolved: PathBuf, max_symlink_hops: usize) -> PathBuf {
    let mut current = resolved;
    for _ in 0..max_symlink_hops {
        if let Some(direct) = try_realpath(&current) {
            return direct;
        }
        let mut pending_segments: Vec<std::ffi::OsString> = Vec::new();
        let mut cursor = current.clone();
        let redirected = loop {
            if let Some(real) = try_realpath(&cursor) {
                let mut out = real;
                for seg in pending_segments.into_iter().rev() {
                    out.push(seg);
                }
                return out;
            }
            if let Ok(meta) = fs::symlink_metadata(&cursor)
                && is_symlink_or_reparse_point(&meta)
                && let Ok(link_target) = fs::read_link(&cursor)
            {
                let parent = cursor.parent().unwrap_or_else(|| Path::new(""));
                let mut next_base = lexical_resolve(parent, &link_target);
                for seg in pending_segments.into_iter().rev() {
                    next_base.push(seg);
                }
                break Some(next_base);
            }
            let Some(parent) = cursor.parent() else {
                return current;
            };
            if parent == cursor {
                return current;
            }
            if let Some(name) = cursor.file_name() {
                pending_segments.push(name.to_os_string());
            }
            cursor = parent.to_path_buf();
        };
        let Some(next) = redirected else {
            return current;
        };
        current = next;
    }
    current
}

fn normalize_win32_lexical(raw: &str) -> String {
    if is_bare_drive(raw) {
        return format!("{raw}/");
    }
    let replaced = raw.replace('\\', "/");
    let drive = &replaced[..2];
    let rest = &replaced[2..];
    let has_root = rest.starts_with('/');
    let mut stack: Vec<&str> = Vec::new();
    for seg in rest.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            let _ = stack.pop();
        } else {
            stack.push(seg);
        }
    }
    if has_root {
        format!("{drive}/{}", stack.join("/"))
    } else {
        format!("{drive}{}", stack.join("/"))
    }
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

pub fn normalize_path_for_guard(raw_path: &str) -> String {
    let trimmed = strip_win32_verbatim_prefix(raw_path.trim());
    if trimmed.is_empty() {
        return String::new();
    }
    let is_windows_host = cfg!(windows);
    let has_win_drive = has_windows_drive_prefix(&trimmed);
    let candidate = if has_win_drive && !is_windows_host {
        normalize_win32_lexical(&trimmed)
    } else {
        let resolved = resolve_against_cwd(Path::new(trimmed.as_ref()));
        resolve_path_following_symlinks(resolved, MAX_SYMLINK_HOPS)
            .to_string_lossy()
            .into_owned()
    };
    let mut unified = candidate.replace('\\', "/");
    if unified.starts_with("//") {
        let tail = collapse_slashes(&unified[2..]);
        unified = format!("//{tail}");
    } else {
        unified = collapse_slashes(&unified);
    }
    if is_windows_host || has_windows_drive_prefix(&unified) {
        unified = unified.to_lowercase();
    }
    if is_bare_drive(&unified) {
        return format!("{unified}/");
    }
    while unified.len() > 1 && unified.ends_with('/') && !is_drive_root(&unified) {
        unified.pop();
    }
    unified
}

pub fn is_path_inside_dir(target_path: &str, dir_path: &str) -> bool {
    let norm_target = normalize_path_for_guard(target_path);
    let norm_dir = normalize_path_for_guard(dir_path);
    if norm_target.is_empty() || norm_dir.is_empty() {
        return false;
    }
    let prefix = if norm_dir.ends_with('/') {
        norm_dir.clone()
    } else {
        format!("{norm_dir}/")
    };
    norm_target == norm_dir || norm_target.starts_with(&prefix)
}
