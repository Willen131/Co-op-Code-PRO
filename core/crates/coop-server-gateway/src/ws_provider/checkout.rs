//! Worktree discovery can wait for a slow Git executable or network filesystem.
use super::*;
use coop_server_runtime::event_sink::SequencedEvent;

impl ShellStore {
    pub(super) fn check_start_checkout(
        &self,
        commit: &CommitCommandResult,
        run: &SequencedEvent,
        root: String,
        path: String,
    ) {
        let Some((host, runtime)) = self.checkout_host.get() else {
            self.fail_start(
                &run.event.base.thread_id,
                &run.event.payload,
                "Missing checkout host",
            );
            return;
        };
        let weak = host.clone();
        let commit = commit.clone();
        let run = run.clone();
        runtime.spawn_blocking(move || {
            let Some(shell) = weak.upgrade() else { return };
            let tid = &run.event.base.thread_id;
            let valid = registered_checkout(&shell.home_dir, &shell.sqlite, &root, &path, tid);

            // Stop, deletion or a checkout change may have won while Git was running.
            // Recheck the exact run before registering it with the executor.
            let _serial = shell.mutations.lock();
            let live = shell.sqlite.read(|db| {
                Ok(db.query_row(
                    "SELECT p.workspace_root=?3 AND json_extract(t.payload_json,'$.worktreePath') IS ?4
                            AND t.archived_at IS NULL AND p.archived_at IS NULL AND p.deleted_at IS NULL
                     FROM orchestration_v2_projection_runs r
                     JOIN orchestration_v2_projection_threads t ON t.thread_id=r.thread_id
                     LEFT JOIN projection_projects p ON p.project_id=t.project_id
                     WHERE r.thread_id=?1 AND r.run_id=?2 AND r.status='starting' AND t.deleted_at IS NULL",
                    (tid, run.event.payload["id"].as_str(), &root, &path),
                    |row| row.get::<_, bool>(0),
                ).optional()?)
            });
            match live {
                Ok(None) => {}
                Ok(Some(true)) if valid => shell.submit_start(&commit, &run, &path),
                _ => shell.fail_start(tid, &run.event.payload, "Provider cannot start: unregistered checkout"),
            }
        });
    }
}

// A metadata change alone must never authorize an arbitrary working directory.
pub(crate) fn registered_checkout(
    home: &std::path::Path,
    sqlite: &SqliteKernel,
    root: &str,
    path: &str,
    thread: &str,
) -> bool {
    use crate::workspace_roots::{
        is_listed_git_worktree_sync, is_managed_worktree, is_scratch_project_root,
        resolve_scratch_root, same_path, verify_linked_worktree_sync,
    };
    use std::path::Path;
    let dir = Path::new(path);
    if !dir.is_absolute() {
        return false;
    }
    let Ok(meta) = std::fs::symlink_metadata(dir) else {
        return false;
    };
    if !meta.is_dir() || meta.file_type().is_symlink() || dir.canonicalize().is_err() {
        return false;
    }
    if is_scratch_project_root(home, root)
        && let Some(scratch) = resolve_scratch_root(home)
        && dir
            .parent()
            .is_some_and(|parent| same_path(parent, &scratch))
    {
        let Some(name) = dir.file_name().and_then(|s| s.to_str()) else {
            return false;
        };
        if projects_transfer::generated(name, thread) {
            return true;
        }
        return scratch_family_owns_dir(home, sqlite, dir, name, thread);
    }
    let project_root = Path::new(root);
    let settings = crate::ws_rpc_settings::SettingsStore::open(home).snapshot();
    if is_managed_worktree(dir, home, &settings) {
        return verify_linked_worktree_sync(project_root, dir);
    }
    verify_linked_worktree_sync(project_root, dir) && is_listed_git_worktree_sync(project_root, dir)
}

fn scratch_family_owns_dir(
    home: &std::path::Path,
    sqlite: &SqliteKernel,
    dir: &std::path::Path,
    dir_name: &str,
    thread: &str,
) -> bool {
    use crate::workspace_roots::{is_scratch_project_root, same_path};
    let rows: Vec<(String, String, String, Option<String>)> = sqlite
        .read(|db| {
            let mut stmt = db.prepare(
                "SELECT t.thread_id, p.workspace_root, t.payload_json, \
                        json_extract(t.payload_json, '$.worktreePath') \
                 FROM orchestration_v2_projection_threads t \
                 JOIN projection_projects p ON p.project_id = t.project_id \
                 WHERE p.deleted_at IS NULL \
                   AND json_type(t.payload_json, '$.worktreePath') = 'text'",
            )?;
            Ok(stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<Result<Vec<_>, _>>()?)
        })
        .unwrap_or_default();
    let mut parents: std::collections::HashMap<&str, Vec<String>> =
        std::collections::HashMap::new();
    for (tid, _, payload_raw, _) in &rows {
        if let Ok(payload) = serde_json::from_str::<Value>(payload_raw) {
            let mut refs = Vec::new();
            for ptr in [
                "/lineage/rootThreadId",
                "/lineage/parentThreadId",
                "/forkedFrom/threadId",
                "/forkedFrom/sourceThreadId",
            ] {
                if let Some(id) = payload.pointer(ptr).and_then(Value::as_str) {
                    refs.push(id.to_owned());
                }
            }
            if !refs.is_empty() {
                parents.insert(tid.as_str(), refs);
            }
        }
    }
    let mut family = std::collections::HashSet::from([thread.to_owned()]);
    let mut stack = vec![thread.to_owned()];
    while let Some(cur) = stack.pop() {
        if let Some(refs) = parents.get(cur.as_str()) {
            for r in refs {
                if family.insert(r.clone()) {
                    stack.push(r.clone());
                }
            }
        }
    }
    rows.iter().any(|(owner_tid, proj_root, _, wt)| {
        is_scratch_project_root(home, proj_root)
            && wt
                .as_deref()
                .is_some_and(|p| same_path(std::path::Path::new(p), dir))
            && projects_transfer::generated(dir_name, owner_tid)
            && family.contains(owner_tid)
    })
}
