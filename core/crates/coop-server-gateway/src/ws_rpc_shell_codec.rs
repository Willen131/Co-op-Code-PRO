//! @layer L3
//! @purpose SQLite row readers and exact OrchestrationV2/Project JSON codecs for shell snapshots and thread projections
//! @invariants Zero unwrap/expect; produces exact `packages/contracts/src/{orchestrationV2,orchestrationProject}.ts` structures
//! @public-surface build_shell_snapshot_from_sqlite, build_projects_snapshot_from_sqlite

use coop_sqlite::SqliteKernel;
use serde_json::{Value, json};

use crate::GatewayError;
use crate::auth::random_hex;

pub(crate) fn required_str(payload: &Value, key: &str) -> Result<String, GatewayError> {
    payload
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| GatewayError::BadRequest {
            reason: format!("missing required field `{key}`"),
        })
}

pub(crate) fn read_latest_sequence(sqlite: &SqliteKernel) -> Result<u64, GatewayError> {
    crate::projection_sql_shell::read_application_sequence(sqlite)
}

pub fn build_shell_snapshot_from_sqlite(
    sqlite: &SqliteKernel,
    snapshot_sequence: u64,
) -> Result<Value, GatewayError> {
    crate::projection_sql_shell::load_shell_snapshot(sqlite, snapshot_sequence)
}

pub fn build_projects_snapshot_from_sqlite(sqlite: &SqliteKernel) -> Result<Value, GatewayError> {
    crate::projection_sql_shell::load_projects_snapshot(sqlite)
}

pub(crate) fn build_project_shell_value(
    id: &str,
    title: &str,
    workspace_root: &str,
    scripts: Value,
    default_model_selection: Value,
    created_at: &str,
    updated_at: &str,
) -> Value {
    json!({
        "id": id,
        "title": title,
        "workspaceRoot": workspace_root,
        "defaultModelSelection": default_model_selection,
        "scripts": scripts,
        "createdAt": created_at,
        "updatedAt": updated_at,
    })
}

pub(crate) fn read_projects_from_sqlite(
    sqlite: &SqliteKernel,
    include_archived: bool,
) -> Result<Vec<Value>, GatewayError> {
    let sql = if include_archived {
        "SELECT project_id, title, workspace_root, scripts_json, created_at, updated_at, \
         default_model_selection_json, default_thread_env_mode, favicon_path, auto_pull, \
         project_icon_json, pinned_at, archived_at, has_custom_title \
         FROM projection_projects WHERE deleted_at IS NULL ORDER BY created_at ASC, project_id ASC"
    } else {
        "SELECT project_id, title, workspace_root, scripts_json, created_at, updated_at, \
         default_model_selection_json, default_thread_env_mode, favicon_path, auto_pull, \
         project_icon_json, pinned_at, archived_at, has_custom_title \
         FROM projection_projects WHERE deleted_at IS NULL AND archived_at IS NULL ORDER BY created_at ASC, project_id ASC"
    };
    sqlite
        .read(|conn| {
            let mut stmt = conn.prepare(sql)?;
            let mut rows = stmt.query([])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                out.push(project_row_to_json(ProjectRow {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    workspace_root: r.get(2)?,
                    scripts_json: r.get(3)?,
                    created_at: r.get(4)?,
                    updated_at: r.get(5)?,
                    default_model_json: r.get(6)?,
                    default_thread_env_mode: r.get(7)?,
                    favicon_path: r.get(8)?,
                    auto_pull: r.get(9)?,
                    project_icon_json: r.get(10)?,
                    pinned_at: r.get(11)?,
                    archived_at: r.get(12)?,
                    has_custom_title: r.get(13)?,
                }));
            }
            Ok(out)
        })
        .map_err(|err| GatewayError::Internal { reason: err.to_string() })
}

pub(crate) fn read_single_project(
    sqlite: &SqliteKernel,
    project_id: &str,
) -> Result<Value, GatewayError> {
    let pid = project_id.to_owned();
    let found = sqlite
        .read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT project_id, title, workspace_root, scripts_json, created_at, updated_at, \
                 default_model_selection_json, default_thread_env_mode, favicon_path, auto_pull, \
                 project_icon_json, pinned_at, archived_at, has_custom_title \
                 FROM projection_projects WHERE project_id = ?1 LIMIT 1",
            )?;
            let mut rows = stmt.query([&pid])?;
            if let Some(r) = rows.next()? {
                Ok(Some(project_row_to_json(ProjectRow {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    workspace_root: r.get(2)?,
                    scripts_json: r.get(3)?,
                    created_at: r.get(4)?,
                    updated_at: r.get(5)?,
                    default_model_json: r.get(6)?,
                    default_thread_env_mode: r.get(7)?,
                    favicon_path: r.get(8)?,
                    auto_pull: r.get(9)?,
                    project_icon_json: r.get(10)?,
                    pinned_at: r.get(11)?,
                    archived_at: r.get(12)?,
                    has_custom_title: r.get(13)?,
                })))
            } else {
                Ok(None)
            }
        })
        .map_err(|err| GatewayError::Internal { reason: err.to_string() })?;
    found.ok_or_else(|| GatewayError::NotFound {
        reason: format!("project `{project_id}` not found"),
    })
}

pub(crate) struct ProjectRow {
    pub id: String,
    pub title: String,
    pub workspace_root: String,
    pub scripts_json: String,
    pub created_at: String,
    pub updated_at: String,
    pub default_model_json: Option<String>,
    pub default_thread_env_mode: Option<String>,
    pub favicon_path: Option<String>,
    pub auto_pull: i64,
    pub project_icon_json: Option<String>,
    pub pinned_at: Option<String>,
    pub archived_at: Option<String>,
    pub has_custom_title: i64,
}

pub(crate) fn project_row_to_json(row: ProjectRow) -> Value {
    let scripts = serde_json::from_str::<Value>(&row.scripts_json)
        .ok()
        .filter(Value::is_array)
        .unwrap_or_else(|| json!([]));
    let default_model = row
        .default_model_json
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .unwrap_or(Value::Null);
    let mut obj = build_project_shell_value(
        &row.id,
        &row.title,
        &row.workspace_root,
        scripts,
        default_model,
        &row.created_at,
        &row.updated_at,
    );
    if let Some(map) = obj.as_object_mut() {
        if row.has_custom_title != 0 {
            map.insert(String::from("hasCustomTitle"), Value::Bool(true));
        }
        if let Some(mode) = row.default_thread_env_mode.filter(|s| !s.trim().is_empty()) {
            map.insert(String::from("defaultThreadEnvMode"), Value::String(mode));
        }
        if row.auto_pull != 0 {
            map.insert(String::from("autoPull"), Value::Bool(true));
        }
        if let Some(fav) = row.favicon_path.filter(|s| !s.trim().is_empty()) {
            map.insert(String::from("faviconPath"), Value::String(fav));
        }
        if let Some(icon) = row
            .project_icon_json
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .filter(|v| !v.is_null())
        {
            map.insert(String::from("projectIcon"), icon);
        }
        if let Some(p) = row.pinned_at.filter(|s| !s.trim().is_empty()) {
            map.insert(String::from("pinnedAt"), Value::String(p));
        }
        if let Some(a) = row.archived_at.filter(|s| !s.trim().is_empty()) {
            map.insert(String::from("archivedAt"), Value::String(a));
        }
    }
    obj
}

pub(crate) struct ThreadRow {
    pub thread_id: String,
    pub project_id: String,
    pub title: String,
    pub default_provider: String,
    pub runtime_mode: String,
    pub interaction_mode: String,
    pub active_provider_thread_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub archived_at: Option<String>,
    pub deleted_at: Option<String>,
    pub payload_json: String,
    pub provider_instance_id: Option<String>,
}

pub(crate) fn build_new_thread_from_payload(payload: &Value, now: &str) -> Result<Value, GatewayError> {
    let project_id = required_str(payload, "projectId")?;
    let thread_id = payload
        .get("threadId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("thread_{}", random_hex(8)));
    let title = payload
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("New thread");
    let model_selection = payload.get("modelSelection").cloned().unwrap_or_else(|| {
        json!({
            "instanceId": "codex",
            "model": crate::workspace_roots::default_model_for_provider("codex"),
            "options": []
        })
    });
    let provider_id = model_selection
        .get("instanceId")
        .and_then(Value::as_str)
        .unwrap_or("codex");
    Ok(json!({
        "createdBy": payload.get("createdBy").and_then(Value::as_str).unwrap_or("user"),
        "creationSource": payload.get("creationSource").and_then(Value::as_str).unwrap_or("web"),
        "id": thread_id,
        "projectId": project_id,
        "title": title,
        "providerInstanceId": provider_id,
        "modelSelection": model_selection,
        "runtimeMode": payload.get("runtimeMode").and_then(Value::as_str).unwrap_or("full-access"),
        "interactionMode": payload.get("interactionMode").and_then(Value::as_str).unwrap_or("default"),
        "branch": payload.get("branch").cloned().unwrap_or(Value::Null),
        "worktreePath": payload.get("worktreePath").cloned().unwrap_or(Value::Null),
        "pullRequests": payload.get("pullRequests").filter(|v| v.is_array()).cloned().unwrap_or_else(|| json!([])),
        "activeProviderThreadId": null,
        "lineage": {
            "parentThreadId": null,
            "relationshipToParent": null,
            "rootThreadId": thread_id,
        },
        "forkedFrom": null,
        "createdAt": now,
        "updatedAt": now,
        "archivedAt": null,
        "settledOverride": null,
        "settledAt": null,
        "lastVisitedAt": null,
        "deletedAt": null,
    }))
}
