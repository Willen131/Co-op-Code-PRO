//! Admit new provider turns and stop only the requested active run.
//! The executable is supplied by the host and the project root comes from SQLite.

use super::*;
use coop_server_runtime::{CommitCommandResult, ProviderExecution};
use rusqlite::OptionalExtension;

#[path = "ws_provider/attachments.rs"]
mod attachments;
#[path = "ws_provider/cancellation.rs"]
mod cancellation;
#[path = "ws_provider/checkout.rs"]
mod checkout;
pub(crate) use checkout::registered_checkout;

#[cfg(test)]
#[path = "ws_provider_tests.rs"]
mod tests;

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
            .unwrap_or_else(|| {
                crate::ws_rpc_settings::SettingsStore::open(&self.home_dir).snapshot()
            });
        let secrets =
            coop_server_runtime::ServerSecretStore::new(self.home_dir.join("userdata/secrets"))
                .ok();
        let (_, meta) = coop_server_runtime::provider_execution::programs::discover_with_meta(
            &settings,
            secrets.as_ref(),
            Some(&self.home_dir),
        );
        self.start_configured_with_meta(codex, claude, codex_home, router, programs, meta)
    }

    pub fn start_configured_with_meta(
        self: &Arc<Self>,
        codex: Option<PathBuf>,
        claude: Option<PathBuf>,
        codex_home: Option<PathBuf>,
        router: Option<&Arc<coop_mcp::McpServerRouter>>,
        programs: coop_server_runtime::provider_execution::programs::Programs,
        meta: std::collections::HashMap<
            String,
            coop_server_runtime::provider_execution::programs::ProgramMeta,
        >,
    ) -> Result<(), GatewayError> {
        let executor = ProviderExecution::start_configured_with_meta(
            self.worker_sink(),
            codex,
            claude,
            self.claude_tasks.clone(),
            codex_home,
            programs,
            meta,
        )
        .map_err(internal)?;
        self.install_provider(executor, router)
    }

    pub fn start_discovered_providers(
        self: &Arc<Self>,
        settings: &Value,
        secrets: &coop_server_runtime::ServerSecretStore,
        router: Option<&Arc<coop_mcp::McpServerRouter>>,
    ) -> Result<(), GatewayError> {
        let managed = crate::provider_hydration::managed_codex_runtimes(&self.home_dir, settings);
        let executor = ProviderExecution::start_discovered(
            self.worker_sink(),
            self.claude_tasks.clone(),
            settings,
            secrets,
            &self.home_dir,
            &managed,
        )
        .map_err(internal)?;
        self.install_provider(executor, router)
    }

    fn install_provider(
        self: &Arc<Self>,
        executor: ProviderExecution,
        router: Option<&Arc<coop_mcp::McpServerRouter>>,
    ) -> Result<(), GatewayError> {
        let home = self.home_dir.clone();
        let mut executor = executor
            .with_cleanup_hook(self.cleanup_hook())
            .with_steering_attachments(move |files| attachments::resolve(&home, files));
        if let Some(router) = router {
            executor = executor.with_mcp(router);
        }
        let _ = self
            .checkout_host
            .set((Arc::downgrade(self), tokio::runtime::Handle::current()));
        self.provider
            .set(executor)
            .map_err(|_| internal("provider already started"))?;
        if self.settings.get().is_some() {
            self.start_limit_recovery();
        }
        Ok(())
    }

    pub(crate) fn refresh_providers_from_settings(&self, fallback: &Value) {
        let Some(executor) = self.executor() else {
            return;
        };
        let _refresh = executor.settings_refresh_guard();
        let latest = self.settings.get().map(|store| store.snapshot());
        self.publish_provider_settings(latest.as_ref().unwrap_or(fallback));
    }

    pub(crate) fn publish_provider_settings(&self, settings: &Value) {
        let Some(executor) = self.executor() else {
            return;
        };
        let secrets =
            coop_server_runtime::ServerSecretStore::new(self.home_dir.join("userdata/secrets"))
                .ok();
        let managed = crate::provider_hydration::managed_codex_runtimes(&self.home_dir, settings);
        executor.refresh_with_profiles(settings, secrets.as_ref(), Some(&self.home_dir), &managed);
        self.wake_limit_recovery();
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
                    let Some(live) = shell.live_attachment_ids() else {
                        return;
                    };
                    if let Some(store) = shell.attachments.get() {
                        store.cleanup_deleted_thread_verified(tid, &live);
                    } else if let Ok(store) =
                        crate::attachments::AttachmentStore::open(&shell.home_dir)
                    {
                        store.cleanup_deleted_thread_verified(tid, &live);
                    }
                }
                _ => {}
            }
        })
    }

    pub(super) fn live_attachment_ids(&self) -> Option<std::collections::HashSet<String>> {
        self.sqlite
            .read(|db| {
                let mut stmt = db.prepare(
                    "SELECT json_extract(a.value,'$.id')
                     FROM orchestration_v2_projection_messages m
                     JOIN orchestration_v2_projection_threads t ON t.thread_id=m.thread_id AND t.deleted_at IS NULL,
                     json_each(m.payload_json,'$.attachments') a
                     WHERE json_type(a.value,'$.id')='text'
                     UNION ALL
                     SELECT json_extract(a.value,'$.id')
                     FROM orchestration_v2_projection_threads t
                     CROSS JOIN orchestration_v2_projection_turn_items i ON i.thread_id=t.thread_id,
                     json_each(i.payload_json,'$.questionAnswer.attachmentsByQuestionId') q,
                     json_each(q.value) a
                     WHERE t.deleted_at IS NULL AND i.type='user_input_request' AND q.type='array'
                       AND json_type(a.value,'$.id')='text'",
                )?;
                Ok(stmt
                    .query_map([], |r| r.get::<_, String>(0))?
                    .collect::<Result<std::collections::HashSet<_>, _>>()?)
            })
            .ok()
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
        self.direct.observe(result);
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
        // A former delegate may already be running an unrelated turn. Only the
        // stop transaction can bind the child runs that belong to this stop.
        for (thread, run) in &result.interrupted_runs {
            executor.interrupt(thread, run);
        }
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
        if let Some(path) = checkout {
            self.check_start_checkout(result, run, root, path);
            return;
        }
        self.submit_start(result, run, &root);
    }

    fn submit_start(
        &self,
        result: &CommitCommandResult,
        run: &coop_server_runtime::event_sink::SequencedEvent,
        root: &str,
    ) {
        let Some(executor) = self.provider.get() else {
            return;
        };
        let thread = &run.event.base.thread_id;
        let failure = |reason: &str| self.fail_start(thread, &run.event.payload, reason);
        let files = result
            .events
            .iter()
            .find(|row| {
                row.event.event_type == "message.updated"
                    && row.event.payload["id"] == run.event.payload["userMessageId"]
            })
            .and_then(|row| row.event.payload["attachments"].as_array())
            .map_or(&[][..], Vec::as_slice);
        let images = match attachments::resolve(&self.home_dir, files) {
            Ok(paths) => paths,
            Err(reason) => return failure(reason),
        };
        if let Err(err) = executor.submit_with_images(result, std::path::Path::new(root), images) {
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
            Ok(result) => {
                self.publish_thread_commit(&result, thread.to_owned(), false);
                self.deliver_completions(&result);
            }
            Err(err) => tracing::error!(%err,"failed to settle rejected provider start"),
        }
    }

    pub fn force_stop(&self, payload: &Value) -> Result<Value, GatewayError> {
        let thread = required_str(payload, "threadId")?;
        let mut command = json!({"type":"thread.stop","threadId":thread,"commandId":format!("stop:{}",random_hex(16))});
        if let Some(limit) = payload.get("maxRuntimeModeCeiling") {
            command["maxRuntimeModeCeiling"] = limit.clone();
        }
        if let Some(id) = payload.get("runId") {
            command["type"] = json!("run.interrupt");
            command["runId"] = id.clone();
            command["holdQueue"] = json!(true);
        }
        self.dispatch_command(&command)?;
        Ok(json!({"outcome":"released","sharedWithThreadIds":[]}))
    }
}
