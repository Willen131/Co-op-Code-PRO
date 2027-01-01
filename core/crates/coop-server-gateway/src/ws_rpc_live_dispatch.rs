//! Route live asynchronous WebSocket requests to environment services.
//! Session authorization precedes service dispatch.
use super::*;

#[cfg(test)]
#[path = "provider_refresh_tests.rs"]
mod provider_refresh_tests;

// A catalog key is normally an absolute path, and free text can quote local paths.
// Project only safe metadata so new catalog fields stay private by default.
fn mobile_skill_catalog(catalog: Value) -> Value {
    let safe_text =
        |text: &str| !text.contains(['/', '\\', ':']) && !text.chars().any(char::is_control);
    let skills: Vec<_> = catalog["skills"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(index, row)| {
            let name = row["name"].as_str().filter(|s| safe_text(s))?;
            let id = format!("mobile-skill-{index}");
            let mut item = json!({
                "key":id, "path":id, "name":name,
                "scope":row["scope"].as_str().filter(|s| safe_text(s)).unwrap_or("user"),
                "enabled":row["enabled"] == true,
                "updatedAtMs":row["updatedAtMs"].as_u64(),
                "manageable":false, "canToggle":false, "canTrash":false,
                "canReveal":false, "disabledReason":"read_only",
            });
            for key in ["displayName", "description", "shortDescription"] {
                if let Some(text) = row[key].as_str().filter(|s| safe_text(s)) {
                    item[key] = text.into();
                }
            }
            if let Some(count) = row["usageCount"].as_u64() {
                item["usageCount"] = count.into();
            }
            if let Some(date) = row["lastUsedAt"].as_str().filter(|s| {
                s.bytes()
                    .all(|c| c.is_ascii_digit() || b"-:.TZ+".contains(&c))
            }) {
                item["lastUsedAt"] = date.into();
            }
            Some(item)
        })
        .collect();
    json!({"skills": skills})
}

#[test]
fn mobile_skill_catalog_hides_paths_and_host_actions() {
    let result = mobile_skill_catalog(json!({"skills":[
        {
            "name":"review", "displayName":"Review", "scope":"user",
            "key":"/home/secret/skills/review", "path":"C:\\secret\\review\\SKILL.md",
            "description":"See /home/secret", "shortDescription":"Read C:\\secret",
            "enabled":true, "manageable":true, "canReveal":true, "canTrash":true,
            "canToggle":true, "disabledReason":"secret", "skillDirPath":"secret",
            "usageCount":3, "lastUsedAt":"2026-12-29T12:00:00Z"
        },
        {"name":"C:\\secret\\other"},
        {"name":"review", "scope":"/home/secret", "lastUsedAt":"C:\\secret"}
    ]}));
    assert_eq!(result["skills"].as_array().map(Vec::len), Some(2));
    assert!(!result.to_string().contains("secret"));
    let row = &result["skills"][0];
    assert_ne!(row["key"], result["skills"][1]["key"]);
    assert_eq!(row["path"], row["key"]);
    assert_eq!(row["enabled"], true);
    assert_eq!(row["displayName"], "Review");
    assert_eq!(row["usageCount"], 3);
    assert_eq!(row["lastUsedAt"], "2026-12-29T12:00:00Z");
    for field in ["manageable", "canReveal", "canTrash", "canToggle"] {
        assert_eq!(row[field], false);
    }
}

impl LiveWsRpcDispatcher {
    pub(super) async fn dispatch_live(
        &self,
        method: &str,
        payload: Value,
        session: &AuthenticatedSession,
    ) -> Result<WsRpcOutcome, GatewayError> {
        crate::rpc_permissions::authorize(method, &payload, session)?;
        if method.starts_with("mcpApps.") {
            return crate::mcp_apps::dispatch(method, &payload, &self.shell, session).await;
        }
        if method == "shell.openInEditor" {
            if session.is_mobile_access
                || session.is_mcp_client
                || !session.has_scope("orchestration:operate")
            {
                return Err(GatewayError::Forbidden {
                    reason: "editor launch requires a trusted client".into(),
                });
            }
            return crate::editor::launch(&payload)
                .await
                .map(|_| WsRpcOutcome::UnaryVoid);
        }
        if crate::forge_access::supports(method) {
            return self
                .forge_access
                .dispatch(method, &payload, session, &self.shell, &self.settings)
                .await;
        }
        if method == "server.listTextGeneratorModels" {
            return self
                .models
                .list(&payload, &self.settings, &self.config.home_dir, session)
                .await
                .map(WsRpcOutcome::Unary);
        }
        if crate::preview::supports(method) {
            let outcome = crate::preview::dispatch(
                &self.settings,
                &self.sqlite,
                method,
                &payload,
                session,
            )
            .await?;
            if method == "device.configure" {
                let _ = self.config_tx.send(json!({
                    "version": 1,
                    "type": "settingsUpdated",
                    "payload": { "settings": self.settings.snapshot() }
                }));
            }
            return Ok(outcome);
        }
        if crate::provider_rpc::handles(method) {
            return self
                .providers
                .dispatch(method, &payload, session, &self.shell)
                .await;
        }
        if crate::usage_rpc::supports(method) {
            return self
                .usage
                .dispatch(method, payload, session, &self.shell, &self.settings)
                .await;
        }
        if crate::client_activity::supports(method) {
            return self
                .activity
                .dispatch(
                    method,
                    payload,
                    session,
                    &self.shell,
                    &self.settings,
                    &self.config.environment_id,
                )
                .await;
        }
        if matches!(
            method,
            "agentSessions.import"
                | "projects.createFromThread"
                | "assets.persistChatAttachments"
                | "server.deleteThreadWithScratchFolder"
        ) {
            if session.is_mcp_client
                || !session.has_scope("orchestration:operate")
                || (session.is_mobile_access && method != "assets.persistChatAttachments")
            {
                return Err(GatewayError::Forbidden {
                    reason: "This operation requires a trusted local client.".into(),
                });
            }
            let shell = self.shell.clone();
            let terminals = self.terminals.clone();
            let method = method.to_owned();
            return tokio::task::spawn_blocking(move || match method.as_str() {
                "projects.createFromThread" => shell.promote_scratch(&payload),
                "agentSessions.import" => crate::agent_sessions::import(&shell, &payload),
                "assets.persistChatAttachments" => shell.persist_images(&payload),
                "server.deleteThreadWithScratchFolder" => {
                    shell.delete_with_scratch(&payload, &terminals)
                }
                _ => Err(GatewayError::UnknownMethod { method }),
            })
            .await
            .map_err(|e| GatewayError::Internal {
                reason: e.to_string(),
            })?
            .map(WsRpcOutcome::Unary);
        }
        if crate::peer_rpc::supports(method) {
            return crate::peer_rpc::dispatch(
                method,
                payload,
                session,
                &self.shell,
                &self.settings,
                &self.config.environment_id,
            )
            .await;
        }
        if crate::forge_rpc::supports(method) {
            return crate::forge_rpc::dispatch(
                method,
                payload,
                session,
                self.shell.clone(),
                &self.forge_refresh,
            )
            .await;
        }
        if method == "orchestration.stopWorkflow" {
            return crate::mcp_tools::stop_workflow(&self.shell, &payload)
                .await
                .map(WsRpcOutcome::Unary);
        }
        if method == "secrets.answerRequest" {
            if !session.has_scope("orchestration:operate") || session.is_mcp_client {
                return Err(GatewayError::Forbidden {
                    reason: "Secret answer requires orchestration:operate".into(),
                });
            }
            self.shell
                .secret_requests
                .answer(&self.shell, payload)
                .await?;
            return Ok(WsRpcOutcome::Unary(Value::Null));
        }
        if matches!(
            method,
            "orchestration.searchThread" | "orchestration.searchThreadStream"
        ) {
            return crate::thread_search::dispatch(method, payload, self.sqlite.clone()).await;
        }
        if matches!(
            method,
            "orchestration.getThreadFamily"
                | "orchestration.getWorktreeThreadIds"
                | "orchestration.getOlderSettledThreads"
                | "orchestration.getNativeChildWork"
        ) {
            let db = self.sqlite.clone();
            let method = method.to_owned();
            return tokio::task::spawn_blocking(move || {
                crate::thread_queries::dispatch(&method, &payload, &db)
            })
            .await
            .map_err(|e| GatewayError::Internal {
                reason: e.to_string(),
            })?
            .map(WsRpcOutcome::Unary);
        }
        if method.starts_with("projectMemories.")
            || matches!(
                method,
                "orchestration.getTurnDiff" | "orchestration.getFullThreadDiff"
            )
        {
            if session.is_mobile_access {
                return Err(GatewayError::Forbidden {
                    reason: "shared workspace required".into(),
                });
            }
            if method == "projectMemories.extractFromThread" {
                return crate::project_memories::extract(
                    &payload,
                    self.sqlite.clone(),
                    &self.settings,
                    &self.config.home_dir,
                )
                .await
                .map(WsRpcOutcome::Unary);
            }
            let db = Arc::clone(&self.sqlite);
            let home = self.config.home_dir.clone();
            let method = method.to_owned();
            return tokio::task::spawn_blocking(move || {
                if method.starts_with("projectMemories.") {
                    crate::project_memories::dispatch(&method, &payload, &home, &db)
                } else {
                    crate::checkpoint_diff::dispatch(&method, &payload, &db)
                }
            })
            .await
            .map_err(|e| GatewayError::Internal {
                reason: e.to_string(),
            })?
            .map(WsRpcOutcome::Unary);
        }
        if method == "server.getHostResources" {
            return tokio::task::spawn_blocking(|| {
                WsRpcOutcome::Unary(json!(coop_sys_telemetry::host_resources()))
            })
            .await
            .map_err(|e| GatewayError::Internal {
                reason: e.to_string(),
            });
        }
        if matches!(
            method,
            "server.listCaches"
                | "server.clearCache"
                | "server.runStorageCleanup"
                | "server.getStorageCleanupReport"
                | "server.getDatabaseStorage"
                | "server.reclaimDatabaseSpace"
        ) {
            if session.is_mobile_access {
                return Err(GatewayError::Forbidden {
                    reason: "host storage unavailable to mobile sessions".into(),
                });
            }
            let storage = Arc::clone(&self.storage);
            let method = method.to_owned();
            return tokio::task::spawn_blocking(move || storage.dispatch(&method, &payload))
                .await
                .map_err(|e| GatewayError::Internal {
                    reason: e.to_string(),
                })?;
        }
        if method.starts_with("scheduledTasks.") {
            return self.scheduled.dispatch(method, payload, session).await;
        }
        if crate::vcs_rpc::Jobs::supports(method) {
            return self
                .jobs
                .dispatch(method, &payload, session, &self.sqlite, &self.shell)
                .await;
        }
        if crate::vcs_rpc::supports(method) {
            return crate::vcs_rpc::dispatch(
                method,
                payload,
                session,
                self.sqlite.clone(),
                &self.config.home_dir,
                &self.settings,
            )
            .await;
        }
        if matches!(
            method,
            "filesystem.browse"
                | "filesystem.getMetadata"
                | "projects.listEntries"
                | "projects.searchEntries"
                | "projects.listIgnoredFiles"
                | "projects.searchContents"
                | "projects.readFile"
                | "projects.writeFile"
        ) {
            let db = Arc::clone(&self.sqlite);
            let cwd = self.config.cwd.clone();
            let method = method.to_owned();
            let session = session.clone();
            return tokio::task::spawn_blocking(move || {
                crate::workspace_files::dispatch_session(&method, &payload, &cwd, &db, &session)
            })
            .await
            .map_err(|e| GatewayError::Internal {
                reason: e.to_string(),
            })?
            .map(WsRpcOutcome::Unary);
        }
        if method == "agentSessions.scan" {
            if session.is_mobile_access || session.is_mcp_client {
                return Err(GatewayError::Forbidden {
                    reason: "local session scan requires a trusted local client".into(),
                });
            }
            let home = self.config.home_dir.clone();
            return tokio::task::spawn_blocking(move || {
                crate::agent_sessions::scan(&payload, &home)
            })
            .await
            .map_err(|e| GatewayError::Internal {
                reason: e.to_string(),
            })?
            .map(WsRpcOutcome::Unary);
        }
        if method == "provider.skills.list" {
            let home = self.config.home_dir.clone();
            let mobile = session.is_mobile_access;
            let db = Arc::clone(&self.sqlite);
            return tokio::task::spawn_blocking(move || {
                let catalog = crate::provider_skills::list_with_usage(&home, &payload, &db);
                if mobile {
                    catalog
                        .map(mobile_skill_catalog)
                        .map_err(|_| GatewayError::RpcFailure {
                            error: json!({
                                "_tag":"ProviderSkillsError",
                                "reason":"read_failed",
                                "message":"Skill catalog unavailable",
                            }),
                        })
                } else {
                    catalog
                }
            })
            .await
            .map_err(|_| GatewayError::Internal {
                reason: "Skill service unavailable".into(),
            })?
            .map(WsRpcOutcome::Unary);
        }
        if method == "projects.mutate" {
            return self
                .projects
                .execute(payload, session)
                .await
                .map(WsRpcOutcome::Unary);
        }
        if matches!(
            method,
            "attachments.createUploadUrl" | "attachments.delete" | "assets.createUrl"
        ) {
            // authorize above checks orchestration:read for asset URLs,
            // orchestration:operate for mutations, and rejects MCP clients.
            let store = self
                .attachments()
                .ok_or_else(|| GatewayError::ServiceUnavailable {
                    reason: "attachment storage unavailable".into(),
                })?;
            return match method {
                "attachments.createUploadUrl" => store
                    .mint_upload(&payload, Some(session))
                    .map(WsRpcOutcome::Unary),
                "attachments.delete" => store.delete(&payload).map(|_| WsRpcOutcome::UnaryVoid),
                _ => crate::attachments::create_asset_url(
                    &store,
                    &self.sqlite,
                    self.mobile_files.as_ref(),
                    session,
                    &payload,
                )
                .await
                .map(WsRpcOutcome::Unary),
            };
        }
        if matches!(method, "orchestration.dispatchCommand" | "orchestration.launchThread") {
            let launch = method == "orchestration.launchThread";
            if launch || payload["type"] == "thread.create" {
                self.jobs.check_project(&payload)?;
            }
            let shell = self.shell.clone();
            return tokio::task::spawn_blocking(move || {
                if launch {
                    return shell.launch_thread_async(&payload);
                }
                shell.dispatch_command(&payload)
            })
            .await
            .map_err(|err| GatewayError::Internal {
                reason: err.to_string(),
            })?
            .map(WsRpcOutcome::Unary);
        }
        let ctx = self.sync_context();
        let method_owned = method.to_owned();
        tokio::task::spawn_blocking(move || ctx.dispatch_sync(&method_owned, &payload))
            .await
            .map_err(|err| GatewayError::Internal {
                reason: err.to_string(),
            })?
    }
}

pub(super) struct SyncContext {
    pub(super) config: LiveWsRpcConfig,
    pub(super) usage: Arc<crate::usage_rpc::UsageRpc>,
    pub(super) settings: Arc<SettingsStore>,
    pub(super) shell: Arc<ShellStore>,
    pub(super) sqlite: Arc<SqliteKernel>,
    pub(super) terminals: Arc<TerminalRpcHandler>,
    pub(super) config_tx: broadcast::Sender<Value>,
}

impl SyncContext {
    pub(super) fn dispatch_sync(
        &self,
        method: &str,
        payload: &Value,
    ) -> Result<WsRpcOutcome, GatewayError> {
        if !is_known_ws_method(method) {
            return Err(GatewayError::UnknownMethod {
                method: method.to_owned(),
            });
        }
        match method {
            "server.probe" => Ok(WsRpcOutcome::Unary(json!({}))),
            "subscribeServerConfig" => Ok(handle_subscribe_server_config_parts(
                &self.config,
                &self.settings,
                &self.config_tx,
                self.shell.event_sink().subscribe_provider_catalog(),
                payload,
            )),
            "subscribeServerLifecycle" => Ok(handle_subscribe_lifecycle_parts(&self.config)),
            "server.updateSettings" => {
                // Settings mutation also writes credential slots. Serialize the whole
                // change through publication so a slow refresh cannot restore old access.
                let _refresh = self.shell.executor().map(|e| e.settings_refresh_guard());
                let updated = self.settings.apply_request(payload)?;
                self.usage.settings_changed();
                self.shell.publish_provider_settings(&updated);
                let _ = self.config_tx.send(json!({
                    "version": 1,
                    "type": "settingsUpdated",
                    "payload": { "settings": updated },
                }));
                Ok(WsRpcOutcome::Unary(updated))
            }
            "server.refreshProviders" => {
                let snap = {
                    let _refresh = self.shell.executor().map(|e| e.settings_refresh_guard());
                    let snap = self.settings.snapshot();
                    self.shell.publish_provider_settings(&snap);
                    snap
                };
                let providers =
                    if payload.get("omitProviders").and_then(Value::as_bool) == Some(true) {
                        Vec::new()
                    } else {
                        crate::provider_hydration::refresh_snapshot(&self.config.home_dir, &snap, payload)
                    };
                Ok(WsRpcOutcome::Unary(json!({ "providers": providers })))
            }
            "server.upsertKeybinding" => {
                let kb = upsert_keybinding_file(&self.config.home_dir, payload)?;
                let out = json!({ "keybindings": kb.keybindings, "issues": kb.issues });
                let _ = self.config_tx.send(json!({
                    "version": 1,
                    "type": "keybindingsUpdated",
                    "payload": { "keybindings": out["keybindings"], "issues": out["issues"] },
                }));
                Ok(WsRpcOutcome::Unary(out))
            }
            "server.removeKeybinding" => {
                let kb = remove_keybinding_file(&self.config.home_dir, payload)?;
                let out = json!({ "keybindings": kb.keybindings, "issues": kb.issues });
                let _ = self.config_tx.send(json!({
                    "version": 1,
                    "type": "keybindingsUpdated",
                    "payload": { "keybindings": out["keybindings"], "issues": out["issues"] },
                }));
                Ok(WsRpcOutcome::Unary(out))
            }
            "orchestration.subscribeShell" => {
                handle_subscribe_shell_parts(&self.shell, &self.sqlite, payload)
            }
            "orchestration.getArchivedShellSnapshot" => {
                self.shell.archived_shell_snapshot().map(WsRpcOutcome::Unary)
            }
            "orchestration.subscribeThread" => {
                handle_subscribe_thread_parts(&self.shell, &self.sqlite, payload)
            }
            "orchestration.getThreadProjection" => {
                let tid = payload.get("threadId").and_then(Value::as_str).unwrap_or("");
                self.shell.thread_projection(tid).map(WsRpcOutcome::Unary)
            }
            "orchestration.getThreadTitles" => {
                let ids = extract_string_array(payload, "threadIds");
                self.shell.thread_titles(&ids).map(WsRpcOutcome::Unary)
            }
            "orchestration.getThreadLinkMetadata" => {
                let ids = extract_string_array(payload, "threadIds");
                self.shell.thread_link_metadata(&ids).map(WsRpcOutcome::Unary)
            }
            "orchestration.getTurnItem" => {
                let tid = payload.get("threadId").and_then(Value::as_str).unwrap_or("");
                let iid = payload.get("itemId").and_then(Value::as_str).unwrap_or("");
                self.shell.turn_item(tid, iid).map(WsRpcOutcome::Unary)
            }
            "orchestration.searchThreads" => {
                self.shell.search_threads(payload).map(WsRpcOutcome::Unary)
            }
            "orchestration.forceStopThread" => {
                self.shell.force_stop(payload).map(WsRpcOutcome::Unary)
            }
            "projects.createNew" => {
                let name = payload.get("name").and_then(Value::as_str).unwrap_or("");
                self.shell.create_new_project(name).map(WsRpcOutcome::Unary)
            }
            "projects.ensureScratch" => {
                self.shell.ensure_scratch_project().map(WsRpcOutcome::Unary)
            }
            "terminal.open"
            | "terminal.attach"
            | "terminal.observe"
            | "terminal.write"
            | "terminal.resize"
            | "terminal.close"
            | "subscribeTerminalMetadata" => self.terminals.handle(method, payload),
            _ => unavailable(method),
        }
    }
}
