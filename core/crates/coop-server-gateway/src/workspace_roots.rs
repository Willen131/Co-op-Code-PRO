//! @layer L3
//! @purpose Normalized path keys, Scratch root probing, managed worktree roots, and linked worktree checks.
//! @invariants Uses `coop_sandbox::canonical_path_key` and `coop_vcs::resolve_git_dir_layout`; zero panics.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use coop_primitives::strip_win32_verbatim_prefix;
use coop_server_runtime::coop_sandbox::{canonical_path_key, is_managed_worktree_checkout};
use serde_json::Value;

pub(crate) fn canonical_key(path: &Path) -> Option<String> {
    canonical_path_key(path)
}

pub(crate) fn same_path(a: &Path, b: &Path) -> bool {
    canonical_key(a)
        .zip(canonical_key(b))
        .is_some_and(|(left, right)| left == right)
}

pub(crate) fn path_within(candidate: &Path, root: &Path) -> bool {
    let Some(cand) = canonical_key(candidate) else {
        return false;
    };
    let Some(base) = canonical_key(root) else {
        return false;
    };
    if cand == base {
        return true;
    }
    let prefix = if base.ends_with('/') {
        base
    } else {
        format!("{base}/")
    };
    cand.starts_with(&prefix)
}

pub(crate) fn strip_verbatim(path: &Path) -> PathBuf {
    PathBuf::from(strip_win32_verbatim_prefix(&path.to_string_lossy()).into_owned())
}

pub(crate) fn home_in_git_repo(home: &Path) -> bool {
    if home.ancestors().any(coop_vcs::has_git_root_marker) {
        return true;
    }
    coop_vcs::resolve_git_dir_layout(home).is_ok()
}

pub(crate) fn resolve_scratch_root(home: &Path) -> Option<PathBuf> {
    (!home_in_git_repo(home)).then(|| home.join("scratch"))
}

pub(crate) fn is_scratch_project_root(home: &Path, workspace_root: &str) -> bool {
    let Some(scratch) = resolve_scratch_root(home) else {
        return false;
    };
    same_path(Path::new(workspace_root), &scratch)
}

pub(crate) fn primary_worktrees_root(home: &Path, settings: &Value) -> Result<PathBuf, &'static str> {
    let custom = settings["worktreesDirectory"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let root = match custom {
        Some(raw) => {
            crate::workspace_files::expand(raw).map_err(|_| "Invalid worktree directory.")?
        }
        None => home.join("worktrees"),
    };
    if !root.is_absolute() || root.parent().is_none() {
        return Err("Invalid worktree directory.");
    }
    Ok(root)
}

pub(crate) fn managed_worktree_roots(home: &Path, settings: &Value) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut roots = Vec::new();
    let mut push = |candidate: PathBuf| {
        if !candidate.is_absolute() || candidate.parent().is_none() {
            return;
        }
        if let Some(key) = canonical_key(&candidate)
            && seen.insert(key)
        {
            roots.push(candidate);
        }
    };
    push(home.join("worktrees"));
    let configured = std::iter::once(&settings["worktreesDirectory"]).chain(
        settings["previousWorktreesDirectories"]
            .as_array()
            .into_iter()
            .flatten(),
    );
    for raw in configured.filter_map(Value::as_str).map(str::trim) {
        if raw.is_empty() {
            continue;
        }
        if let Ok(expanded) = crate::workspace_files::expand(raw) {
            push(expanded);
        }
    }
    roots
}

pub(crate) fn is_managed_worktree(candidate: &Path, home: &Path, settings: &Value) -> bool {
    is_managed_worktree_checkout(candidate, &managed_worktree_roots(home, settings))
}

pub(crate) fn verify_linked_worktree_sync(project_root: &Path, checkout_dir: &Path) -> bool {
    let dot_git = checkout_dir.join(".git");
    let Ok(meta) = fs::symlink_metadata(&dot_git) else {
        return false;
    };
    if !meta.is_file() || meta.file_type().is_symlink() {
        return false;
    }
    let Ok(project_layout) = coop_vcs::resolve_git_dir_layout(project_root) else {
        return false;
    };
    let Ok(checkout_layout) = coop_vcs::resolve_git_dir_layout(checkout_dir) else {
        return false;
    };
    if !checkout_layout.is_linked_worktree
        || !same_path(&checkout_layout.common_dir, &project_layout.common_dir)
    {
        return false;
    }
    let expected_parent = project_layout.common_dir.join("worktrees");
    if !checkout_layout
        .git_dir
        .parent()
        .is_some_and(|p| same_path(p, &expected_parent))
    {
        return false;
    }
    let Ok(backlink) = fs::read_to_string(checkout_layout.git_dir.join("gitdir")) else {
        return false;
    };
    let backlink_trimmed = backlink.trim();
    if backlink_trimmed.is_empty() {
        return false;
    }
    let backlink_path = Path::new(backlink_trimmed);
    let resolved = if backlink_path.is_absolute() {
        backlink_path.to_path_buf()
    } else {
        checkout_layout.git_dir.join(backlink_path)
    };
    same_path(&resolved, &dot_git)
}

pub(crate) fn is_listed_git_worktree_sync(project_root: &Path, checkout_dir: &Path) -> bool {
    let mut cmd = std::process::Command::new("git");
    cmd.arg("-C")
        .arg(project_root)
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=",
            "-c",
            "protocol.ext.allow=never",
            "-c",
            "safe.bareRepository=explicit",
            "worktree",
            "list",
            "--porcelain",
            "-z",
        ])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped());
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_QUARANTINE_PATH",
    ] {
        cmd.env_remove(key);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let Ok(output) = cmd.output() else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    text.split("\0\0").skip(1).any(|entry| {
        entry
            .split('\0')
            .next()
            .and_then(|line| line.strip_prefix("worktree "))
            .is_some_and(|listed| same_path(Path::new(listed), checkout_dir))
    })
}

pub(crate) fn block_on_runtime<F, T>(future: F) -> Result<T, String>
where
    F: std::future::Future<Output = T> + Send,
    T: Send,
{
    if let Ok(handle) = tokio::runtime::Handle::try_current()
        && handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
    {
        return Ok(tokio::task::block_in_place(|| handle.block_on(future)));
    }
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|err| err.to_string())?;
                Ok(rt.block_on(future))
            })
            .join()
            .map_err(|_| String::from("Async helper thread stopped"))?
    })
}

pub(crate) fn resolve_driver_kind(settings: &Value, instance_id: &str) -> String {
    settings["providerInstances"][instance_id]["driver"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(instance_id)
        .to_owned()
}

pub(crate) fn default_model_for_provider(provider_id: &str) -> &'static str {
    match provider_id {
        "claudeAgent" => "claude-sonnet-4-6",
        "cursor" => "auto",
        "grok" => "grok-4",
        "antigravity" => "gemini-2.5-pro",
        "kiro" => "claude-sonnet-4.5",
        "opencode" | "pi" | "muse" | "fx" => "default",
        _ => "gpt-5.4",
    }
}
