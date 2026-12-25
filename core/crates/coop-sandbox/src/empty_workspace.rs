//! Folderless read-only empty-workspace sandbox manager with keyed leases and link-escape guards.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use coop_primitives::{strip_win32_verbatim_prefix, to_safe_workspace_segment};
use parking_lot::Mutex as SyncMutex;
use tokio::sync::Mutex as AsyncMutex;

use crate::SandboxError;
use crate::fs_util::{
    home_directory, is_symlink_or_reparse_point, lstat_optional, remove_entry_without_following,
    resolve_against_cwd,
};

pub const EMPTY_WORKSPACES_DIRNAME: &str = "empty-workspaces";

fn normalized_cmp_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = strip_win32_verbatim_prefix(&raw);
    let mut unified = stripped.replace('\\', "/");
    if cfg!(windows) {
        unified = unified.to_ascii_lowercase();
    }
    while unified.len() > 1
        && unified.ends_with('/')
        && !(unified.len() == 3
            && unified.as_bytes()[0].is_ascii_alphabetic()
            && unified.as_bytes()[1] == b':')
    {
        unified.pop();
    }
    unified
}

fn same_path(left: &Path, right: &Path) -> bool {
    normalized_cmp_path(left) == normalized_cmp_path(right)
}

fn is_filesystem_root(path: &Path) -> bool {
    path.parent().is_none() || path.parent().is_some_and(|parent| same_path(parent, path))
}

fn assert_safe_workspace_path(
    workspace_path: &Path,
    base_root: &Path,
    home: Option<&Path>,
) -> Result<(), SandboxError> {
    let parent_matches = workspace_path
        .parent()
        .is_some_and(|parent| same_path(parent, base_root));
    let is_home = home.is_some_and(|h| same_path(workspace_path, h));
    if same_path(workspace_path, base_root)
        || !parent_matches
        || is_filesystem_root(workspace_path)
        || is_home
    {
        return Err(SandboxError::UnsafeWorkspacePath {
            path: workspace_path.display().to_string(),
            reason: String::from("workspace path must be a direct child of empty-workspaces root"),
        });
    }
    Ok(())
}

fn workspace_location(state_dir: &Path, thread_id: &str) -> Result<(PathBuf, PathBuf), SandboxError> {
    let raw_state = state_dir.to_string_lossy();
    let trimmed = raw_state.trim();
    if trimmed.is_empty() {
        return Err(SandboxError::UnsafeWorkspacePath {
            path: String::new(),
            reason: String::from("state_dir must be a non-empty path"),
        });
    }
    let resolved_state = resolve_against_cwd(Path::new(trimmed));
    let base_root = resolved_state.join(EMPTY_WORKSPACES_DIRNAME);
    let segment = to_safe_workspace_segment(thread_id);
    let workspace_path = base_root.join(segment);
    let home = home_directory();
    assert_safe_workspace_path(&workspace_path, &base_root, home.as_deref())?;
    Ok((base_root, workspace_path))
}

pub fn resolve_read_only_empty_workspace_path(
    state_dir: &Path,
    thread_id: &str,
) -> Result<PathBuf, SandboxError> {
    Ok(workspace_location(state_dir, thread_id)?.1)
}

fn assert_real_base(base_root: &Path) -> Result<bool, SandboxError> {
    let stat = lstat_optional(base_root).map_err(|source| SandboxError::Io {
        operation: "lstat",
        path: base_root.to_path_buf(),
        source,
    })?;
    let Some(meta) = stat else {
        return Ok(false);
    };
    if is_symlink_or_reparse_point(&meta) || !meta.is_dir() {
        return Err(SandboxError::UnsafeWorkspacePath {
            path: base_root.display().to_string(),
            reason: String::from("base root must be a real non-symlink directory"),
        });
    }
    Ok(true)
}

fn assert_no_link_escape(workspace_path: &Path, base_root: &Path) -> Result<(), SandboxError> {
    if !assert_real_base(base_root)? {
        return Err(SandboxError::UnsafeWorkspacePath {
            path: workspace_path.display().to_string(),
            reason: String::from("missing real empty-workspaces base root"),
        });
    }
    let meta = fs::symlink_metadata(workspace_path).map_err(|source| SandboxError::Io {
        operation: "lstat",
        path: workspace_path.to_path_buf(),
        source,
    })?;
    if is_symlink_or_reparse_point(&meta) || !meta.is_dir() {
        return Err(SandboxError::UnsafeWorkspacePath {
            path: workspace_path.display().to_string(),
            reason: String::from("workspace entry must be a real directory, not a link"),
        });
    }
    let real_workspace = fs::canonicalize(workspace_path).map_err(|source| SandboxError::Io {
        operation: "canonicalize",
        path: workspace_path.to_path_buf(),
        source,
    })?;
    let real_base = fs::canonicalize(base_root).map_err(|source| SandboxError::Io {
        operation: "canonicalize",
        path: base_root.to_path_buf(),
        source,
    })?;
    let real_home = home_directory().map(|h| fs::canonicalize(&h).unwrap_or(h));
    assert_safe_workspace_path(&real_workspace, &real_base, real_home.as_deref())
}

#[derive(Debug, Clone)]
pub struct EmptySandboxManager {
    state_dir: PathBuf,
    leases: Arc<SyncMutex<HashMap<String, Arc<AsyncMutex<()>>>>>,
}

impl EmptySandboxManager {
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self {
            state_dir: state_dir.into(),
            leases: Arc::new(SyncMutex::new(HashMap::new())),
        }
    }

    pub fn resolve_path(&self, thread_id: &str) -> Result<PathBuf, SandboxError> {
        resolve_read_only_empty_workspace_path(&self.state_dir, thread_id)
    }

    fn lease_for(&self, workspace_path: &Path) -> Arc<AsyncMutex<()>> {
        let key = normalized_cmp_path(workspace_path);
        let mut map = self.leases.lock();
        Arc::clone(
            map.entry(key)
                .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
        )
    }

    pub async fn ensure(&self, thread_id: &str) -> Result<PathBuf, SandboxError> {
        let (base_root, workspace_path) = workspace_location(&self.state_dir, thread_id)?;
        let lease = self.lease_for(&workspace_path);
        let guard = lease.lock_owned().await;
        let ws = workspace_path.clone();
        let handle = tokio::task::spawn_blocking(move || {
            let _hold = guard;
            let _ = assert_real_base(&base_root)?;
            fs::create_dir_all(&base_root).map_err(|source| SandboxError::Io {
                operation: "create_dir_all",
                path: base_root.clone(),
                source,
            })?;
            if !assert_real_base(&base_root)? {
                return Err(SandboxError::UnsafeWorkspacePath {
                    path: base_root.display().to_string(),
                    reason: String::from("missing read-only workspace root after creation"),
                });
            }
            if let Some(existing) = lstat_optional(&ws).map_err(|source| SandboxError::Io {
                operation: "lstat",
                path: ws.clone(),
                source,
            })? && (is_symlink_or_reparse_point(&existing) || !existing.is_dir())
            {
                remove_entry_without_following(&ws).map_err(|source| SandboxError::Io {
                    operation: "remove_link",
                    path: ws.clone(),
                    source,
                })?;
            }
            fs::create_dir_all(&ws).map_err(|source| SandboxError::Io {
                operation: "create_dir_all",
                path: ws.clone(),
                source,
            })?;
            assert_no_link_escape(&ws, &base_root)?;
            Ok(ws)
        });
        handle.await.map_err(|err| SandboxError::UnsafeWorkspacePath {
            path: workspace_path.display().to_string(),
            reason: format!("sandbox ensure task failed: {err}"),
        })?
    }

    pub async fn cleanup(&self, thread_id: &str) -> Result<(), SandboxError> {
        let (base_root, workspace_path) = workspace_location(&self.state_dir, thread_id)?;
        let lease = self.lease_for(&workspace_path);
        let guard = lease.lock_owned().await;
        let ws = workspace_path.clone();
        let handle = tokio::task::spawn_blocking(move || {
            let _hold = guard;
            if !assert_real_base(&base_root)? {
                return Ok(());
            }
            let Some(existing) = lstat_optional(&ws).map_err(|source| SandboxError::Io {
                operation: "lstat",
                path: ws.clone(),
                source,
            })?
            else {
                return Ok(());
            };
            if is_symlink_or_reparse_point(&existing) || !existing.is_dir() {
                return remove_entry_without_following(&ws).map_err(|source| SandboxError::Io {
                    operation: "remove_link",
                    path: ws.clone(),
                    source,
                });
            }
            assert_no_link_escape(&ws, &base_root)?;
            let mut last_err = None;
            for attempt in 0..=3 {
                match fs::remove_dir_all(&ws) {
                    Ok(()) => return Ok(()),
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                    Err(err) => {
                        last_err = Some(err);
                        if attempt < 3 {
                            std::thread::sleep(Duration::from_millis(50));
                        }
                    }
                }
            }
            Err(SandboxError::Io {
                operation: "remove_dir_all",
                path: ws,
                source: last_err.unwrap_or_else(|| {
                    std::io::Error::other("unknown empty workspace cleanup failure")
                }),
            })
        });
        handle.await.map_err(|err| SandboxError::UnsafeWorkspacePath {
            path: workspace_path.display().to_string(),
            reason: format!("sandbox cleanup task failed: {err}"),
        })?
    }
}
