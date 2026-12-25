//! @layer L3
//! @purpose Admit new provider turns and stop only the requested active run.
//! @invariants The executable is supplied by the host and the project root comes from SQLite.
//! @public-surface ShellStore::start_provider, shutdown_provider, force_stop

use super::*;
use coop_server_runtime::event_sink::CommitCommandResult;
use coop_server_runtime::provider_execution::ProviderExecution;
use rusqlite::OptionalExtension;

fn internal(reason: impl ToString) -> GatewayError {
    GatewayError::Internal {
        reason: reason.to_string(),
    }
}

impl ShellStore {
    pub(crate) async fn upload_feedback(
        &self,
        thread: &str,
        params: Value,
    ) -> Result<Value, GatewayError> {
        let stopped = || GatewayError::ServiceUnavailable {
            reason: "No active Codex session for feedback.".into(),
        };
        self.provider
            .get()
            .ok_or_else(stopped)?
            .codex_feedback(thread, params)
            .await
            .map_err(|_| stopped())
    }

    pub(super) fn worker_sink(self: &Arc<Self>) -> EventSink {
        let weak = Arc::downgrade(self);
        self.sink
            .clone()
            .with_async_observer(Arc::new(move |commit| {
                let Some(shell) = weak.upgrade() else { return };
                let Some(first) = commit.events.first() else {
                    return;
                };
                let _serial = shell.mutations.lock();
                shell.publish_thread_commit(commit, first.event.base.thread_id.clone(), false);
                shell.deliver_completions(commit);
                for row in &commit.events {
                    let event = &row.event;
                    if event.event_type != "run.updated" || event.base.driver.is_none() {
                        continue;
                    }
                    let Some(run) = event.payload["id"].as_str() else {
                        continue;
                    };
                    match event.payload["status"].as_str() {
                        Some("running") => shell.promote_ready_steers(&event.base.thread_id, run),
                        Some("interrupted" | "failed") => {
                            shell.start_restart(&event.base.thread_id, run)
                        }
                        Some("completed") => {
                            shell.start_after_completion(&event.base.thread_id, run)
                        }
                        _ => {}
                    }
                }
            }))
    }

    fn deliver_completions(&self, commit: &CommitCommandResult) {
        for row in &commit.events {
            let event = &row.event;
            if event.event_type != "run.updated" {
                continue;
            }
            let tid = &event.base.thread_id;
            let run = &event.payload;
            if let Some(id) = run["delegatedCompletion"]["delivery"]["messageId"].as_str() {
                self.start_reserved_wake(tid, id);
            }
            if event.base.driver.is_none() {
                continue;
            }
            if run["status"] == "running" {
                if let Some(id) = run["userMessageId"].as_str() {
                    let wake = self.sqlite.read(|db| Ok(db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_messages
                         WHERE thread_id=?1 AND message_id=?2 AND json_extract(payload_json,'$.delegatedCompletion.parentRunId') IS NOT NULL)",
                        (tid,id), |r| r.get::<_,bool>(0))?));
                    if matches!(wake, Ok(true)) {
                        self.commit_queue_followup(
                            tid,
                            format!("accept:{id}"),
                            "notification.delivery.accept",
                            serde_json::Map::from_iter([("messageId".into(), json!(id))]),
                        );
                    }
                }
            } else if run["status"] == "completed" {
                let pending = self.sqlite.read(|db| {
                    let mut query = db.prepare(
                        "SELECT subagent_id FROM orchestration_v2_projection_subagents
                        WHERE thread_id=?1 AND run_id=?2 AND origin='app_owned'
                        AND completion_delivery_state='pending' ORDER BY started_at,subagent_id",
                    )?;
                    Ok(query
                        .query_map((tid, run["id"].as_str()), |r| r.get::<_, String>(0))?
                        .collect::<Result<Vec<_>, _>>()?)
                });
                if let Ok(tasks) = pending {
                    for id in tasks {
                        self.commit_queue_followup(
                            tid,
                            format!("settled-wake:{id}"),
                            "delegated_task.completion-delivery.acknowledge",
                            serde_json::Map::from_iter([
                                ("taskId".into(), json!(id)),
                                ("observedByRunId".into(), Value::Null),
                            ]),
                        );
                    }
                }
            }
        }
    }

    pub fn start_provider(
        self: &Arc<Self>,
        binary: PathBuf,
        router: Option<&Arc<coop_mcp::McpServerRouter>>,
    ) -> Result<(), GatewayError> {
        self.start_providers(Some(binary), None, None, router)
    }

    pub fn start_providers(
        self: &Arc<Self>,
        codex: Option<PathBuf>,
        claude: Option<PathBuf>,
        codex_home: Option<PathBuf>,
        router: Option<&Arc<coop_mcp::McpServerRouter>>,
    ) -> Result<(), GatewayError> {
        self.start_configured(codex, claude, codex_home, router, Default::default())
    }

    pub fn start_configured(
        self: &Arc<Self>,
        codex: Option<PathBuf>,
        claude: Option<PathBuf>,
        codex_home: Option<PathBuf>,
        router: Option<&Arc<coop_mcp::McpServerRouter>>,
        programs: coop_server_runtime::provider_execution::programs::Programs,
    ) -> Result<(), GatewayError> {
        let settings = self
            .settings
            .get()
            .map(|s| s.snapshot())
            .unwrap_or_else(|| crate::ws_rpc_settings::SettingsStore::open(&self.home_dir).snapshot());
        let secrets =
            coop_server_runtime::ServerSecretStore::new(self.home_dir.join("userdata/secrets")).ok();
        let (_, meta) = coop_server_runtime::provider_execution::programs::discover_with_meta(
            &settings,
            secrets.as_ref(),
            Some(&self.home_dir),
        );
        let mut executor = ProviderExecution::start_configured_with_meta(
            self.worker_sink(),
            codex,
            claude,
            self.claude_tasks.clone(),
            codex_home,
            programs,
            meta,
        )
        .map_err(internal)?
        .with_cleanup_hook(self.cleanup_hook());
        if let Some(router) = router {
            executor = executor.with_mcp(router);
        }
        self.provider
            .set(executor)
            .map_err(|_| internal("provider already started"))
    }

    pub(crate) fn refresh_providers_from_settings(&self, settings: &Value) {
        let Some(executor) = self.provider.get() else {
            return;
        };
        let secrets =
            coop_server_runtime::ServerSecretStore::new(self.home_dir.join("userdata/secrets")).ok();
        executor.refresh_from_settings(settings, secrets.as_ref(), Some(&self.home_dir));
    }

    fn cleanup_hook(self: &Arc<Self>) -> coop_server_runtime::provider_execution::CleanupHook {
        use coop_orchestrator::OutboxEffectType;
        let weak = Arc::downgrade(self);
        Arc::new(move |effect_type, tid, _payload| {
            let Some(shell) = weak.upgrade() else { return };
            match effect_type {
                OutboxEffectType::TerminalCleanup => {
                    if let Some(terminals) = shell.terminals.get() {
                        terminals.close_for_thread(tid);
                    }
                }
                OutboxEffectType::PreviewCleanup => {
                    if let Some(settings) = shell.settings.get() {
                        let _ = settings.preview.close_tabs(tid, None);
                    }
                }
                OutboxEffectType::AttachmentCleanup => {
                    let live = shell.live_attachment_ids();
                    if let Some(store) = shell.attachments.get() {
                        store.cleanup_deleted_thread(tid, &live);
                    } else if let Ok(store) = crate::attachments::AttachmentStore::open(&shell.home_dir) {
                        store.cleanup_deleted_thread(tid, &live);
                    }
                }
                OutboxEffectType::DelegatedTasksStop => {
                    shell.interrupt_live_subagents(tid);
                }
                _ => {}
            }
        })
    }

    fn live_attachment_ids(&self) -> std::collections::HashSet<String> {
        self.sqlite
            .read(|db| {
                let mut stmt = db.prepare(
                    "SELECT DISTINCT json_extract(a.value,'$.id')
                     FROM orchestration_v2_projection_messages m
                     JOIN orchestration_v2_projection_threads t ON t.thread_id=m.thread_id AND t.deleted_at IS NULL,
                     json_each(m.payload_json,'$.attachments') a
                     WHERE json_type(a.value,'$.id')='text'",
                )?;
                Ok(stmt
                    .query_map([], |r| r.get::<_, String>(0))?
                    .collect::<Result<std::collections::HashSet<_>, _>>()?)
            })
            .unwrap_or_default()
    }

    fn interrupt_live_subagents(&self, parent_tid: &str) {
        let Some(executor) = self.provider.get() else {
            return;
        };
        let active: Vec<(String, String)> = self
            .sqlite
            .read(|db| {
                let mut stmt = db.prepare(
                    "SELECT r.thread_id, r.run_id
                     FROM orchestration_v2_projection_subagents s
                     JOIN orchestration_v2_projection_runs r ON r.thread_id=s.child_thread_id
                     WHERE s.thread_id=?1 AND s.origin='app_owned'
                       AND r.status IN ('starting','running','waiting')",
                )?;
                Ok(stmt
                    .query_map([parent_tid], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<Vec<_>, _>>()?)
            })
            .unwrap_or_default();
        for (child, run) in active {
            executor.interrupt(&child, &run);
        }
    }

    pub async fn shutdown_provider(&self) {
        if let Some(provider) = self.provider.get() {
            provider.shutdown().await;
        }
    }

    pub(super) fn after_commit(&self, result: &CommitCommandResult) {
        if !result.committed {
            return;
        }
        self.deliver_completions(result);
        self.trigger_post_commit_title(result);
        let starting_run = result.events.iter().find(|e| {
            matches!(e.event.event_type.as_str(), "run.created" | "run.updated")
                && e.event.payload["status"] == "starting"
        });
        let Some(executor) = self.provider.get() else {
            if self.fail_unattached_start.load(Ordering::Acquire)
                && let Some(run) = starting_run
            {
                self.fail_start(
                    &run.event.base.thread_id,
                    &run.event.payload,
                    "Provider executor is not running.",
                );
            }
            return;
        };
        executor.signal_cancellations(&result.cancelled_effect_ids);
        if result
            .events
            .iter()
            .any(|row| row.event.event_type == "checkpoint.rollback-requested")
        {
            if let Err(err) = executor.submit_rollback(result) {
                tracing::warn!(%err,"checkpoint rollback remains pending");
            }
            return;
        }
        for event in &result.events {
            if event.event.event_type == "run.created" && event.event.payload["status"] == "queued"
            {
                let thread = &event.event.base.thread_id;
                if let Some(run) = event.event.payload["steerWhenReadyRunId"].as_str() {
                    self.promote_ready_steers(thread, run);
                }
                if let Some(target) = event.event.payload["restartTargetRunId"].as_str() {
                    executor.interrupt(thread, target);
                    let settled: Option<String> = self
                        .sqlite
                        .read(|db| {
                            Ok(db
                                .query_row(
                                    "SELECT status FROM orchestration_v2_projection_runs \
                                     WHERE thread_id=?1 AND run_id=?2",
                                    (thread, target),
                                    |r| r.get(0),
                                )
                                .optional()?)
                        })
                        .ok()
                        .flatten();
                    if matches!(settled.as_deref(), Some("interrupted" | "failed")) {
                        self.start_restart(thread, target);
                    }
                }
            }
            if event.event.event_type == "run.updated"
                && event.event.payload["status"] == "interrupted"
            {
                self.interrupt_live_subagents(&event.event.base.thread_id);
            }
            if event.event.event_type == "turn-item.updated"
                && event.event.payload["inputIntent"] == "promoted_queued_to_steer"
                && let Some(run) = event.event.base.run_id.as_deref()
            {
                executor.wake_steering(&event.event.base.thread_id, run);
            }
        }
        let Some(run) = starting_run else {
            return;
        };
        let thread = &run.event.base.thread_id;
        let failure = |reason: &str| self.fail_start(thread, &run.event.payload, reason);
        let root = self.sqlite.read(|db| {
            Ok(db
                .query_row(
                    "SELECT p.workspace_root,json_extract(t.payload_json,'$.worktreePath')
              FROM orchestration_v2_projection_threads t
              JOIN projection_projects p ON p.project_id=t.project_id
              WHERE t.thread_id=?1 AND t.deleted_at IS NULL AND p.deleted_at IS NULL
              AND p.archived_at IS NULL AND t.archived_at IS NULL",
                    [thread],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
                )
                .optional()?)
        });
        let Ok(Some((root, checkout))) = root else {
            failure("Provider cannot start: project is unavailable");
            return;
        };
        let root = if let Some(path) = checkout {
            if !registered_checkout(&self.home_dir, &self.sqlite, &root, &path, thread) {
                failure("Provider cannot start: unregistered checkout");
                return;
            }
            path
        } else {
            root
        };
        let mut images = Vec::new();
        if let Some(files) = result
            .events
            .iter()
            .find(|row| {
                row.event.event_type == "message.updated"
                    && row.event.payload["id"] == run.event.payload["userMessageId"]
            })
            .and_then(|row| row.event.payload["attachments"].as_array())
            .filter(|a| !a.is_empty())
        {
            let Ok(store) = crate::attachments::AttachmentStore::open(&self.home_dir) else {
                failure("Attachment storage unavailable");
                return;
            };
            for image in files {
                let Some(path) = image["id"].as_str().and_then(|id| store.locate(id)) else {
                    failure("Missing attachment");
                    return;
                };
                if !matches!(image["type"].as_str(),Some("image"|"file"))
                    || (image["type"] == "image" && !matches!(
                        path.extension().and_then(|v| v.to_str()),
                        Some("png" | "webp" | "jpg" | "jpeg" | "gif" | "avif" | "bmp" | "heic" | "heif" | "tiff")
                    ))
                    || path.metadata().ok().map(|m| m.len()) != image["sizeBytes"].as_u64()
                {
                    failure("Invalid attachment");
                    return;
                }
                images.push(path);
            }
        }
        if let Err(err) = executor.submit_with_images(result, std::path::Path::new(&root), images) {
            failure(&err.to_string());
        }
    }

    fn fail_start(&self, thread: &str, run: &Value, reason: &str) {
        let cmd = coop_orchestrator::CommandEnvelope {
            command_id: format!("start-failed:{}", random_hex(16)),
            thread_id: thread.into(),
            command: coop_contracts::OrchestrationCommand {
                command_type: "provider.start-failed".into(),
                fields: serde_json::Map::from_iter([
                    ("runId".into(), run["id"].clone()),
                    ("failure".into(), json!(reason)),
                ]),
            },
            occurred_at: format_unix_secs_rfc3339(unix_now_secs()),
            existing_receipt: None,
            max_runtime_mode_ceiling: None,
            parent_read_only: false,
        };
        match self.sink.decide_and_commit(cmd) {
            Ok(result) => self.publish_thread_commit(&result, thread.to_owned(), false),
            Err(err) => tracing::error!(%err,"failed to settle rejected provider start"),
        }
    }

    pub fn force_stop(&self, payload: &Value) -> Result<Value, GatewayError> {
        let thread = required_str(payload, "threadId")?;
        let mut command = json!({"type":"thread.stop","threadId":thread,"commandId":format!("stop:{}",random_hex(16))});
        if let Some(id) = payload.get("runId") {
            command["type"] = json!("run.interrupt");
            command["runId"] = id.clone();
            command["holdQueue"] = json!(true);
        }
        self.dispatch_command(&command)?;
        Ok(json!({"outcome":"released","sharedWithThreadIds":[]}))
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
        && dir.parent().is_some_and(|parent| same_path(parent, &scratch))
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
    let mut parents: std::collections::HashMap<&str, Vec<String>> = std::collections::HashMap::new();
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
