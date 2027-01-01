//! External MCP workspace capability, selection, and read-only file inspection tools.
//! Strict workspace boundary, no symlink following, and zero credential exposure.

use super::*;
#[path = "workspace_access.rs"]
pub(super) mod workspace_access;
use workspace_access::{safe_relative_path, validate_workspace_path};
#[path = "workspace_batch.rs"]
mod workspace_batch;
#[path = "workspace_read.rs"]
mod workspace_read;
use workspace_read::read_workspace;
#[path = "capabilities.rs"]
pub(super) mod capabilities;
use crate::{
    GatewayError,
    auth::random_hex,
    mobile_files_fs::is_reparse_or_symlink,
    provider_hydration::build_providers_snapshot_for_home,
    workspace_files,
    workspace_roots::{same_path, strip_verbatim},
    ws_rpc_settings::SettingsStore,
    ws_rpc_shell_codec::build_projects_snapshot_from_sqlite,
    ws_rpc_shell_store::ShellStore,
};
use capabilities::list_capabilities;
use coop_primitives::is_windows_reserved_device_name;
use coop_vcs::VcsEngine;
use regex::RegexBuilder;
use serde_json::json;
use std::{
    fs, io,
    path::{Component, Path, PathBuf, Prefix},
    sync::Arc,
};

const MAX_PATH_LEN: usize = 1024;
const MAX_REL_PATH_LEN: usize = 512;

pub(super) fn tools() -> Vec<Tool> {
    let id = json!({"type":"string","minLength":1});
    let mk = |name, description, schema, call: Call| Tool {
        name,
        description,
        schema,
        write: false,
        call,
    };
    vec![
        mk(
            "coop_list_capabilities",
            "List online local provider instances, models, options, presets, and allowed projects.",
            json!({"type":"object","additionalProperties":false,"properties":{"search":{"type":"string","maxLength":200},"projectId":id}}),
            |ctx, scope, args| Box::pin(list_capabilities(ctx, scope, args)),
        ),
        mk(
            "coop_select_workspace",
            "Validate and select a project workspace by projectId or path, returning git stats and recent threads.",
            json!({"type":"object","additionalProperties":false,"properties":{
                "projectId":id,"path":{"type":"string","minLength":1,"maxLength":1024},"create":{"type":"boolean"}}}),
            |ctx, scope, args| Box::pin(select_workspace(ctx, scope, args)),
        ),
        mk(
            "coop_read_workspace",
            "Read-only workspace inspection without symlink following: list, search, read, or batch (1-8).",
            json!({"type":"object","additionalProperties":false,"required":["mode"],"properties":{
                "projectId":id,"threadId":id,"mode":{"type":"string","enum":["list","search","read","batch"]},
                "path":{"type":"string","maxLength":512},"query":{"type":"string","minLength":1,"maxLength":256},
                "regex":{"type":"boolean"},"startLine":{"type":"integer","minimum":1},
                "endLine":{"type":"integer","minimum":1},"limit":{"type":"integer","minimum":1,"maximum":200},
                "requests":{"type":"array","minItems":1,"maxItems":8,"items":{
                    "type":"object","additionalProperties":false,"required":["mode"],
                    "properties":{"mode":{"type":"string","enum":["list","search","read"]},
                        "path":{"type":"string","maxLength":512},"query":{"type":"string","minLength":1,"maxLength":256},
                        "regex":{"type":"boolean"},"startLine":{"type":"integer","minimum":1},
                        "endLine":{"type":"integer","minimum":1},"limit":{"type":"integer","minimum":1,"maximum":200}}}}}}),
            |ctx, scope, args| Box::pin(read_workspace(ctx, scope, args)),
        ),
    ]
}

fn forbidden(reason: impl Into<String>) -> McpError {
    McpError::Forbidden {
        reason: reason.into(),
    }
}
fn gateway_err(err: GatewayError) -> McpError {
    match err {
        GatewayError::Forbidden { reason } => McpError::Forbidden { reason },
        other => error(other),
    }
}
fn fs_error(err: io::Error) -> McpError {
    match err.kind() {
        io::ErrorKind::PermissionDenied => forbidden("Path access denied."),
        io::ErrorKind::NotFound => error("Path does not exist."),
        _ => error(err),
    }
}
fn opt_str<'a>(args: &'a Value, key: &str, max: usize) -> Result<Option<&'a str>, McpError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= max)
            .map(Some)
            .ok_or_else(|| error(format!("Invalid `{key}`."))),
    }
}
fn opt_bool(args: &Value, key: &str, default: bool) -> Result<bool, McpError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v
            .as_bool()
            .ok_or_else(|| error(format!("Invalid `{key}`."))),
    }
}
fn opt_usize(args: &Value, key: &str, min: usize, max: usize) -> Result<Option<usize>, McpError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|n| (min..=max).contains(n))
            .map(Some)
            .ok_or_else(|| error(format!("Invalid `{key}`."))),
    }
}

fn settings_snapshot(ctx: &ExternalMcpContext) -> Value {
    ctx.state
        .ws_rpc
        .dispatcher
        .settings()
        .map(|s| s.snapshot())
        .unwrap_or_else(|| SettingsStore::open(ctx.shell.home_dir()).snapshot())
}

fn project_summary(proj: &Value, canon: &Path) -> Value {
    json!({"projectId": proj["id"], "title": proj["title"],
        "workspaceRoot": strip_verbatim(canon).display().to_string(),
        "defaultModelSelection": proj["defaultModelSelection"]})
}

pub(super) fn check_folder(ctx: &ExternalMcpContext, raw: &str) -> Result<PathBuf, McpError> {
    validate_workspace_path(ctx.shell.home_dir(), &[], raw, false).map(|path| strip_verbatim(&path))
}

pub(super) fn has_workspace(ctx: &ExternalMcpContext) -> bool {
    let access = ctx.access.read().clone();
    if access.include_folders
        && access
            .folders
            .iter()
            .any(|p| p.to_str().is_some_and(|s| check_folder(ctx, s).is_ok()))
    {
        return true;
    }
    build_projects_snapshot_from_sqlite(ctx.shell.sqlite()).is_ok_and(|snap| {
        snap["projects"].as_array().into_iter().flatten().any(|p| {
            p["archivedAt"].is_null()
                && p["workspaceRoot"]
                    .as_str()
                    .is_some_and(|s| check_folder(ctx, s).is_ok())
        })
    })
}

// Headless configurations retain their environment-defined root boundary.
fn project_roots(ctx: &ExternalMcpContext) -> &[PathBuf] {
    if ctx.state.desktop_mobile_token.is_some() {
        &[]
    } else {
        &ctx.config.allowed_roots
    }
}

fn registration_roots(ctx: &ExternalMcpContext) -> Option<Vec<PathBuf>> {
    if ctx.state.desktop_mobile_token.is_none() {
        return (!ctx.config.allowed_roots.is_empty()).then(|| ctx.config.allowed_roots.clone());
    }
    let access = ctx.access.read();
    (access.include_folders && !access.folders.is_empty()).then(|| access.folders.clone())
}

pub(super) fn project(ctx: &ExternalMcpContext, args: &Value, create: bool) -> ResultValue {
    resolve_project(
        &ctx.shell,
        project_roots(ctx),
        registration_roots(ctx),
        args,
        create,
    )
}

fn resolve_project(
    shell: &ShellStore,
    allowed_roots: &[PathBuf],
    registration: Option<Vec<PathBuf>>,
    args: &Value,
    create: bool,
) -> ResultValue {
    let (project_id, raw_path) = (
        opt_str(args, "projectId", MAX_PATH_LEN)?,
        opt_str(args, "path", MAX_PATH_LEN)?,
    );
    if project_id.is_none() && raw_path.is_none() {
        return Err(error("Provide `projectId` or `path`."));
    }
    // Serialize lookup and registration for concurrent dispatches of the same new root.
    static REGISTRATION: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
    let _registration = create.then(|| REGISTRATION.lock());
    let snap = build_projects_snapshot_from_sqlite(shell.sqlite()).map_err(gateway_err)?;
    let projects = snap["projects"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if let Some(pid) = project_id {
        let found = projects
            .iter()
            .find(|p| p["id"].as_str() == Some(pid))
            .ok_or_else(|| error(format!("Project `{pid}` not found.")))?;
        if !found["archivedAt"].is_null() {
            return Err(forbidden("Project is archived."));
        }
        let root = found["workspaceRoot"]
            .as_str()
            .ok_or_else(|| error("Project has no workspaceRoot."))?;
        let canon = validate_workspace_path(shell.home_dir(), allowed_roots, root, false)?;
        if canon.parent().is_none() {
            return Err(forbidden("Select a project within this drive."));
        }
        if let Some(raw) = raw_path {
            let req = validate_workspace_path(shell.home_dir(), allowed_roots, raw, false)?;
            if !same_path(&canon, &req) {
                return Err(error("`path` does not match `projectId`."));
            }
        }
        return Ok(project_summary(found, &canon));
    }
    let canon = validate_workspace_path(
        shell.home_dir(),
        allowed_roots,
        raw_path.ok_or_else(|| error("Provide `projectId` or `path`."))?,
        false,
    )?;
    if canon.parent().is_none() {
        return Err(forbidden("Select a project within this drive."));
    }
    if let Some(existing) = projects.iter().find(|p| {
        p["workspaceRoot"]
            .as_str()
            .is_some_and(|r| same_path(Path::new(r), &canon))
    }) {
        if !existing["archivedAt"].is_null() {
            return Err(forbidden("Project is archived."));
        }
        return Ok(project_summary(existing, &canon));
    }
    if !create {
        return Err(forbidden(
            "Workspace is not registered and project creation is not permitted.",
        ));
    }
    let permitted =
        registration.ok_or_else(|| forbidden("Only registered projects are accessible."))?;
    validate_workspace_path(
        shell.home_dir(),
        &permitted,
        raw_path.unwrap_or_default(),
        false,
    )?;
    let display_root = strip_verbatim(&canon).display().to_string();
    let title = canon
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Project");
    let created = shell.mutate_project(&json!({
        "type": "project.create", "commandId": format!("ext-mcp-proj:{}", random_hex(12)),
        "projectId": format!("proj_{}", random_hex(8)), "title": title, "workspaceRoot": display_root,
    })).map_err(gateway_err)?;
    Ok(project_summary(&created, &canon))
}

fn recent_threads(shell: &ShellStore, project_id: &str) -> Result<Vec<Value>, McpError> {
    let pid = project_id.to_owned();
    shell.sqlite().read(move |conn| {
        let mut stmt = conn.prepare(
            "SELECT t.thread_id, t.title, coalesce(t.provider_instance_id, json_extract(t.payload_json,'$.providerInstanceId'), t.default_provider), \
             t.runtime_mode, t.interaction_mode, json_extract(t.payload_json,'$.branch'), t.updated_at, \
             (SELECT r.status FROM orchestration_v2_projection_runs r WHERE r.thread_id=t.thread_id ORDER BY r.ordinal DESC LIMIT 1) \
             FROM orchestration_v2_projection_threads t WHERE t.project_id=?1 AND t.deleted_at IS NULL AND t.archived_at IS NULL \
             ORDER BY t.updated_at DESC LIMIT ?2",
        )?;
        let mut rows = stmt.query((&pid, 10i64))?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            out.push(json!({"threadId": r.get::<_, String>(0)?, "title": r.get::<_, String>(1)?,
                "providerInstanceId": r.get::<_, Option<String>>(2)?, "runtimeMode": r.get::<_, String>(3)?,
                "interactionMode": r.get::<_, String>(4)?, "branch": r.get::<_, Option<String>>(5)?,
                "updatedAt": r.get::<_, String>(6)?, "status": r.get::<_, Option<String>>(7)?.unwrap_or_else(|| "idle".into())}));
        }
        Ok(out)
    }).map_err(error)
}

async fn read_git_summary(root: &Path) -> Value {
    let empty = |is_repo| json!({"isRepo": is_repo, "branch": null, "dirty": false, "changedFiles": 0, "staged": 0, "unstaged": 0, "untracked": 0});
    if !VcsEngine::is_git_repository_fast(root) {
        return empty(false);
    }
    match VcsEngine::new().read_porcelain_status(root).await {
        Ok(s) => {
            json!({"isRepo": true, "branch": s.branch, "headOid": s.head_oid, "upstream": s.upstream,
            "ahead": s.ahead, "behind": s.behind, "dirty": s.is_dirty(), "changedFiles": s.entries.len(),
            "staged": s.entries.iter().filter(|e| e.staged).count(), "unstaged": s.entries.iter().filter(|e| e.unstaged).count(),
            "untracked": s.entries.iter().filter(|e| e.untracked).count()})
        }
        Err(_) => json!({"isRepo":true,"statusUnavailable":true}),
    }
}

async fn select_workspace(
    ctx: &ExternalMcpContext,
    scope: &McpInvocationScope,
    args: Value,
) -> ResultValue {
    let can_create = can_operate(scope);
    let allow_create = opt_bool(&args, "create", can_create)?;
    if allow_create && !can_create {
        return Err(forbidden(
            "Project creation requires orchestration:operate and non-plan mode.",
        ));
    }
    let (shell, allowed_roots) = (Arc::clone(&ctx.shell), project_roots(ctx).to_vec());
    let registration = registration_roots(ctx);
    let settings = settings_snapshot(ctx);
    let (mut proj, threads) = tokio::task::spawn_blocking(move || {
        let mut proj = resolve_project(&shell, &allowed_roots, registration, &args, allow_create)?;
        let pid = proj["projectId"]
            .as_str()
            .ok_or_else(|| error("Missing projectId."))?;
        let threads = recent_threads(&shell, pid)?;
        let selection = &proj["defaultModelSelection"];
        if let Some(instance) = selection["instanceId"].as_str() {
            let provider = crate::provider_option_sanitizer::instance_catalog(
                shell.home_dir(),
                &settings,
                instance,
            );
            proj["defaultModelSelection"] = capabilities::public_selection(
                &settings,
                std::slice::from_ref(provider.as_ref()),
                pid,
                selection,
            );
        } else {
            proj["defaultModelSelection"] = Value::Null;
        }
        Ok::<_, McpError>((proj, threads))
    })
    .await
    .map_err(|_| error("Workspace selection failed."))??;
    let root = proj["workspaceRoot"]
        .as_str()
        .ok_or_else(|| error("Missing workspaceRoot."))?
        .to_owned();
    proj["git"] = read_git_summary(Path::new(&root)).await;
    proj["recentThreads"] = Value::Array(threads);
    Ok(proj)
}
