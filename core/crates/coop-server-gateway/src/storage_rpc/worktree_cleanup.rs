//! Worktree retention evaluation and safe cleanup backed by `coop_sandbox::cleanup`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use coop_server_runtime::coop_sandbox::cleanup::{
    RemovalRetryPolicy, WorktreeCandidate, WorktreeCleanupRules, WorktreeDecision,
    evaluate_worktree_retention, is_orphan_worktree_eligible, remove_dir_with_retry,
    unlink_internal_links,
};
use coop_sqlite::SqliteKernel;
use serde_json::{Value, json};

use crate::workspace_roots::{
    block_on_runtime, canonical_key, is_managed_worktree, managed_worktree_roots,
};

struct ThreadWorktreeRow {
    thread_id: String,
    project_id: String,
    project_root: String,
    title: String,
    branch: Option<String>,
    worktree_path: String,
    deleted: bool,
    archived: bool,
    is_idle: bool,
    updated_at_ms: u64,
    settled_at_ms: Option<u64>,
}

fn parse_rules(setting: &Value, fallback: &Value) -> WorktreeCleanupRules {
    let rules = match setting["mode"].as_str() {
        Some("off") => return WorktreeCleanupRules::default(),
        Some("custom") => &setting["rules"],
        _ => fallback,
    };
    let as_u32 = |k: &str| {
        rules[k]
            .as_u64()
            .filter(|d| (1..=3650).contains(d))
            .and_then(|d| u32::try_from(d).ok())
    };
    WorktreeCleanupRules {
        after_days: as_u32("worktreeAfterDays"),
        settled_after_days: as_u32("worktreeSettledAfterDays"),
        on_merge: rules["worktreeOnMerge"] == true,
        on_delete: rules["worktreeOnDelete"] == true,
        unchanged: rules["worktreeUnchanged"] == true,
    }
}

fn rules_for_project(settings: &Value, project_id: &str) -> WorktreeCleanupRules {
    let override_val = &settings["projectSettingsOverrides"][project_id]["worktreeCleanup"];
    if override_val.is_object() {
        return parse_rules(override_val, &Value::Null);
    }
    parse_rules(&settings["worktreeCleanup"], &settings["storageCleanup"])
}

fn measure_dir(path: &Path) -> (u64, u64) {
    let mut files = 0u64;
    let mut bytes = 0u64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            let Ok(meta) = fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push(p);
            } else if meta.is_file() {
                files += 1;
                bytes = bytes.saturating_add(meta.len());
            }
        }
    }
    (files, bytes)
}

fn discover_managed_checkouts(home: &Path, settings: &Value) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for root in managed_worktree_roots(home, settings) {
        let Ok(level1) = fs::read_dir(&root) else {
            continue;
        };
        for entry in level1.flatten() {
            let p1 = entry.path();
            let Ok(m1) = fs::symlink_metadata(&p1) else {
                continue;
            };
            if !m1.is_dir() || m1.file_type().is_symlink() {
                continue;
            }
            if p1.join(".git").is_file() {
                if let Some(k) = canonical_key(&p1)
                    && seen.insert(k)
                {
                    found.push(p1);
                }
                continue;
            }
            if let Ok(level2) = fs::read_dir(&p1) {
                for sub in level2.flatten() {
                    let p2 = sub.path();
                    let Ok(m2) = fs::symlink_metadata(&p2) else {
                        continue;
                    };
                    if m2.is_dir()
                        && !m2.file_type().is_symlink()
                        && p2.join(".git").is_file()
                        && let Some(k) = canonical_key(&p2)
                        && seen.insert(k)
                    {
                        found.push(p2);
                    }
                }
            }
        }
    }
    found
}

fn load_thread_worktrees(sqlite: &SqliteKernel) -> Vec<ThreadWorktreeRow> {
    sqlite
        .read(|db| {
            let mut stmt = db.prepare(
                "SELECT t.thread_id, t.project_id, p.workspace_root, t.title, \
                        json_extract(t.payload_json, '$.branch'), \
                        json_extract(t.payload_json, '$.worktreePath'), \
                        t.deleted_at IS NOT NULL, t.archived_at IS NOT NULL, \
                        NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs r \
                                   WHERE r.thread_id = t.thread_id \
                                     AND r.status IN ('queued','pending','preparing','starting','running','waiting')), \
                        CAST(COALESCE(unixepoch(t.updated_at) * 1000, 0) AS INTEGER), \
                        CAST(unixepoch(json_extract(t.payload_json, '$.settledAt')) * 1000 AS INTEGER) \
                 FROM orchestration_v2_projection_threads t \
                 JOIN projection_projects p ON p.project_id = t.project_id \
                 WHERE json_type(t.payload_json, '$.worktreePath') = 'text'",
            )?;
            let rows = stmt.query_map([], |r| {
                let updated: i64 = r.get(9)?;
                let settled: Option<i64> = r.get(10)?;
                Ok(ThreadWorktreeRow {
                    thread_id: r.get(0)?,
                    project_id: r.get(1)?,
                    project_root: r.get(2)?,
                    title: r.get(3)?,
                    branch: r.get(4)?,
                    worktree_path: r.get(5)?,
                    deleted: r.get(6)?,
                    archived: r.get(7)?,
                    is_idle: r.get(8)?,
                    updated_at_ms: u64::try_from(updated).unwrap_or(0),
                    settled_at_ms: settled.and_then(|v| u64::try_from(v).ok()),
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .unwrap_or_default()
}

fn remove_checkout(project_root: Option<&Path>, path: &Path) -> bool {
    let _ = unlink_internal_links(path);
    let p_owned = path.to_path_buf();
    let root_owned = project_root.map(Path::to_path_buf);
    let res = block_on_runtime(async move {
        if let Some(root) = root_owned.as_deref()
            && coop_vcs::has_git_root_marker(root)
        {
            let _ = crate::scheduled::worktree::git(
                root,
                &["worktree", "remove", "--force", "--", &p_owned.to_string_lossy()],
            )
            .await;
        }
        if p_owned.exists() {
            remove_dir_with_retry(&p_owned, RemovalRetryPolicy::default())
                .await
                .is_ok()
        } else {
            true
        }
    });
    matches!(res, Ok(true))
}

pub(super) fn run(
    home: &Path,
    sqlite: &SqliteKernel,
    settings: &Value,
    preview: bool,
    now_ms: u64,
) -> (Vec<Value>, u64) {
    let rows = load_thread_worktrees(sqlite);
    let mut by_key: HashMap<String, Vec<&ThreadWorktreeRow>> = HashMap::new();
    for row in &rows {
        if let Some(key) = canonical_key(Path::new(&row.worktree_path)) {
            by_key.entry(key).or_default().push(row);
        }
    }
    let checkouts = discover_managed_checkouts(home, settings);
    let global_rules = parse_rules(&settings["worktreeCleanup"], &settings["storageCleanup"]);
    let mut entries = Vec::new();
    let mut freed = 0u64;
    for path in checkouts {
        if !is_managed_worktree(&path, home, settings) {
            continue;
        }
        let Some(key) = canonical_key(&path) else { continue };
        let owners = by_key.get(&key);
        let (files, bytes) = measure_dir(&path);
        let (outcome, reason, project_path, thread_id, thread_title) = match owners {
            Some(list) if !list.is_empty() => {
                let live_count = list.iter().filter(|r| !r.deleted).count();
                let primary = list.iter().find(|r| !r.deleted).copied().unwrap_or(list[0]);
                let rules = rules_for_project(settings, &primary.project_id);
                if !rules.any_enabled() {
                    continue;
                }
                let candidate = WorktreeCandidate {
                    path: path.clone(),
                    thread_id: primary.thread_id.clone(),
                    deleted: primary.deleted,
                    archived: primary.archived,
                    branch: primary.branch.clone(),
                    is_scratch: false,
                    activity_at_ms: primary.updated_at_ms,
                    settled_at_ms: primary.settled_at_ms,
                    updated_at_ms: primary.updated_at_ms,
                    is_idle: primary.is_idle,
                    has_open_terminal: false,
                    protected_by_relay_chain: false,
                    shared_without_owner: live_count > 1,
                    is_merged: false,
                    is_unchanged: false,
                };
                match evaluate_worktree_retention(&candidate, &rules, now_ms) {
                    WorktreeDecision::Keep { reason, .. } => (
                        "kept", reason, Some(primary.project_root.clone()),
                        Some(primary.thread_id.clone()), Some(primary.title.clone()),
                    ),
                    WorktreeDecision::Remove { reason } if preview => (
                        "kept", format!("Dry run: {reason}"), Some(primary.project_root.clone()),
                        Some(primary.thread_id.clone()), Some(primary.title.clone()),
                    ),
                    WorktreeDecision::Remove { reason } => {
                        let ok = remove_checkout(Some(Path::new(&primary.project_root)), &path);
                        if ok {
                            freed = freed.saturating_add(bytes);
                            ("removed", reason, Some(primary.project_root.clone()),
                             Some(primary.thread_id.clone()), Some(primary.title.clone()))
                        } else {
                            ("failed", format!("Could not remove worktree ({reason})"),
                             Some(primary.project_root.clone()), Some(primary.thread_id.clone()),
                             Some(primary.title.clone()))
                        }
                    }
                }
            }
            _ => {
                if !global_rules.on_delete && global_rules.after_days.is_none() {
                    continue;
                }
                let mtime_ms = fs::metadata(&path)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(now_ms);
                if !is_orphan_worktree_eligible(mtime_ms, now_ms) {
                    ("kept", String::from("Recent unmanaged worktree within grace window"), None, None, None)
                } else if preview {
                    ("kept", String::from("Dry run: Orphan managed worktree"), None, None, None)
                } else if remove_checkout(None, &path) {
                    freed = freed.saturating_add(bytes);
                    ("removed", String::from("Removed orphan managed worktree"), None, None, None)
                } else {
                    ("failed", String::from("Could not remove orphan worktree"), None, None, None)
                }
            }
        };
        entries.push(json!({
            "kind": "worktree", "outcome": outcome, "reason": reason,
            "path": path.display().to_string(), "projectPath": project_path,
            "threadId": thread_id, "threadTitle": thread_title,
            "bytes": (files > 0).then_some(bytes), "files": (files > 0).then_some(files),
        }));
    }
    if entries.is_empty() {
        entries.push(json!({
            "kind": "worktree", "outcome": "kept", "reason": "No expired managed worktrees",
            "path": null, "projectPath": null, "threadId": null, "threadTitle": null,
            "bytes": null, "files": null,
        }));
    }
    (entries, freed)
}
