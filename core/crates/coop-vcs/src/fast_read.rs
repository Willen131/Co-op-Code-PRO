use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::error::VcsError;
use crate::process::{
    run_git_sync_git_dirs, run_git_sync_rev_parse, run_git_sync_symbolic_head,
};
use crate::types::{GitDirLayout, HeadSnapshot};

const MAX_SYMREF_DEPTH: usize = 8;

pub(crate) fn fast_read_head_and_ref(
    repo_dir: &Path,
    ref_name: Option<&str>,
) -> Result<HeadSnapshot, VcsError> {
    let (git_dir, common_dir) = resolve_git_dirs(repo_dir)?;
    if needs_git_fallback(&git_dir, &common_dir) {
        return fallback_read(repo_dir, git_dir, common_dir, ref_name);
    }

    let (head_ref, head_oid) = match read_head(&git_dir, &common_dir) {
        Ok(res) => res,
        Err(_) => return fallback_read(repo_dir, git_dir, common_dir, ref_name),
    };

    let (target_ref, target_oid) = match ref_name {
        Some(name) => match resolve_ref(&git_dir, &common_dir, name, 0) {
            Ok(oid) => (Some(name.to_string()), oid),
            Err(_) => return fallback_read(repo_dir, git_dir, common_dir, ref_name),
        },
        None => (None, None),
    };

    Ok(HeadSnapshot {
        git_dir,
        common_dir,
        head_oid,
        head_ref,
        target_ref,
        target_oid,
        used_fallback: false,
    })
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else {
                    out.push(comp);
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// Checks whether `dir` is a git worktree or submodule root, accepting both `.git` directories
/// and `.git` files pointing to an existing gitdir.
pub fn has_git_root_marker(dir: &Path) -> bool {
    let dot_git = dir.join(".git");
    if dot_git.is_dir() {
        return true;
    }
    if dot_git.is_file()
        && let Ok(raw) = fs::read_to_string(&dot_git)
        && let Some(git_dir) = parse_gitdir_file(dir, &raw)
    {
        return normalize_lexical(&git_dir).is_dir();
    }
    false
}

/// Resolves worktree root, per-worktree `git_dir`, and shared `common_dir` for normal repos,
/// linked git worktrees (`.git` file + `commondir`), and submodules (`.git` file).
/// Falls back to `git rev-parse --git-common-dir` when direct disk resolution is inconclusive.
pub fn resolve_git_dir_layout(start_dir: &Path) -> Result<GitDirLayout, VcsError> {
    let mut cur = Some(start_dir);
    while let Some(dir) = cur {
        let dot_git = dir.join(".git");
        if dot_git.is_dir() {
            let has_commondir = dot_git.join("commondir").is_file();
            let common = read_commondir(&dot_git)
                .map(|p| normalize_lexical(&p))
                .unwrap_or_else(|| dot_git.clone());
            if common.is_dir() {
                let is_linked_worktree = has_commondir || dot_git != common;
                return Ok(GitDirLayout {
                    worktree_root: dir.to_path_buf(),
                    git_dir: dot_git,
                    common_dir: common,
                    is_linked_worktree,
                });
            }
            break;
        }
        if dot_git.is_file() {
            if let Ok(raw) = fs::read_to_string(&dot_git)
                && let Some(parsed) = parse_gitdir_file(dir, &raw)
            {
                let git_dir = normalize_lexical(&parsed);
                if git_dir.is_dir() {
                    let has_commondir = git_dir.join("commondir").is_file();
                    let common = read_commondir(&git_dir)
                        .map(|p| normalize_lexical(&p))
                        .unwrap_or_else(|| git_dir.clone());
                    if common.is_dir() {
                        let is_linked_worktree = has_commondir || git_dir != common;
                        return Ok(GitDirLayout {
                            worktree_root: dir.to_path_buf(),
                            git_dir,
                            common_dir: common,
                            is_linked_worktree,
                        });
                    }
                }
            }
            break;
        }
        cur = dir.parent();
    }
    if start_dir.is_dir()
        && let Ok(Some((worktree_root, git_dir, common_dir))) = run_git_sync_git_dirs(start_dir)
    {
        let is_linked_worktree = git_dir != common_dir || git_dir.join("commondir").is_file();
        return Ok(GitDirLayout {
            worktree_root,
            git_dir,
            common_dir,
            is_linked_worktree,
        });
    }
    Err(VcsError::NotAGitRepository {
        path: start_dir.to_path_buf(),
    })
}

fn resolve_git_dirs(start_dir: &Path) -> Result<(PathBuf, PathBuf), VcsError> {
    let layout = resolve_git_dir_layout(start_dir)?;
    Ok((layout.git_dir, layout.common_dir))
}

fn parse_gitdir_file(base_dir: &Path, content: &str) -> Option<PathBuf> {
    let line = content
        .strip_prefix('\u{feff}')
        .unwrap_or(content)
        .lines()
        .next()?
        .trim();
    let rest = line.strip_prefix("gitdir:")?.trim();
    if rest.is_empty() {
        return None;
    }
    let path = PathBuf::from(rest);
    if path.is_absolute() {
        Some(path)
    } else {
        Some(base_dir.join(path))
    }
}

fn read_commondir(git_dir: &Path) -> Option<PathBuf> {
    let commondir_file = git_dir.join("commondir");
    let raw = fs::read_to_string(&commondir_file).ok()?;
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(&raw).trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = PathBuf::from(trimmed);
    Some(if path.is_absolute() {
        path
    } else {
        git_dir.join(path)
    })
}

fn needs_git_fallback(git_dir: &Path, common_dir: &Path) -> bool {
    if common_dir.join("objects").join("info").join("alternates").exists() {
        return true;
    }
    if git_dir.join("reftable").exists() || common_dir.join("reftable").exists() {
        return true;
    }
    let config_path = common_dir.join("config");
    if let Ok(cfg) = fs::read_to_string(config_path) {
        let lower = cfg.to_ascii_lowercase();
        if lower.contains("refstorage") && lower.contains("reftable") {
            return true;
        }
    }
    false
}

fn is_hex_oid(value: &str) -> bool {
    (value.len() == 40 || value.len() == 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn read_head(
    git_dir: &Path,
    common_dir: &Path,
) -> Result<(Option<String>, Option<String>), VcsError> {
    let head_path = git_dir.join("HEAD");
    let raw = fs::read_to_string(&head_path).map_err(|e| VcsError::io(&head_path, e))?;
    let trimmed = raw.trim();
    if let Some(target) = trimmed.strip_prefix("ref:") {
        let ref_name = target.trim();
        let oid = resolve_ref(git_dir, common_dir, ref_name, 0)?;
        return Ok((Some(ref_name.to_string()), oid));
    }
    if is_hex_oid(trimmed) {
        return Ok((None, Some(trimmed.to_ascii_lowercase())));
    }
    Err(VcsError::InvalidPath {
        path: head_path.to_string_lossy().to_string(),
        reason: "unrecognized HEAD format".to_string(),
    })
}

fn is_safe_ref_rel(name: &str) -> bool {
    if name.is_empty() || name.starts_with('/') || name.contains('\\') || name.contains('\0') {
        return false;
    }
    name.split('/').all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

fn resolve_ref(
    git_dir: &Path,
    common_dir: &Path,
    ref_name: &str,
    depth: usize,
) -> Result<Option<String>, VcsError> {
    if depth >= MAX_SYMREF_DEPTH {
        return Err(VcsError::InvalidPath {
            path: ref_name.to_string(),
            reason: "symbolic ref depth exceeded".to_string(),
        });
    }
    if !is_safe_ref_rel(ref_name) {
        return Err(VcsError::InvalidPath {
            path: ref_name.to_string(),
            reason: "unsafe ref name".to_string(),
        });
    }

    let candidates = if git_dir == common_dir {
        vec![git_dir]
    } else {
        vec![git_dir, common_dir]
    };

    for base in candidates {
        let loose = base.join(ref_name);
        if loose.is_file() {
            let raw = fs::read_to_string(&loose).map_err(|e| VcsError::io(&loose, e))?;
            let trimmed = raw.trim();
            if let Some(target) = trimmed.strip_prefix("ref:") {
                return resolve_ref(git_dir, common_dir, target.trim(), depth + 1);
            }
            if is_hex_oid(trimmed) {
                return Ok(Some(trimmed.to_ascii_lowercase()));
            }
            return Err(VcsError::InvalidPath {
                path: loose.to_string_lossy().to_string(),
                reason: "invalid loose ref contents".to_string(),
            });
        }
    }

    Ok(read_packed_ref(common_dir, ref_name))
}

fn read_packed_ref(common_dir: &Path, target: &str) -> Option<String> {
    let packed = common_dir.join("packed-refs");
    let content = fs::read_to_string(packed).ok()?;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('^') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(oid) = parts.next() else {
            continue;
        };
        let Some(name) = parts.next() else {
            continue;
        };
        if name == target && is_hex_oid(oid) {
            return Some(oid.to_ascii_lowercase());
        }
    }
    None
}

fn fallback_read(
    repo_dir: &Path,
    git_dir: PathBuf,
    common_dir: PathBuf,
    ref_name: Option<&str>,
) -> Result<HeadSnapshot, VcsError> {
    let head_oid = run_git_sync_rev_parse(repo_dir, "HEAD")?;
    let head_ref = run_git_sync_symbolic_head(repo_dir);
    let (target_ref, target_oid) = match ref_name {
        Some(name) => (Some(name.to_string()), run_git_sync_rev_parse(repo_dir, name)?),
        None => (None, None),
    };
    Ok(HeadSnapshot {
        git_dir,
        common_dir,
        head_oid,
        head_ref,
        target_ref,
        target_oid,
        used_fallback: true,
    })
}
