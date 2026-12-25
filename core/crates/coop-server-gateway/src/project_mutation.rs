//! @layer L3
//! @purpose Share authorization, SQLite mutation and shell notification between HTTP and WS.
//! @invariants A phone must have access to both the current and requested workspace.

use std::path::Path;
use std::sync::Arc;

use coop_contracts::MobileFileRequest;
use coop_sqlite::SqliteKernel;
use serde_json::Value;
use tokio::sync::Mutex;

use crate::auth::AuthenticatedSession;
use crate::mobile_files::{MobileFileResponse, MobileFilesService};
use crate::ws_rpc_shell_codec::read_single_project;
use crate::ws_rpc_shell_store::ShellStore;
use crate::GatewayError;

pub struct ProjectMutations {
    sqlite: Arc<SqliteKernel>,
    shell: Arc<ShellStore>,
    mobile: Option<Arc<MobileFilesService>>,
    writes: Arc<Mutex<()>>,
}

fn denied() -> GatewayError {
    GatewayError::Forbidden { reason: "project mutation not permitted".into() }
}

fn invalid() -> GatewayError {
    GatewayError::BadRequest { reason: "invalid_command".into() }
}

pub(crate) fn contains_secret(value: &Value) -> bool {
    match value {
        Value::Array(entries) => entries.iter().any(contains_secret),
        Value::Object(obj) => (obj.contains_key("provider") && obj.contains_key("reference"))
            || obj.values().any(contains_secret),
        _ => false,
    }
}

fn required<'a>(body: &'a Value, key: &str) -> Result<&'a str, GatewayError> {
    body.get(key).and_then(Value::as_str).filter(|s| !s.trim().is_empty()).ok_or_else(invalid)
}

fn validate_fields(body: &Value) -> Result<(), GatewayError> {
    for key in ["pinned","archived","autoPull","force","createWorkspaceRootIfMissing"] {
        if body.get(key).is_some_and(|v| !v.is_boolean()) { return Err(invalid()); }
    }
    if let Some(mode) = body.get("defaultThreadEnvMode").filter(|v| !v.is_null())
        && !matches!(mode.as_str(), Some("worktree" | "local")) { return Err(invalid()); }
    if let Some(model) = body.get("defaultModelSelection").filter(|v| !v.is_null()) {
        required(model,"instanceId")?;
        required(model,"model")?;
    }
    if let Some(icon) = body.get("projectIcon").filter(|v| !v.is_null()) {
        match required(icon,"kind")? {
            "emoji" => { required(icon,"emoji")?; }
            "lucide" => { required(icon,"name")?; required(icon,"color")?; }
            "monogram" => { required(icon,"text")?; required(icon,"color")?; }
            _ => return Err(invalid()),
        }
    }
    if body.get("faviconPath").is_some_and(|v| !v.is_null()) {
        required(body, "faviconPath")?;
    }
    if let Some(scripts) = body.get("scripts") {
        for script in scripts.as_array().ok_or_else(invalid)? {
            for key in ["id","name","command","icon"] { required(script,key)?; }
            if !script["runOnWorktreeCreate"].is_boolean() { return Err(invalid()); }
        }
    }
    Ok(())
}

impl ProjectMutations {
    pub(crate) fn new(sqlite: Arc<SqliteKernel>, shell: Arc<ShellStore>) -> Self {
        Self { sqlite, shell, mobile: None, writes: Arc::new(Mutex::new(())) }
    }

    pub(crate) fn attach_mobile_files(&mut self, files: Arc<MobileFilesService>) {
        self.mobile = Some(files);
    }

    async fn shared(&self, path: &Path, directory: bool) -> Result<(), GatewayError> {
        if !path.is_absolute() {
            return Err(denied());
        }
        let files = self.mobile.as_ref().ok_or_else(denied)?;
        let path = path.to_str().ok_or_else(denied)?.to_owned();
        let located = files.handle_request(MobileFileRequest::Locate { path }).await;
        match located {
            Ok(MobileFileResponse::Json(info)) if info["directory"].as_bool() == Some(directory) => Ok(()),
            _ => Err(denied()),
        }
    }

    pub(crate) async fn execute(
        &self,
        payload: Value,
        session: &AuthenticatedSession,
    ) -> Result<Value, GatewayError> {
        if session.is_mcp_client || !session.has_scope("orchestration:operate") {
            return Err(denied());
        }
        if let Some(scripts) = payload.get("scripts") {
            if !session.has_scope("settings:write")
                || (contains_secret(scripts) && !session.has_scope("providers:manage")) {
                return Err(denied());
            }
            if !scripts.is_array() {
                return Err(invalid());
            }
        }
        validate_fields(&payload)?;
        let kind = required(&payload, "type")?;
        let id = required(&payload, "projectId")?;
        required(&payload, "commandId")?;
        if !matches!(kind, "project.create" | "project.update" | "project.delete") {
            return Err(invalid());
        }
        if kind == "project.create" || payload.get("title").is_some() {
            required(&payload, "title")?;
        }
        let target = if kind == "project.create" || payload.get("workspaceRoot").is_some() {
            Some(required(&payload, "workspaceRoot")?)
        } else {
            None
        };
        let guard = Arc::clone(&self.writes).lock_owned().await;
        if session.is_mobile_access {
            let previous = if kind == "project.create" {
                None
            } else {
                let existing = read_single_project(&self.sqlite, id).map_err(|_| denied())?;
                let path = required(&existing, "workspaceRoot")?.to_owned();
                self.shared(Path::new(&path), true).await?;
                Some(path)
            };
            if let Some(root) = target {
                self.shared(Path::new(root), true).await?;
            }
            if let Some(icon) = payload.get("faviconPath").and_then(Value::as_str) {
                let root = target.or(previous.as_deref()).ok_or_else(invalid)?;
                self.shared(&Path::new(root).join(icon), false).await?;
            }
        }
        let shell = Arc::clone(&self.shell);
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            shell.mutate_project(&payload)
        }).await.map_err(|e| GatewayError::Internal { reason: e.to_string() })?
    }
}
