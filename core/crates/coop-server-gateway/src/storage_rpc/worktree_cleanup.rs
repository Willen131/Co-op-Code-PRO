//! Worktree retention evaluation and safe cleanup backed by `coop_sandbox::cleanup`.

use crate::mobile_files_fs::is_reparse_or_symlink;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use coop_server_runtime::coop_sandbox::cleanup::{
    WorktreeCandidate, WorktreeCleanupRules, WorktreeDecision, evaluate_worktree_retention,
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
            .filter(|d| *d <= 3650 && (*d > 0 || k == "worktreeSettledAfterDays"))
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
            if is_reparse_or_symlink(&meta) {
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
        if !root
            .symlink_metadata()
            .is_ok_and(|meta| meta.is_dir() && !is_reparse_or_symlink(&meta))
            || !root
                .canonicalize()
                .is_ok_and(|canonical| crate::workspace_roots::same_path(&root, &canonical))
        {
            continue;
        }
        let Ok(level1) = fs::read_dir(&root) else {
            continue;
        };
        for entry in level1.flatten() {
            let p1 = entry.path();
            let Ok(m1) = fs::symlink_metadata(&p1) else {
                continue;
            };
            if !m1.is_dir() || is_reparse_or_symlink(&m1) {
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
                        && !is_reparse_or_symlink(&m2)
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

fn load_thread_worktrees(sqlite: &SqliteKernel) -> Option<Vec<ThreadWorktreeRow>> {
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
        .ok()
}

fn git_state(path: &Path, row: &ThreadWorktreeRow) -> (bool, bool) {
    use crate::scheduled::worktree::git;
    let result = block_on_runtime(async {
        let branch = git(path, &["symbolic-ref", "--short", "HEAD"]).await.ok()?;
        if Some(branch.trim()) != row.branch.as_deref()
            || !git(
                path,
                &[
                    "status",
                    "--porcelain",
                    "--untracked-files=all",
                    "--ignore-submodules=none",
                ],
            )
            .await
            .ok()?
            .is_empty()
        {
            return None;
        }
        let base = match git(path, &["symbolic-ref", "-q", "refs/remotes/origin/HEAD"]).await {
            Ok(name) => name.trim().to_owned(),
            Err(_) => {
                let names = git(
                    path,
                    &[
                        "for-each-ref",
                        "--format=%(refname)",
                        "refs/heads/main",
                        "refs/heads/master",
                    ],
                )
                .await
                .ok()?;
                names
                    .lines()
                    .find(|name| matches!(*name, "refs/heads/main" | "refs/heads/master"))?
                    .to_owned()
            }
        };
        if base == format!("refs/heads/{}", branch.trim())
            || base == format!("refs/remotes/origin/{}", branch.trim())
        {
            return None;
        }
        let head = git(path, &["rev-parse", "HEAD"]).await.ok()?;
        let ancestor = git(path, &["merge-base", "HEAD", &base]).await.ok()?;
        let contained = ancestor.trim() == head.trim();
        let initial = git(
            path,
            &[
                "rev-list",
                "--walk-reflogs",
                "--format=%H",
                "--no-commit-header",
                "HEAD",
            ],
        )
        .await
        .ok()?;
        let unchanged = contained && initial.lines().last()? == head.trim();
        Some((contained && !unchanged, unchanged))
    });
    result.ok().flatten().unwrap_or((false, false))
}

fn remove_checkout(root: &Path, path: &Path) -> bool {
    let Some(raw) = path.to_str() else {
        return false;
    };
    matches!(
        block_on_runtime(crate::scheduled::worktree::git(
            root,
            &["worktree", "remove", "--", raw],
        )),
        Ok(Ok(_))
    )
}

pub(super) fn run(
    home: &Path,
    sqlite: &SqliteKernel,
    settings: &Value,
    preview: bool,
    now_ms: u64,
) -> (Vec<Value>, u64) {
    let sequence = crate::projection_sql_shell::read_application_sequence(sqlite).ok();
    let Some(rows) = load_thread_worktrees(sqlite) else {
        return (
            vec![json!({"kind":"worktree","outcome":"failed",
            "reason":"Could not verify worktree ownership","path":null,"projectPath":null,
            "threadId":null,"threadTitle":null,"bytes":null,"files":null})],
            0,
        );
    };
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
        let Some(key) = canonical_key(&path) else {
            continue;
        };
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
                let has_open_terminal = list
                    .iter()
                    .any(|row| crate::ws_rpc_terminal::terminal_in_use(&row.thread_id, &path));
                let (is_merged, is_unchanged) =
                    if !has_open_terminal && primary.is_idle && (rules.on_merge || rules.unchanged)
                    {
                        git_state(&path, primary)
                    } else {
                        (false, false)
                    };
                let candidate = WorktreeCandidate {
                    path: path.clone(),
                    thread_id: primary.thread_id.clone(),
                    deleted: primary.deleted,
                    archived: primary.archived,
                    branch: primary.branch.clone(),
                    is_scratch: crate::workspace_roots::is_scratch_project_root(
                        home,
                        &primary.project_root,
                    ),
                    activity_at_ms: primary.updated_at_ms,
                    settled_at_ms: primary.settled_at_ms,
                    updated_at_ms: primary.updated_at_ms,
                    is_idle: primary.is_idle,
                    has_open_terminal,
                    protected_by_relay_chain: false,
                    shared_without_owner: live_count > 1,
                    is_merged,
                    is_unchanged,
                };
                match evaluate_worktree_retention(&candidate, &rules, now_ms) {
                    WorktreeDecision::Keep { reason, .. } => (
                        "kept",
                        reason,
                        Some(primary.project_root.clone()),
                        Some(primary.thread_id.clone()),
                        Some(primary.title.clone()),
                    ),
                    WorktreeDecision::Remove { .. }
                        if !matches!(
                            block_on_runtime(crate::vcs_rpc::clean_linked_checkout(
                                sqlite,
                                Path::new(&primary.project_root),
                                &path
                            )),
                            Ok(true)
                        ) || sequence.is_none()
                            || crate::projection_sql_shell::read_application_sequence(sqlite)
                                .ok()
                                != sequence
                            || list.iter().any(|row| {
                                !row.is_idle
                                    || crate::ws_rpc_terminal::terminal_in_use(
                                        &row.thread_id,
                                        &path,
                                    )
                            }) =>
                    {
                        (
                            "kept",
                            "Worktree changed, locked, dirty or not verified".into(),
                            Some(primary.project_root.clone()),
                            Some(primary.thread_id.clone()),
                            Some(primary.title.clone()),
                        )
                    }
                    WorktreeDecision::Remove { reason } if preview => (
                        "kept",
                        format!("Dry run: {reason}"),
                        Some(primary.project_root.clone()),
                        Some(primary.thread_id.clone()),
                        Some(primary.title.clone()),
                    ),
                    WorktreeDecision::Remove { reason } => {
                        let ok = remove_checkout(Path::new(&primary.project_root), &path);
                        if ok {
                            freed = freed.saturating_add(bytes);
                            (
                                "removed",
                                reason,
                                Some(primary.project_root.clone()),
                                Some(primary.thread_id.clone()),
                                Some(primary.title.clone()),
                            )
                        } else {
                            (
                                "failed",
                                format!("Could not remove worktree ({reason})"),
                                Some(primary.project_root.clone()),
                                Some(primary.thread_id.clone()),
                                Some(primary.title.clone()),
                            )
                        }
                    }
                }
            }
            _ => {
                if !global_rules.on_delete && global_rules.after_days.is_none() {
                    continue;
                }
                (
                    "kept",
                    "Worktree ownership is unknown".into(),
                    None,
                    None,
                    None,
                )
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
