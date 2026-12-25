use super::*;
use coop_mcp::registry::sha256_hex;

#[path = "briefing.rs"]
#[cfg(test)]
pub(crate) mod briefing;
#[path = "briefing.rs"]
#[cfg(not(test))]
mod briefing;
#[path = "worktree.rs"]
mod worktree;

pub(super) fn register(install: &impl Fn(&str, Value, &[&str])) {
    let id = json!({"type":"string","minLength":1});
    let str_list = json!({"type":"array","items":id,"maxItems":32});
    install(
        "delegate_task",
        json!({"task":id,"title":id,"clientRequestId":id,"presetId":id,
            "skills":str_list,"attachmentIds":str_list,"focusFiles":str_list,"allowedPaths":str_list,
            "isolation":{"enum":["shared","worktree"]},"syncDirtyWorktree":{"type":"boolean"},
            "mode":{"enum":["async","wait"]},"timeoutMs":{"type":"integer","minimum":1,"maximum":45000},"approvalDelegation":{"enum":["user","parent"]},
            "runtimeMode":{"enum":["inherit","approval-required","auto-accept-edits","auto","full-access"]},
            "interactionMode":{"enum":["inherit","default","plan"]},
            "target":{"type":"object","additionalProperties":false,"properties":{
                "driverKind":id,"providerInstanceId":id,"model":id,
                "options":{"type":"object","additionalProperties":false,"properties":{
                    "reasoningEffort":{"enum":["none","minimal","low","medium","high","xhigh"]},
                    "effort":{"enum":["low","medium","high","xhigh","max"]},
                    "thinking":{"type":"boolean"},"alwaysThinkingEnabled":{"type":"boolean"},
                    "fastMode":{"type":"boolean"},"ultracode":{"type":"boolean"}
                }}
            }}
        }),
        &["task"],
    );
    install(
        "coop_child_approval",
        json!({"action":{"enum":["list","approve","decline","escalate"]},
        "threadId":id,"requestId":id,"reason":id}),
        &["action"],
    );
    install(
        "coop_pending_request",
        json!({"action":{"enum":["list","read","respond"]},"environmentId":id,
        "threadId":id,"requestId":id,"answers":{"type":"object"}}),
        &["action"],
    );
}

pub(super) async fn call(
    services: &Services,
    shell: &ShellStore,
    scope: &McpInvocationScope,
    name: &str,
    args: &Value,
) -> ResultValue {
    if name == "coop_pending_request" {
        let tid = match args.get("threadId") {
            Some(_) => required(args, "threadId")?,
            None => &scope.thread.as_ref().ok_or_else(denied)?.thread_id,
        };
        if args["action"] == "respond" {
            services.require_writes_thread(scope, tid).await?;
        }
        return pending(shell, tid, args);
    }
    let caller = scope.thread.as_ref().ok_or_else(denied)?;
    let parent = services.require_live_caller_thread(scope).await?;
    if parent["interactionMode"] != "default" || caller.read_only {
        return Err(denied());
    }
    if name == "coop_child_approval" {
        if caller.subagent || parent["runtimeMode"] != "full-access" {
            return Err(denied());
        }
        if args["action"] == "list" {
            return list_approvals(shell, &caller.thread_id, args);
        }
        services
            .require_writes_thread(scope, required(args, "threadId")?)
            .await?;
        return shell
            .dispatch_parent_review(&caller.thread_id, args)
            .map_err(|_| invalid("Child approval is unavailable or requires user review."));
    }
    let run = live_run(shell, caller)?;
    if args
        .get("mode")
        .is_some_and(|v| v != "async" && v != "wait")
        || args
            .get("isolation")
            .is_some_and(|v| v != "shared" && v != "worktree")
        || args
            .get("syncDirtyWorktree")
            .is_some_and(|v| !v.is_boolean())
    {
        return Err(invalid("Invalid delegation mode or workspace options."));
    }
    let settings = crate::ws_rpc_settings::SettingsStore::open(shell.home_dir()).snapshot();
    let preset = if let Some(preset_id) = args["presetId"].as_str() {
        Some(briefing::resolve_preset(shell.home_dir(), preset_id)?)
    } else {
        None
    };
    let mut selection = preset
        .as_ref()
        .and_then(|p| p.model_selection.clone())
        .unwrap_or_else(|| run["modelSelection"].clone());
    let target = &args["target"];
    if let Some(instance) = target
        .get("providerInstanceId")
        .or_else(|| target.get("driverKind"))
    {
        let inst_str = instance.as_str().ok_or_else(|| invalid("Invalid target instance."))?;
        let resolved_driver = crate::workspace_roots::resolve_driver_kind(&settings, inst_str);
        if target
            .get("driverKind")
            .and_then(Value::as_str)
            .is_some_and(|dk| dk != resolved_driver)
        {
            return Err(invalid("Provider and driver must match."));
        }
        if selection["instanceId"] != *instance {
            required(target, "model")?;
            selection = json!({"instanceId":instance,"options":[]});
        }
    }
    if let Some(model) = target.get("model") {
        selection["model"] = model.clone();
    }
    let selected_driver = crate::workspace_roots::resolve_driver_kind(
        &settings,
        selection["instanceId"].as_str().unwrap_or("codex"),
    );
    if let Some(options) = target.get("options") {
        let options = options.as_object().ok_or_else(denied)?;
        let invalid_opt = options.keys().any(|k| match k.as_str() {
            "reasoningEffort" => !matches!(selected_driver.as_str(), "codex" | "grok"),
            "effort" | "thinking" | "alwaysThinkingEnabled" | "fastMode" | "ultracode" => {
                selected_driver != "claudeAgent"
            }
            _ => true,
        });
        if invalid_opt {
            return Err(invalid("Invalid provider options."));
        }
        selection["options"] = Value::Array(
            options
                .iter()
                .map(|(id, value)| json!({"id":id,"value":value}))
                .collect(),
        );
    }
    let string_vec = |key: &str| -> Vec<String> {
        args[key]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .unwrap_or_default()
    };
    let focus_files = string_vec("focusFiles");
    let allowed_paths = string_vec("allowedPaths");
    let attachment_ids = briefing::authorize_parent_attachments(
        shell,
        &caller.thread_id,
        &string_vec("attachmentIds"),
    )?;
    let workspace_root: Option<String> = shell
        .sqlite()
        .read(|db| {
            Ok(db.query_row(
                "SELECT COALESCE(json_extract(t.payload_json,'$.worktreePath'), p.workspace_root) \
                 FROM orchestration_v2_projection_threads t \
                 JOIN projection_projects p ON p.project_id = t.project_id \
                 WHERE t.thread_id = ?1 AND t.deleted_at IS NULL",
                [&caller.thread_id],
                |r| r.get(0),
            )?)
        })
        .ok();
    let briefing_text = if let Some(root) = workspace_root.as_deref() {
        briefing::build_briefing_pack(std::path::Path::new(root), &focus_files, &allowed_paths)?
    } else {
        None
    };
    let mut task_text = required(args, "task")?.to_owned();
    if let Some(inst) = preset.as_ref().and_then(|p| p.instructions.as_deref()) {
        task_text = format!("{inst}\n\n{task_text}");
    }
    if let Some(pack) = briefing_text {
        task_text = format!("{pack}\n\n{task_text}");
    }
    let mut merged_skills = preset.as_ref().map(|p| p.skills.clone()).unwrap_or_default();
    for s in string_vec("skills") {
        if !merged_skills.contains(&s) {
            merged_skills.push(s);
        }
    }
    if !merged_skills.is_empty() {
        task_text = format!("[Skills: {}]\n\n{task_text}", merged_skills.join(", "));
    }
    if !attachment_ids.is_empty() {
        task_text = format!(
            "[Authorized parent attachments: {}]\n\n{task_text}",
            attachment_ids.join(", ")
        );
    }
    let source = if args.get("clientRequestId").is_some() {
        sha256_hex(
            &json!([
                scope.session_key(),
                caller.thread_id,
                run["id"],
                required(args, "clientRequestId")?,
                args
            ])
            .to_string(),
        )
    } else {
        random_hex(16)
    };
    let command_id = format!("delegation-{source}");
    let id = format!("node:delegated-task:{command_id}");
    let waiting = args["mode"] == "wait";
    let mut cmd = json!({"type":"delegated_task.request","commandId":command_id,"task":task_text,
        "createdBy":"agent","creationSource":"mcp","parentThreadId":caller.thread_id,
        "parentNodeId":run["rootNodeId"],"parentRunId":run["id"],"modelSelection":selection,"completionWake":if waiting{"settled_only"}else{"always"}});
    if let Some(budget) = preset.as_ref().and_then(|p| p.budget.as_ref()) {
        cmd["presetBudget"] = budget.clone();
    }
    for k in ["runtimeMode", "interactionMode"] {
        cmd[k] = args
            .get(k)
            .filter(|v| *v != "inherit")
            .unwrap_or(&parent[k])
            .clone();
    }
    for k in ["title", "approvalDelegation"] {
        if let Some(v) = args.get(k) {
            cmd[k] = v.clone();
        }
    }
    if args["isolation"] == "worktree" {
        worktree::dispatch(shell, &parent, cmd, args["syncDirtyWorktree"] != false).await?;
    } else {
        shell
            .dispatch_command(&cmd)
            .map_err(|_| invalid("Delegation refused. Check the active run, mode and provider."))?;
    }
    if !waiting {
        return tasks::handle(services, shell, scope, caller, &id, false).await;
    }
    let mut rx = shell.subscribe_thread(&format!("thread:delegated-task:{command_id}"));
    let mut upgrade = UpgradeWake {
        shell,
        parent: &caller.thread_id,
        id: &id,
        armed: true,
    };
    let wait = async {
        loop {
            let state = tasks::handle(services, shell, scope, caller, &id, false).await?;
            if tasks::terminal(&state["status"]) {
                upgrade.armed = false;
                return Ok(state);
            }
            if state["hasPendingQuestion"] == true || state["pendingApproval"].is_object() {
                return Ok(state);
            }
            while !matches!(
                rx.recv()
                    .await
                    .map_err(|_| invalid("Child event stream unavailable."))?
                    .event
                    .event_type
                    .as_str(),
                "run.updated" | "runtime-request.updated" | "thread.deleted"
            ) {}
        }
    };
    let timeout = args["timeoutMs"]
        .as_u64()
        .unwrap_or(30_000)
        .clamp(1, 45_000);
    match tokio::time::timeout(std::time::Duration::from_millis(timeout), wait).await {
        Ok(reply) => reply,
        Err(_) => {
            let mut state = tasks::handle(services, shell, scope, caller, &id, false).await?;
            upgrade.armed = !tasks::terminal(&state["status"]);
            state["waitTimedOut"] = json!(upgrade.armed);
            Ok(state)
        }
    }
}

struct UpgradeWake<'a> {
    shell: &'a ShellStore,
    parent: &'a str,
    id: &'a str,
    armed: bool,
}
impl Drop for UpgradeWake<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.shell.dispatch_command(
                &json!({"type":"delegated_task.wake-policy","commandId":random_hex(16),
                "parentThreadId":self.parent,"taskId":self.id,"completionWake":"always"}),
            );
        }
    }
}

fn list_approvals(shell: &ShellStore, parent: &str, args: &Value) -> ResultValue {
    let rows=shell.sqlite().read(|db|{
        let mut stmt=db.prepare("SELECT q.thread_id,q.runtime_request_id,q.kind,i.payload_json
            FROM orchestration_v2_projection_runtime_requests q
            JOIN orchestration_v2_projection_threads t ON t.thread_id=q.thread_id
            JOIN orchestration_v2_projection_nodes n ON n.node_id=q.node_id AND n.thread_id=q.thread_id
            JOIN orchestration_v2_projection_runs r ON r.run_id=n.run_id AND r.thread_id=q.thread_id
            JOIN orchestration_v2_projection_subagents s ON s.thread_id=?1 AND s.child_thread_id=t.thread_id
                AND json_extract(r.payload_json,'$.delegatedTaskId')=s.subagent_id
            JOIN orchestration_v2_projection_turn_items i ON i.thread_id=t.thread_id AND i.node_id=n.node_id
                AND i.type='approval_request' AND json_extract(i.payload_json,'$.requestId')=q.runtime_request_id
            WHERE q.status='pending' AND q.kind IN ('command','file-change') AND t.deleted_at IS NULL AND t.archived_at IS NULL
                AND json_extract(q.payload_json,'$.parentReview.status')='reviewing'
                AND json_extract(q.payload_json,'$.parentReview.parentThreadId')=?1
                AND json_extract(t.payload_json,'$.lineage.parentThreadId')=?1
                AND json_extract(t.payload_json,'$.lineage.relationshipToParent')='subagent'
                AND s.origin='app_owned' AND json_extract(s.payload_json,'$.approvalDelegation')='parent'
                AND s.status IN ('pending','running','waiting') AND (?2 IS NULL OR t.thread_id=?2)
                AND (?3 IS NULL OR q.runtime_request_id=?3) ORDER BY q.created_at")?;
        Ok(stmt.query_map((parent,args["threadId"].as_str(),args["requestId"].as_str()),|r|Ok((
            r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?
        )))?.collect::<rusqlite::Result<Vec<_>>>()?)
    }).map_err(|_|denied())?;
    let mut items = Vec::new();
    for (thread, id, kind, row) in rows {
        let item: Value = serde_json::from_str(&row).map_err(|_| denied())?;
        let mut data = json!({});
        for key in ["prompt", "reason"] {
            if let Some(text) = item[key].as_str() {
                data[key] = json!(text);
            }
        }
        items.push(json!({"threadId":thread,"requestId":id,"kind":kind,"untrustedChildData":data}));
    }
    Ok(json!({"pending":items}))
}

fn pending(shell: &ShellStore, tid: &str, args: &Value) -> ResultValue {
    if args["action"] == "list" {
        let ids=shell.sqlite().read(|db|{
            let mut stmt=db.prepare("SELECT q.runtime_request_id FROM orchestration_v2_projection_runtime_requests q
               JOIN orchestration_v2_projection_threads t ON t.thread_id=q.thread_id AND t.deleted_at IS NULL
               WHERE q.thread_id=?1 AND q.kind='user_input' AND q.status='pending' ORDER BY q.created_at,q.runtime_request_id")?;
            Ok(stmt.query_map([tid],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?)
        }).map_err(|_|denied())?;
        return Ok(json!({"requestIds":ids}));
    }
    let id = required(args, "requestId")?;
    let raw:String=shell.sqlite().read(|db|Ok(db.query_row(
        "SELECT i.payload_json FROM orchestration_v2_projection_runtime_requests q
         JOIN orchestration_v2_projection_threads t ON t.thread_id=q.thread_id AND t.deleted_at IS NULL
         JOIN orchestration_v2_projection_turn_items i ON i.thread_id=q.thread_id AND i.node_id=q.node_id
         WHERE q.thread_id=?1 AND q.runtime_request_id=?2 AND q.status='pending' AND q.kind='user_input'
            AND i.type='user_input_request' AND json_extract(i.payload_json,'$.requestId')=?2",
        (tid,id),|r|r.get(0))?)).map_err(|_|invalid("Question not pending."))?;
    let item: Value = serde_json::from_str(&raw).map_err(|_| denied())?;
    if !item["questions"].is_array() {
        return Err(invalid("Missing question details."));
    }
    if args["action"] == "read" {
        return Ok(json!({"requestId":id,"questions":item["questions"]}));
    }
    if args["action"] != "respond" || !args["answers"].is_object() {
        return Err(invalid("Answers required."));
    }
    shell
        .dispatch_command(
            &json!({"type":"runtime-request.respond","commandId":random_hex(16),"threadId":tid,
        "requestId":id,"answers":args["answers"]}),
        )
        .map_err(|_| invalid("Question response refused."))
}
