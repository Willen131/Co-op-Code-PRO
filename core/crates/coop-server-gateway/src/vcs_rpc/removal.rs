//! Shared worktree ownership checks for RPCs and storage cleanup.
use super::*;

fn is_drive_only(value: &str) -> bool {
    matches!(value.as_bytes(), [drive, b':'] if drive.is_ascii_alphabetic())
}

fn trim_trailing_separators(raw: &str) -> &Path {
    let trimmed = raw.trim_end_matches(['/', '\\']);
    if trimmed.is_empty()
        || is_drive_only(trimmed)
        || trimmed.strip_prefix(r"\\?\").is_some_and(is_drive_only)
    {
        Path::new(raw)
    } else {
        Path::new(trimmed)
    }
}

fn is_filesystem_root_key(key: &str) -> bool {
    matches!(key.as_bytes(), [b'/'] | [b'/', b'/'])
        || matches!(key.as_bytes(), [drive, b':', b'/'] if drive.is_ascii_alphabetic())
}

fn valid_managed_root_setting(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Ok(expanded) = crate::workspace_files::expand(trimmed) else {
        return false;
    };
    if !expanded.is_absolute()
        || expanded.parent().is_none()
        || expanded
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return false;
    }
    crate::workspace_roots::canonical_key(&expanded)
        .is_some_and(|key| !is_filesystem_root_key(&key))
}

pub(crate) fn sanitize_worktree_settings(mut settings: Value) -> Value {
    if let Some(obj) = settings.as_object_mut() {
        let keep_primary = obj
            .get("worktreesDirectory")
            .and_then(Value::as_str)
            .is_some_and(valid_managed_root_setting);
        if !keep_primary {
            obj.insert("worktreesDirectory".into(), Value::String(String::new()));
        }
        let prev: Vec<Value> = obj
            .get("previousWorktreesDirectories")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|raw| valid_managed_root_setting(raw))
            .map(|raw| Value::String(raw.trim().to_owned()))
            .collect();
        obj.insert("previousWorktreesDirectories".into(), Value::Array(prev));
    }
    settings
}

pub(crate) async fn clean_linked_checkout(sqlite: &SqliteKernel, root: &Path, path: &Path) -> bool {
    let Ok(target) = git::checked_directory(path) else {
        return false;
    };
    if !crate::workspace_roots::same_path(path, &target)
        || !matches!(
            is_project_or_main_root(sqlite, root, root, &target),
            Ok(false)
        )
    {
        return false;
    }
    let Ok(admin) = git::verify_linked(root, &target).await else {
        return false;
    };
    if !matches!(admin.join("locked").try_exists(), Ok(false)) {
        return false;
    }
    crate::scheduled::worktree::git(
        &target,
        &[
            "--no-optional-locks",
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--ignored",
            "--ignore-submodules=none",
        ],
    )
    .await
    .is_ok_and(|status| status.is_empty())
}

fn is_project_or_main_root(
    sqlite: &SqliteKernel,
    dir: &Path,
    workspace_cwd: &Path,
    target: &Path,
) -> RpcResult<bool> {
    if crate::workspace_roots::path_within(dir, target)
        || crate::workspace_roots::path_within(workspace_cwd, target)
    {
        return Ok(true);
    }
    if let Ok(layout) = coop_vcs::resolve_git_dir_layout(dir)
        && layout.common_dir.file_name() == Some(std::ffi::OsStr::new(".git"))
        && let Some(main_root) = layout.common_dir.parent()
        && crate::workspace_roots::path_within(main_root, target)
    {
        return Ok(true);
    }
    let projects = sqlite
        .read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT workspace_root FROM projection_projects WHERE deleted_at IS NULL",
            )?;
            Ok(stmt
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .map_err(|_| forbidden("Could not verify registered project roots"))?;
    for root in projects {
        let trimmed = root.trim();
        if trimmed.is_empty() {
            continue;
        }
        let expanded = crate::workspace_files::expand(trimmed)
            .unwrap_or_else(|_| trim_trailing_separators(trimmed).to_path_buf());
        if expanded.is_absolute() && crate::workspace_roots::path_within(&expanded, target) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn has_active_worktree_thread(sqlite: &SqliteKernel, target: &Path) -> RpcResult<bool> {
    let paths = sqlite
        .read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT DISTINCT json_extract(t.payload_json, '$.worktreePath')
                 FROM orchestration_v2_projection_threads t
                 LEFT JOIN projection_projects p ON p.project_id = t.project_id
                 WHERE t.deleted_at IS NULL
                   AND (p.project_id IS NULL OR p.deleted_at IS NULL)
                   AND json_valid(t.payload_json)
                   AND json_type(t.payload_json, '$.worktreePath') = 'text'",
            )?;
            Ok(stmt
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .map_err(|_| forbidden("Could not verify active worktree threads"))?;
    for raw in paths {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let candidate = crate::workspace_files::expand(trimmed)
            .unwrap_or_else(|_| trim_trailing_separators(trimmed).to_path_buf());
        if candidate.is_absolute() && crate::workspace_roots::path_within(&candidate, target) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) async fn remove_worktree_guarded(
    dir: &Path,
    workspace_cwd: &Path,
    input: &Value,
    sqlite: &Arc<SqliteKernel>,
    home: &Path,
    settings: &crate::ws_rpc_settings::SettingsStore,
) -> RpcResult<PathBuf> {
    let raw_str = required(input, "path")?;
    let policy = flag(input, "force")?.then(|| (home.to_path_buf(), settings.snapshot()));
    if raw_str
        .split(['/', '\\'])
        .any(|seg| matches!(seg, "." | ".."))
    {
        return Err(forbidden(
            "Worktree path cannot contain dot traversal segments",
        ));
    }
    let raw_path = trim_trailing_separators(raw_str).to_path_buf();
    let dir_owned = dir.to_path_buf();
    let cwd_owned = workspace_cwd.to_path_buf();
    let db = Arc::clone(sqlite);
    let target = tokio::task::spawn_blocking(move || -> RpcResult<PathBuf> {
        let target = git::checked_directory(&raw_path)?;
        let meta = std::fs::symlink_metadata(&raw_path)
            .map_err(|_| forbidden("Worktree path is not accessible"))?;
        if !meta.is_dir() || crate::mobile_files_fs::is_reparse_or_symlink(&meta) {
            return Err(forbidden(
                "Cannot remove a symbolic link, reparse point, or non-directory worktree path",
            ));
        }
        if !crate::workspace_roots::same_path(&raw_path, &target) {
            return Err(forbidden(
                "Worktree path does not match canonical directory",
            ));
        }
        if is_project_or_main_root(&db, &dir_owned, &cwd_owned, &target)? {
            return Err(forbidden(
                "Cannot remove a project root or main repository directory",
            ));
        }
        if let Some((home, settings)) = policy {
            let userdata = home.join("userdata");
            if let Ok(meta) = std::fs::symlink_metadata(&userdata)
                && crate::mobile_files_fs::is_reparse_or_symlink(&meta)
            {
                return Err(forbidden("Unsafe server userdata directory"));
            }
            let settings_file = userdata.join("settings.json");
            if let Ok(meta) = std::fs::symlink_metadata(&settings_file)
                && (!meta.is_file() || crate::mobile_files_fs::is_reparse_or_symlink(&meta))
            {
                return Err(forbidden("Unsafe server settings file"));
            }
            let settings = sanitize_worktree_settings(settings);
            if !crate::workspace_roots::is_managed_worktree(&raw_path, &home, &settings) {
                return Err(forbidden(
                    "Force worktree removal is only allowed for managed worktree checkouts",
                ));
            }
        }
        Ok(target)
    })
    .await
    .map_err(|_| unavailable())??;
    git::remove_worktree(dir, input, &target, Arc::clone(sqlite)).await
}
