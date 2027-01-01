//! Inspect durable task projections inside the same writer transaction as spawn.
use super::{CommandEnvelope, Connection, OptionalExtension, Result, Value, json, key, reject};
use crate::delegation_paths::{comparison_key, contains, resolve};
use coop_primitives::InteractionMode;
use std::collections::HashSet;
use std::path::Path;

const INVALID: &str =
    "Invalid allowedPaths. Use relative files or directories inside the workspace.";

fn root_key(root: &Path) -> Option<String> {
    root.canonicalize().ok()?.to_str().map(comparison_key)
}

pub(super) fn admit(
    tx: &Connection,
    cmd: &CommandEnvelope,
    thread: &Value,
    interaction: InteractionMode,
    task: &mut Value,
) -> Result {
    let fields = &cmd.command.fields;
    let raw = match fields.get("allowedPaths") {
        Some(value) => value
            .as_array()
            .filter(|paths| paths.len() <= 32)
            .ok_or_else(|| reject(INVALID))?
            .as_slice(),
        None => &[],
    };
    let strategy = fields.get("workspaceStrategy");
    let isolated =
        strategy.is_some_and(|s| s["type"] == "worktree" || s.get("delegation").is_some());
    let check = !isolated && interaction == InteractionMode::Default;
    if !check && raw.is_empty() {
        return Ok(());
    }

    let project_root: Option<String> = tx
        .query_row(
            "SELECT workspace_root FROM projection_projects WHERE project_id=?1",
            [key(thread, "projectId")?],
            |row| row.get(0),
        )
        .optional()?;
    let workspace = match strategy {
        Some(s) if s["type"] == "existing_worktree" => Some(key(s, "worktreePath")?),
        Some(_) => project_root.as_deref(),
        None => thread["worktreePath"].as_str().or(project_root.as_deref()),
    };
    let Some(root) = workspace.and_then(|path| Path::new(path).canonicalize().ok()) else {
        // Legacy requests without path declarations may have no local project.
        return if raw.is_empty() {
            Ok(())
        } else {
            Err(reject(INVALID))
        };
    };
    let mut keys = HashSet::new();
    let mut normalized = Vec::new();
    for entry in raw {
        let path = resolve(&root, entry.as_str().ok_or_else(|| reject(INVALID))?)
            .map_err(|_| reject(INVALID))?;
        if keys.insert(comparison_key(&path)) {
            normalized.push(path);
        }
    }
    if !normalized.is_empty() {
        task["allowedPaths"] = json!(normalized);
    }
    if check {
        let root = comparison_key(root.to_str().ok_or_else(|| reject(INVALID))?);
        check_active(tx, &root, &normalized, task)?;
    }
    Ok(())
}

fn check_active(tx: &Connection, root: &str, paths: &[String], task: &mut Value) -> Result {
    // A public tag or mode change cannot release a running writer's claim.
    // Read-only launches start in Plan. Missing launch history keeps the claim.
    let mut stmt = tx.prepare(
        "SELECT s.subagent_id, json_extract(s.payload_json,'$.title'),
                json_extract(s.payload_json,'$.allowedPaths'),
                coalesce(json_extract(c.payload_json,'$.worktreePath'),
                    (SELECT json_extract(r.payload_json,'$.workspacePreparation.worktreePath')
                     FROM orchestration_v2_projection_runs r WHERE r.thread_id=c.thread_id
                     AND r.status='preparing' AND json_extract(r.payload_json,'$.delegatedTaskId')=s.subagent_id),
                    p.workspace_root)
         FROM orchestration_v2_projection_subagents s
         JOIN orchestration_v2_projection_threads c ON c.thread_id=s.child_thread_id
         JOIN projection_projects p ON p.project_id=c.project_id
         WHERE s.origin='app_owned' AND s.status IN ('pending','starting','running','waiting')
           AND c.deleted_at IS NULL
           AND json_extract(s.payload_json,'$.remoteChild') IS NULL
           AND json_extract(s.payload_json,'$.worktree') IS NULL
           AND (c.interaction_mode <> 'plan' OR NOT EXISTS (
               SELECT 1 FROM orchestration_events e
               WHERE e.stream_id=c.thread_id AND e.aggregate_kind='thread'
                 AND e.application_event_version=2 AND e.event_type='thread.created'
                 AND json_extract(e.payload_json,'$.interactionMode')='plan'
           ))",
    )?;
    let keys: Vec<_> = paths.iter().map(|p| comparison_key(p)).collect();
    let mut warnings = Vec::new();
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let workspace: String = row.get(3)?;
        if root_key(Path::new(&workspace)).as_deref() != Some(root) {
            continue;
        }
        let id: String = row.get(0)?;
        let title = row.get::<_, Option<String>>(1)?;
        let title: String = title
            .as_deref()
            .unwrap_or("Untitled")
            .chars()
            .take(100)
            .collect();
        let declared = row
            .get::<_, Option<String>>(2)?
            .map(|s| serde_json::from_str::<Vec<String>>(&s))
            .transpose()
            .map_err(reject)?
            .unwrap_or_default();
        if declared.is_empty() || paths.is_empty() {
            if warnings.len() < 8 {
                let id: String = id.chars().take(192).collect();
                warnings.push(format!(
                    "Cannot check overlap with shared task {id}. Declare allowedPaths on both tasks or use worktree isolation."
                ));
            }
            continue;
        }
        for other in declared {
            let key = comparison_key(&other);
            if let Some(index) = keys
                .iter()
                .position(|p| contains(&key, p) || contains(p, &key))
            {
                return Err(reject(format!(
                    "allowedPaths overlap: {:?} conflicts with {other:?} on active taskId={id}, title={title:?}. Use disjoint paths, wait for completion, or set isolation=worktree.",
                    paths[index]
                )));
            }
        }
    }
    if !warnings.is_empty() {
        task["pathOverlapWarnings"] = json!(warnings);
    }
    Ok(())
}
