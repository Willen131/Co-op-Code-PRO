//! SQLite-backed OrchestrationV2 shell snapshots, thread projections, and project/thread mutations with live broadcast
//! Exact `packages/contracts/src/{orchestrationV2,orchestrationProject,project}.ts` wire shapes

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use coop_server_runtime::event_sink::EventSink;
use coop_sqlite::SqliteKernel;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::broadcast;

#[path = "projects_transfer.rs"]
mod projects_transfer;
pub(crate) use projects_transfer::owned_dir;
#[path = "ws_command.rs"]
mod command;
#[path = "ws_provider.rs"]
mod provider;
#[path = "usage_limit.rs"]
mod usage_limit;
#[cfg(test)]
pub(crate) use command::title::{driver_allowed_by_policy, resolve_real_model};
pub(crate) use provider::registered_checkout;

#[cfg(test)]
#[path = "ws_command_tests.rs"]
mod command_tests;

use crate::GatewayError;
use crate::auth::{random_hex, unix_now_secs};
use crate::auth_schema::format_unix_secs_rfc3339;
use crate::projection_sql_history::search_threads;
use crate::projection_sql_shell::{
    load_archived_shell_snapshot, load_thread_link_metadata, load_thread_titles,
};
use crate::projection_sql_thread::{load_thread_projection, load_turn_item};
use crate::ws_rpc_shell_codec::{
    build_new_thread_from_payload, read_latest_sequence, read_projects_from_sqlite,
    read_single_project, required_str,
};
pub use crate::ws_rpc_shell_codec::{
    build_projects_snapshot_from_sqlite, build_shell_snapshot_from_sqlite,
};

pub struct ShellStore {
    pub(crate) direct: crate::external_mcp::DirectSessionRegistry,
    pub(crate) claude_tasks: coop_server_runtime::claude_tasks::ClaudeTasks,
    pub(crate) secret_requests: crate::ws_rpc_live::secret_requests::SecretRequests,
    sqlite: Arc<SqliteKernel>,
    home_dir: PathBuf,
    seq: AtomicU64,
    sink: EventSink,
    log_id: Option<String>,
    provider: std::sync::OnceLock<coop_server_runtime::provider_execution::ProviderExecution>,
    checkout_host: std::sync::OnceLock<(std::sync::Weak<ShellStore>, tokio::runtime::Handle)>,
    self_weak: std::sync::OnceLock<std::sync::Weak<ShellStore>>,
    terminals: std::sync::OnceLock<Arc<crate::ws_rpc_terminal::TerminalRpcHandler>>,
    settings: std::sync::OnceLock<Arc<crate::ws_rpc_settings::SettingsStore>>,
    attachments: std::sync::OnceLock<Arc<crate::attachments::AttachmentStore>>,
    worktree_cancels: Mutex<std::collections::HashMap<String, tokio_util::sync::CancellationToken>>,
    fail_unattached_start: std::sync::atomic::AtomicBool,
    scratch_transfers: Mutex<()>,
    mutations: Mutex<()>,
    limit_recovery: usage_limit::LimitRecovery,
    events_tx: broadcast::Sender<Value>,
}

impl ShellStore {
    pub(crate) fn publish_direct(
        &self,
        result: &coop_server_runtime::event_sink::CommitCommandResult,
        thread: &str,
    ) {
        self.publish_thread_commit(result, thread.to_owned(), false);
    }

    pub fn new(sqlite: Arc<SqliteKernel>, home_dir: PathBuf) -> Self {
        let initial_seq = read_latest_sequence(&sqlite).unwrap_or(0);
        let (events_tx, _) = broadcast::channel(256);
        Self {
            claude_tasks: Default::default(),
            direct: Default::default(),
            secret_requests: Default::default(),
            log_id: sqlite.read(|db| Ok(coop_sqlite::event_log_id(db)?)).ok(),
            sink: EventSink::new(Arc::clone(&sqlite)),
            scratch_transfers: Mutex::new(()),
            mutations: Mutex::new(()),
            limit_recovery: Default::default(),
            provider: std::sync::OnceLock::new(),
            checkout_host: std::sync::OnceLock::new(),
            self_weak: std::sync::OnceLock::new(),
            terminals: std::sync::OnceLock::new(),
            settings: std::sync::OnceLock::new(),
            attachments: std::sync::OnceLock::new(),
            worktree_cancels: Mutex::default(),
            fail_unattached_start: std::sync::atomic::AtomicBool::new(true),
            sqlite,
            home_dir,
            seq: AtomicU64::new(initial_seq),
            events_tx,
        }
    }

    pub(crate) fn attach_runtime_services(
        self: &Arc<Self>,
        terminals: Arc<crate::ws_rpc_terminal::TerminalRpcHandler>,
        settings: Arc<crate::ws_rpc_settings::SettingsStore>,
    ) {
        coop_server_runtime::event_sink_sql::skills::start_backfill(Arc::downgrade(&self.sqlite));
        let _ = self.self_weak.set(Arc::downgrade(self));
        let _ = self.terminals.set(terminals);
        let _ = self.settings.set(settings);
        if self.provider.get().is_some() {
            self.start_limit_recovery();
        }
    }

    pub(crate) fn attach_attachments(&self, attachments: Arc<crate::attachments::AttachmentStore>) {
        let _ = self.attachments.set(attachments);
    }

    pub(crate) fn register_worktree_cancel(
        &self,
        thread_id: &str,
    ) -> tokio_util::sync::CancellationToken {
        let token = tokio_util::sync::CancellationToken::new();
        if let Some(prev) = self
            .worktree_cancels
            .lock()
            .insert(thread_id.to_owned(), token.clone())
        {
            prev.cancel();
        }
        token
    }

    pub(crate) fn cancel_worktree_setup(&self, thread_id: &str) {
        if let Some(token) = self.worktree_cancels.lock().remove(thread_id) {
            token.cancel();
        }
    }

    pub(crate) fn clear_worktree_cancel(&self, thread_id: &str) {
        self.worktree_cancels.lock().remove(thread_id);
    }

    #[cfg(test)]
    pub(crate) fn allow_unattached_runs(&self) {
        self.fail_unattached_start.store(false, Ordering::Release);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Value> {
        self.events_tx.subscribe()
    }

    pub fn sqlite(&self) -> &Arc<SqliteKernel> {
        &self.sqlite
    }

    pub(crate) fn executor(
        &self,
    ) -> Option<&coop_server_runtime::provider_execution::ProviderExecution> {
        self.provider.get()
    }

    pub fn home_dir(&self) -> &std::path::Path {
        &self.home_dir
    }

    pub fn event_sink(&self) -> &EventSink {
        &self.sink
    }

    /// Same relay as subscribeTerminalMetadata, without a client snapshot or process sampling.
    pub fn subscribe_terminal_metadata(&self) -> Option<broadcast::Receiver<Value>> {
        self.terminals.get().map(|handler| handler.metadata_events())
    }

    pub(crate) fn changes_for_log(&self, id: &str) -> Option<&coop_server_runtime::ShellChangeLog> {
        (self.log_id.as_deref() == Some(id)).then(|| self.sink.shell_change_log())
    }

    pub fn subscribe_thread(
        &self,
        thread_id: &str,
    ) -> broadcast::Receiver<Arc<coop_server_runtime::event_sink::SequencedEvent>> {
        self.sink.subscribe_thread(thread_id)
    }

    pub fn current_sequence(&self) -> u64 {
        self.seq.load(Ordering::Acquire)
    }

    pub fn shell_snapshot(&self) -> Result<Value, GatewayError> {
        build_shell_snapshot_from_sqlite(&self.sqlite, self.current_sequence())
    }

    pub fn archived_shell_snapshot(&self) -> Result<Value, GatewayError> {
        load_archived_shell_snapshot(&self.sqlite, self.current_sequence())
    }

    pub fn thread_projection(&self, thread_id: &str) -> Result<Value, GatewayError> {
        load_thread_projection(&self.sqlite, thread_id, self.current_sequence()).map(|(_, p)| p)
    }

    pub fn thread_projection_with_seq(
        &self,
        thread_id: &str,
    ) -> Result<(u64, Value), GatewayError> {
        load_thread_projection(&self.sqlite, thread_id, self.current_sequence())
    }

    pub fn turn_item(&self, thread_id: &str, item_id: &str) -> Result<Value, GatewayError> {
        load_turn_item(&self.sqlite, thread_id, item_id)
    }

    pub fn search_threads(&self, payload: &Value) -> Result<Value, GatewayError> {
        search_threads(&self.sqlite, self.current_sequence(), payload)
    }

    pub fn thread_titles(&self, thread_ids: &[String]) -> Result<Value, GatewayError> {
        load_thread_titles(&self.sqlite, thread_ids)
    }

    pub fn thread_link_metadata(&self, thread_ids: &[String]) -> Result<Value, GatewayError> {
        load_thread_link_metadata(&self.sqlite, thread_ids)
    }
}

impl ShellStore {
    pub fn mutate_project(&self, payload: &Value) -> Result<Value, GatewayError> {
        use coop_sqlite::SqliteError;
        use rusqlite::OptionalExtension;
        let _serial = self.mutations.lock();
        let project_id = required_str(payload, "projectId")?;
        let kind = required_str(payload, "type")?;
        let event_type = match kind.as_str() {
            "project.create" => "project.created",
            "project.update" => "project.meta-updated",
            "project.delete" => "project.deleted",
            _ => {
                return Err(GatewayError::BadRequest {
                    reason: format!("unsupported project mutation {kind}"),
                });
            }
        };
        let cmd = payload["commandId"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("project:{}", random_hex(12)));
        let now = format_unix_secs_rfc3339(unix_now_secs());
        let mut event = json!({"projectId":project_id});
        if kind == "project.create" {
            let root = required_str(payload, "workspaceRoot")?;
            if payload["createWorkspaceRootIfMissing"] == true {
                std::fs::create_dir_all(&root).map_err(|err| GatewayError::Internal {
                    reason: err.to_string(),
                })?;
            }
            event["workspaceRoot"] = json!(root);
            event["title"] = json!(
                payload["title"]
                    .as_str()
                    .filter(|t| !t.trim().is_empty())
                    .unwrap_or("Project")
                    .trim()
            );
            event["createdAt"] = json!(now);
            event["scripts"] = payload
                .get("scripts")
                .filter(|v| v.is_array())
                .cloned()
                .unwrap_or_else(|| json!([]));
            event["defaultModelSelection"] = payload["defaultModelSelection"].clone();
        } else if kind == "project.update" {
            for key in ["title", "workspaceRoot"] {
                if payload.get(key).is_some() {
                    event[key] = json!(required_str(payload, key)?);
                }
            }
            for key in [
                "defaultModelSelection",
                "defaultThreadEnvMode",
                "autoPull",
                "projectIcon",
                "faviconPath",
                "scripts",
            ] {
                if let Some(value) = payload.get(key) {
                    event[key] = value.clone();
                }
            }
            for (key, field) in [("pinned", "pinnedAt"), ("archived", "archivedAt")] {
                if let Some(flag) = payload[key].as_bool() {
                    event[field] = if flag { json!(now) } else { Value::Null };
                }
            }
            if event.as_object().is_none_or(|m| m.len() == 1) {
                return Err(GatewayError::BadRequest {
                    reason: "missing supported project changes".into(),
                });
            }
        } else {
            event["deletedAt"] = json!(now);
        }
        event["updatedAt"] = json!(now);
        let pid = project_id.clone();
        let (seq, committed, accepted) = self.sqlite.submit_write(move |tx| {
            let receipt = tx.query_row("SELECT aggregate_id, command_type, result_sequence, accepted_at, status
                FROM orchestration_command_receipts WHERE command_id=?1",[&cmd],
                |r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,u64>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?))).optional()?;
            if let Some((id,ty,seq,time,status))=receipt {
                if id!=pid || ty!=kind || status!="accepted" {
                    return Err(SqliteError::WriteRejected {reason:"project commandId conflict".into()});
                }
                return Ok((seq,false,time));
            }
            if event_type == "project.deleted" && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_threads
                    WHERE project_id=?1 AND deleted_at IS NULL)", [&pid], |row| row.get::<_,bool>(0)
            )? {
                return Err(SqliteError::WriteRejected { reason: "project still has threads".into() });
            }
            let body=event.to_string();
            let count=match event_type {
                "project.created" => tx.execute("INSERT INTO projection_projects
                    (project_id,title,workspace_root,scripts_json,created_at,updated_at,default_model_selection_json)
                    VALUES (?1,json_extract(?2,'$.title'),json_extract(?2,'$.workspaceRoot'),json_extract(?2,'$.scripts'),
                    ?3,?3,json_extract(?2,'$.defaultModelSelection'))
                    ON CONFLICT(project_id) DO NOTHING",(&pid,&body,&now))?,
                "project.meta-updated" => tx.execute("UPDATE projection_projects SET
                    title=COALESCE(json_extract(?2,'$.title'),title),
                    has_custom_title=CASE WHEN json_type(?2,'$.title') IS NULL THEN has_custom_title ELSE 1 END,
                    workspace_root=COALESCE(json_extract(?2,'$.workspaceRoot'),workspace_root),
                    scripts_json=COALESCE(json_extract(?2,'$.scripts'),scripts_json),
                    auto_pull=COALESCE(json_extract(?2,'$.autoPull'),auto_pull),
                    default_model_selection_json=CASE WHEN json_type(?2,'$.defaultModelSelection') IS NULL THEN default_model_selection_json ELSE json_extract(?2,'$.defaultModelSelection') END,
                    default_thread_env_mode=CASE WHEN json_type(?2,'$.defaultThreadEnvMode') IS NULL THEN default_thread_env_mode ELSE json_extract(?2,'$.defaultThreadEnvMode') END,
                    favicon_path=CASE WHEN json_type(?2,'$.faviconPath') IS NULL THEN favicon_path ELSE json_extract(?2,'$.faviconPath') END,
                    project_icon_json=CASE WHEN json_type(?2,'$.projectIcon') IS NULL THEN project_icon_json ELSE json_extract(?2,'$.projectIcon') END,
                    pinned_at=CASE WHEN json_type(?2,'$.pinnedAt') IS NULL THEN pinned_at ELSE json_extract(?2,'$.pinnedAt') END,
                    archived_at=CASE WHEN json_type(?2,'$.archivedAt') IS NULL THEN archived_at ELSE json_extract(?2,'$.archivedAt') END,
                    updated_at=?3 WHERE project_id=?1 AND deleted_at IS NULL",(&pid,&body,&now))?,
                _ => tx.execute("UPDATE projection_projects SET deleted_at=?2,updated_at=?2 WHERE project_id=?1 AND deleted_at IS NULL",(&pid,&now))?,
            };
            if count==0 {
                let reason = if event_type=="project.created" {"duplicate project"} else {"missing project"};
                return Err(SqliteError::WriteRejected{reason:reason.into()});
            }
            let seq: u64 = tx.query_row(coop_server_runtime::event_sink_sql::NEXT_EVENT_SEQUENCE, [], |r|r.get(0))?;
            tx.execute("INSERT INTO orchestration_events (event_id,aggregate_kind,stream_id,stream_version,event_type,
                occurred_at,command_id,actor_kind,payload_json,metadata_json,application_event_version,sequence)
                SELECT ?1,'project',?2,COALESCE(MAX(stream_version),0)+1,?3,?4,?5,'user',?6,'{}',2,?7
                FROM orchestration_events WHERE aggregate_kind='project' AND stream_id=?2",
                (format!("project:{cmd}"),&pid,event_type,&now,&cmd,&body,seq))?;
            tx.execute("INSERT INTO orchestration_command_receipts
                (command_id,aggregate_kind,aggregate_id,accepted_at,result_sequence,status,command_type)
                VALUES (?1,'project',?2,?3,?4,'accepted',?5)",(&cmd,&pid,&now,seq,&kind))?;
            Ok((seq,true,now))
        }).map_err(|err|match err {
            SqliteError::WriteRejected{reason}=>GatewayError::BadRequest{reason},
            _=>GatewayError::Internal{reason:err.to_string()},
        })?;
        self.seq.fetch_max(seq, Ordering::AcqRel);
        if committed {
            self.sink.shell_change_log().record(
                "project",
                &project_id,
                coop_primitives::EventSequence(i64::try_from(seq).map_err(|err| {
                    GatewayError::Internal {
                        reason: err.to_string(),
                    }
                })?),
            );
        }
        let mut project = read_single_project(&self.sqlite, &project_id)?;
        let deleted = event_type == "project.deleted";
        if committed {
            let _ = self.events_tx.send(if deleted {
                json!({"kind":"project.removed","sequence":seq,"projectId":project_id})
            } else {
                json!({"kind":"project.updated","sequence":seq,"project":project})
            });
        }
        project["deletedAt"] = if deleted {
            json!(accepted)
        } else {
            Value::Null
        };
        Ok(project)
    }

    pub fn create_new_project(&self, name: &str) -> Result<Value, GatewayError> {
        let trimmed = name.trim();
        if trimmed.is_empty() || trimmed.contains(['/', '\\', ':']) || matches!(trimmed, "." | "..")
        {
            return Err(GatewayError::BadRequest {
                reason: String::from("project name cannot be empty"),
            });
        }
        let project_id = format!("proj_{}", random_hex(8));
        let root = self.home_dir.join("projects").join(trimmed);
        std::fs::create_dir_all(&root).map_err(|err| GatewayError::Internal {
            reason: format!("create project folder: {err}"),
        })?;
        let workspace_root = root.display().to_string();
        let _ = self.mutate_project(&json!({
            "type": "project.create",
            "commandId": format!("cmd_{}", random_hex(8)),
            "projectId": project_id,
            "title": trimmed,
            "workspaceRoot": workspace_root,
        }))?;
        Ok(json!({ "projectId": project_id, "workspaceRoot": workspace_root }))
    }

    pub fn ensure_scratch_project(&self) -> Result<Value, GatewayError> {
        let scratch_dir =
            crate::workspace_roots::resolve_scratch_root(&self.home_dir).ok_or_else(|| {
                GatewayError::BadRequest {
                    reason: String::from("Scratch workspace is disabled inside a Git repository."),
                }
            })?;
        std::fs::create_dir_all(&scratch_dir).map_err(|e| GatewayError::Internal {
            reason: e.to_string(),
        })?;
        let root_str = scratch_dir.display().to_string();
        let projects = read_projects_from_sqlite(&self.sqlite, false)?;
        if let Some(existing) = projects
            .iter()
            .find(|p| {
                p.get("workspaceRoot")
                    .and_then(Value::as_str)
                    .is_some_and(|r| {
                        crate::workspace_roots::same_path(std::path::Path::new(r), &scratch_dir)
                    })
            })
            .and_then(|p| p.get("id").and_then(Value::as_str))
        {
            return Ok(json!({ "projectId": existing }));
        }
        let project_id = String::from("proj_scratch");
        let _ = self.mutate_project(&json!({
            "type": "project.create",
            "commandId": format!("cmd_{}", random_hex(8)),
            "projectId": project_id,
            "title": "Scratch",
            "workspaceRoot": root_str,
        }))?;
        Ok(json!({ "projectId": project_id }))
    }
}
