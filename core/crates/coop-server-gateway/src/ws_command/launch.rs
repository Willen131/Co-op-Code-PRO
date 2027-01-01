//! Thread launch (`reuseExistingThread`, Scratch folder allocation, and async/sync worktree setup).
use super::*;
use rusqlite::OptionalExtension;

fn scratch_slug(source: &str) -> String {
    let mut words = Vec::new();
    let mut current = String::new();
    for ch in source.chars() {
        if ch.is_ascii_alphanumeric() {
            current.push(ch.to_ascii_lowercase());
        } else if !current.is_empty() {
            words.push(std::mem::take(&mut current));
            if words.len() >= 5 {
                break;
            }
        }
    }
    if !current.is_empty() && words.len() < 5 {
        words.push(current);
    }
    let joined = words.join("-");
    let trimmed: String = joined.chars().take(48).collect();
    let clean = trimmed.trim_matches('-');
    if clean.is_empty() {
        String::from("thread")
    } else {
        clean.to_owned()
    }
}

impl ShellStore {
    pub(super) fn project_is_scratch(&self, project_id: &str) -> bool {
        let root: Option<String> = self
            .sqlite
            .read(|db| {
                Ok(db
                    .query_row(
                        "SELECT workspace_root FROM projection_projects \
                         WHERE project_id=?1 AND deleted_at IS NULL",
                        [project_id],
                        |r| r.get(0),
                    )
                    .optional()?)
            })
            .ok()
            .flatten();
        root.as_deref()
            .is_some_and(|r| crate::workspace_roots::is_scratch_project_root(&self.home_dir, r))
    }

    pub(super) fn allocate_scratch_folder(
        &self,
        tid: &str,
        payload: &Value,
        cmd: &mut CommandEnvelope,
    ) -> Result<Option<PathBuf>, GatewayError> {
        if cmd.command.command_type != "thread.create"
            || !payload["worktreePath"].is_null()
            || !payload["lineage"]["parentThreadId"].is_null()
            || !payload["branch"].is_null()
        {
            return Ok(None);
        }
        let Some(project_id) = payload["projectId"].as_str() else {
            return Ok(None);
        };
        if !self.project_is_scratch(project_id) {
            return Ok(None);
        }
        let replay: bool = self
            .sqlite
            .read(|db| {
                Ok(db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM orchestration_command_receipts WHERE command_id=?1)",
                    [&cmd.command_id],
                    |r| r.get(0),
                )?)
            })
            .map_err(|e| bad(e.to_string()))?;
        if replay {
            return Ok(None);
        }
        let Some(root) = crate::workspace_roots::resolve_scratch_root(&self.home_dir) else {
            return Err(bad("Scratch workspace is disabled inside a Git repository"));
        };
        std::fs::create_dir_all(&root).map_err(|e| bad(e.to_string()))?;
        let suffix = projects_transfer::scratch_suffix(tid);
        if suffix.is_empty() || !projects_transfer::owned_dir(&root) {
            return Err(bad("Invalid scratch workspace"));
        }
        let text_seed = payload["initialMessage"]["text"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| payload["title"].as_str())
            .unwrap_or("");
        let slug = scratch_slug(text_seed);
        let stamp = format_unix_secs_rfc3339(unix_now_secs());
        let date = stamp.get(..10).unwrap_or("2026-01-01");
        let id8 = &suffix[suffix.len().saturating_sub(8)..];
        let mut candidates = vec![
            format!("{date}-{slug}-{id8}"),
            format!("{date}-{slug}-{suffix}"),
        ];
        for _ in 0..8 {
            candidates.push(format!("{date}-{slug}-{suffix}-{}", random_hex(4)));
        }
        for name in candidates {
            let path = root.join(name);
            match std::fs::create_dir(&path) {
                Ok(()) => {
                    cmd.command
                        .fields
                        .insert("worktreePath".into(), json!(path));
                    return Ok(Some(path));
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(bad(err.to_string())),
            }
        }
        Err(bad("Could not allocate a unique scratch directory"))
    }
}

impl ShellStore {
    pub fn launch_thread(&self, payload: &Value) -> Result<Value, GatewayError> {
        self.launch_thread_with_trust(payload, CommandSource::Client)
    }

    pub(crate) fn launch_with_resolved_model(
        &self,
        payload: &Value,
    ) -> Result<Value, GatewayError> {
        self.launch_thread_with_trust(payload, CommandSource::ResolvedModel)
    }

    pub(crate) fn launch_thread_internal(&self, payload: &Value) -> Result<Value, GatewayError> {
        self.launch_thread_with_trust(payload, CommandSource::Internal)
    }

    pub(crate) fn launch_thread_async(
        self: &Arc<Self>,
        payload: &Value,
    ) -> Result<Value, GatewayError> {
        self.launch_async_with_trust(payload, CommandSource::Client)
    }

    pub(crate) fn launch_with_resolved_model_async(
        self: &Arc<Self>,
        payload: &Value,
    ) -> Result<Value, GatewayError> {
        self.launch_async_with_trust(payload, CommandSource::ResolvedModel)
    }

    fn launch_async_with_trust(
        self: &Arc<Self>,
        payload: &Value,
        source: CommandSource,
    ) -> Result<Value, GatewayError> {
        let mut request = payload.clone();
        if !request.is_object() {
            return Err(bad("invalid launch payload"));
        }
        check_preset_source(&request, source)?;
        self.normalize_scratch_strategy(&mut request);
        let is_worktree = request["workspaceStrategy"]["type"] == "worktree";
        let has_initial = request["initialMessage"].is_object();
        if !is_worktree || !has_initial {
            return self.launch_thread_with_trust(&request, source);
        }
        let id = request["commandId"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| random_hex(12));
        let reuse = request["reuseExistingThread"] == true;
        let thread_id = if reuse {
            required_str(&request, "threadId")?
        } else {
            request["threadId"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("thread_{id}"))
        };
        request["commandId"] = json!(id);
        request["threadId"] = json!(thread_id);
        request["type"] = json!("thread.create");
        let msg_id = request["initialMessage"]["messageId"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("msg:{id}"));
        request["initialMessage"]["messageId"] = json!(msg_id);
        queue::validate_strategy(&request)?;
        if !reuse && let Some(replay) = self.launch_replay(&id, &thread_id, &request, source)? {
            return Ok(replay);
        }
        options::validate_launch(self, &request, source)?;
        let spec = self.validate_worktree_prep(&request)?;
        let defer_strategy = json!({
            "type": "worktree",
            "baseRef": spec.base_ref,
            "branch": spec.branch,
            "startFromOrigin": spec.start_from_origin
        });
        request["initialMessage"]["dispatchMode"] =
            json!({"type": "defer_start", "workspaceStrategy": defer_strategy});
        let (result, run_id, committed) = if reuse {
            let (seq, committed) = self.reuse_existing_thread(&request, source)?;
            (seq, format!("run:msg-{id}"), committed)
        } else {
            let (seq, committed) = self.dispatch_with_trust(&request, source, true)?;
            (seq, format!("run:{id}"), committed)
        };
        if committed {
            self.spawn_worktree_preparation(thread_id.clone(), run_id, spec);
        }
        Ok(json!({
            "threadId": thread_id,
            "projection": self.thread_projection(&thread_id)?,
            "resumed": false,
            "sequence": result["sequence"]
        }))
    }

    fn normalize_scratch_strategy(&self, request: &mut Value) {
        if let Some(project_id) = request["projectId"].as_str()
            && self.project_is_scratch(project_id)
            && request["workspaceStrategy"]["type"] == "worktree"
        {
            request["workspaceStrategy"] = json!({"type": "root"});
            request["branch"] = Value::Null;
        }
    }

    fn launch_thread_with_trust(
        &self,
        payload: &Value,
        source: CommandSource,
    ) -> Result<Value, GatewayError> {
        let mut request = payload.clone();
        if !request.is_object() {
            return Err(bad("invalid launch payload"));
        }
        check_preset_source(&request, source)?;
        self.normalize_scratch_strategy(&mut request);
        let id = request["commandId"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| random_hex(12));
        let reuse = request["reuseExistingThread"] == true;
        let thread_id = if reuse {
            required_str(&request, "threadId")?
        } else {
            request["threadId"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("thread_{id}"))
        };
        request["type"] = json!("thread.create");
        request["commandId"] = json!(id);
        request["threadId"] = json!(thread_id);
        if request["initialMessage"].is_object()
            && request["initialMessage"].get("messageId").is_none()
        {
            request["initialMessage"]["messageId"] = json!(format!("msg:{id}"));
        }
        let mut checkout = None;
        if let Some(strategy) = request.get("workspaceStrategy").cloned() {
            request["branch"] = strategy["branch"].clone();
            match strategy["type"].as_str() {
                Some("root") => {}
                Some("worktree") => {
                    queue::validate_strategy(&request)?;
                    if !reuse
                        && let Some(replay) =
                            self.launch_replay(&id, &thread_id, &request, source)?
                    {
                        return Ok(replay);
                    }
                    options::validate_launch(self, &request, source)?;
                    checkout = Some(self.checkout(&mut request)?);
                }
                Some("existing_worktree") => {
                    request["worktreePath"] = json!(required_str(&strategy, "worktreePath")?);
                }
                _ => return Err(bad("unsupported launch workspaceStrategy")),
            }
        }
        let result = if reuse {
            self.reuse_existing_thread(&request, source).map(|(r, _)| r)
        } else {
            self.dispatch_with_trust(&request, source, false)
                .map(|(r, _)| r)
        };
        if let Some(created) = checkout
            && self
                .sqlite
                .read(|db| {
                    Ok(db.query_row(
                        "SELECT NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_threads \
                         WHERE CASE WHEN json_valid(payload_json) THEN json_extract(payload_json,'$.worktreePath') END=?1)",
                        [&created.path],
                        |r| r.get::<_, bool>(0),
                    )?)
                })
                .unwrap_or(false)
        {
            created.rollback();
        }
        let result = result?;
        Ok(json!({
            "threadId": thread_id,
            "projection": self.thread_projection(&thread_id)?,
            "resumed": false,
            "sequence": result["sequence"]
        }))
    }

    fn reuse_existing_thread(
        &self,
        request: &Value,
        source: CommandSource,
    ) -> Result<(Value, bool), GatewayError> {
        options::validate_launch(self, request, source)?;
        let tid = required_str(request, "threadId")?;
        let id = required_str(request, "commandId")?;
        let existing_title: String = self
            .sqlite
            .read(|db| {
                Ok(db
                    .query_row(
                        "SELECT title FROM orchestration_v2_projection_threads \
                         WHERE thread_id=?1 AND deleted_at IS NULL",
                        [&tid],
                        |r| r.get(0),
                    )
                    .optional()?)
            })
            .map_err(|e| bad(e.to_string()))?
            .ok_or_else(|| bad("thread not found"))?;
        let mut meta = json!({
            "type": "thread.metadata.update",
            "commandId": format!("reuse-meta:{id}"),
            "threadId": tid,
            "expectedEmpty": true,
            "title": request["title"].as_str().filter(|s| !s.trim().is_empty()).unwrap_or(&existing_title),
        });
        if request.get("branch").is_some() {
            meta["branch"] = request["branch"].clone();
        }
        if request.get("worktreePath").is_some() {
            meta["worktreePath"] = request["worktreePath"].clone();
        }
        let (mut last, mut committed) = self.dispatch_with_trust(&meta, source, false)?;
        if request["modelSelection"].is_object() {
            let _ = self.dispatch_with_trust(
                &json!({
                    "type": "thread.model-selection.set",
                    "commandId": format!("reuse-model:{id}"),
                    "threadId": tid,
                    "modelSelection": request["modelSelection"]
                }),
                source,
                false,
            )?;
        }
        if request["runtimeMode"].is_string() {
            let _ = self.dispatch_with_trust(
                &json!({
                    "type": "thread.runtime-mode.set",
                    "commandId": format!("reuse-mode:{id}"),
                    "threadId": tid,
                    "runtimeMode": request["runtimeMode"]
                }),
                source,
                false,
            )?;
        }
        if request["interactionMode"].is_string() {
            let _ = self.dispatch_with_trust(
                &json!({
                    "type": "thread.interaction-mode.set",
                    "commandId": format!("reuse-imode:{id}"),
                    "threadId": tid,
                    "interactionMode": request["interactionMode"]
                }),
                source,
                false,
            )?;
        }
        if let Some(Value::Object(initial)) = request.get("initialMessage") {
            let mut fields = initial.clone();
            if source != CommandSource::Client {
                copy_preset(request, &mut fields);
            }
            let mut msg = Value::Object(fields);
            msg["type"] = json!("message.dispatch");
            msg["commandId"] = json!(format!("msg-{id}"));
            msg["threadId"] = json!(tid);
            if msg.get("dispatchMode").is_none() {
                msg["dispatchMode"] = json!({"type": "start_immediately"});
            }
            let (msg_res, msg_committed) = self.dispatch_with_trust(&msg, source, false)?;
            last = msg_res;
            committed = msg_committed;
        }
        Ok((last, committed))
    }
}
