use super::*;
use crate::agent_presets::{enforce_read_only, resolve_preset};
use crate::delegation_worktree::{self as worktree, dispatch_error};
use coop_mcp::registry::sha256_hex;

#[path = "briefing.rs"]
#[cfg(test)]
pub(crate) mod briefing;
#[path = "briefing.rs"]
#[cfg(not(test))]
mod briefing;
#[path = "pending.rs"]
mod pending;
#[path = "delegation_target.rs"]
mod target;

pub(super) fn register(install: &impl Fn(&str, Value, &[&str])) {
    let id = json!({"type":"string","minLength":1});
    let str_list = json!({"type":"array","items":id,"maxItems":32});
    let mut options = coop_server_runtime::provider_execution::driver_options_schema();
    options["description"] = json!(
        "Use only the selected driver's option keys and values listed by orchestrator_capabilities for this model."
    );
    install(
        "delegate_task",
        json!({"task":id,"title":id,"clientRequestId":id,
            "presetId":{"type":"string","minLength":1,
                "description":"Use the exact preset ID or a unique preset name from orchestrator_capabilities."},
            "skills":str_list,"attachmentIds":str_list,"focusFiles":str_list,
            "allowedPaths":{"type":"array","items":id,"maxItems":32,
                "description":"Workspace-relative files or directories, including new paths. Use disjoint paths for concurrent shared writes, or choose worktree isolation."},
            "isolation":{"enum":["shared","worktree"]},"syncDirtyWorktree":{"type":"boolean"},
            "mode":{"enum":["async","wait"]},"timeoutMs":{"type":"integer","minimum":1,"maximum":tasks::MAX_DELEGATE_WAIT_MS},"approvalDelegation":{"enum":["user","parent"]},
            "runtimeMode":{"enum":["inherit","approval-required","auto-accept-edits","auto","full-access"]},
            "interactionMode":{"enum":["inherit","default","plan"]},
            "target":{"type":"object","additionalProperties":false,"properties":{
                "driverKind":id,"providerInstanceId":id,
                "model":{"type":"string","minLength":1,"description":"Use the exact model slug returned by orchestrator_capabilities for this provider instance."},
                "options":options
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
        json!({"action":{"enum":["list","read","respond","cancel"]},"environmentId":id,
        "threadId":id,"requestId":id,"answers":{"type":"object"}}),
        &["action"],
    );
}

#[cfg(test)]
#[test]
fn delegate_options_schema_accepts_driver_specific_values() -> Result<(), McpError> {
    use crate::mcp_tools::schema::validate_tool_args;

    let schema = std::cell::OnceCell::new();
    register(&|name, properties, _| {
        if name == "delegate_task" {
            schema.get_or_init(|| properties["target"]["properties"]["options"].clone());
        }
    });
    let schema = schema
        .get()
        .ok_or_else(|| invalid("Missing delegate_task schema."))?;
    assert!(required(schema, "description")?.contains("orchestrator_capabilities"));
    let mut expected = coop_server_runtime::provider_execution::driver_options_schema();
    expected["description"] = schema["description"].clone();
    assert_eq!(schema, &expected);
    for options in [
        json!({"variant":"deep"}),
        json!({"agent":"review","effort":"custom"}),
        json!({"serviceTier":"fast"}),
        json!({"cyberAccessProgram":"standard"}),
        json!({"thinking":false}),
        json!({"thinking":"off"}),
        json!({"thinking":"xhigh"}),
    ] {
        validate_tool_args(schema, &options)?;
    }
    for rejected in [
        json!({"thinking":"unknown"}),
        json!({"cyberAccessProgram":true}),
        json!({"apiKey":"secret"}),
    ] {
        if validate_tool_args(schema, &rejected).is_ok() {
            return Err(invalid("Unexpected option accepted."));
        }
    }
    Ok(())
}

pub(super) async fn call(
    services: &Services,
    shell: &ShellStore,
    scope: &McpInvocationScope,
    name: &str,
    args: &Value,
) -> ResultValue {
    if name == "coop_pending_request" {
        return pending::call(services, shell, scope, args).await;
    }
    let caller = scope.thread.as_ref().ok_or_else(denied)?;
    let parent = services.require_live_caller_thread(scope).await?;
    let parent_read_only = caller.read_only
        || parent["tags"].as_array().is_some_and(|tags| {
            tags.iter()
                .any(|tag| tag == "coop:read-only" || tag == "read-only")
        });
    if name == "coop_child_approval" {
        if parent_read_only
            || parent["interactionMode"] != "default"
            || caller.subagent
            || parent["runtimeMode"] != "full-access"
            || args.get("decision").is_some()
        {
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
    if !matches!(parent["interactionMode"].as_str(), Some("default" | "plan")) {
        return Err(denied());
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
    let preset = if args.get("presetId").is_some() {
        Some(resolve_preset(&settings, required(args, "presetId")?).map_err(|msg| invalid(&msg))?)
    } else {
        None
    };
    let read_only_preset = preset.as_ref().filter(|p| p.read_only);
    let read_only = parent_read_only || read_only_preset.is_some();
    // Keep the receipt bound to the original request, even when a preset changes.
    let original_args = args;
    let mut restricted;
    let args = if read_only {
        restricted = args.clone();
        enforce_read_only(&mut restricted, read_only_preset.map(|p| p.id.as_str()))
            .map_err(|msg| invalid(&msg))?;
        &restricted
    } else {
        args
    };
    if parent["interactionMode"] == "plan" && args["interactionMode"] == "default" {
        return Err(denied());
    }
    let preset_model = preset.as_ref().and_then(|p| p.model_selection.as_ref());
    let selection = target::target_selection(
        shell,
        &settings,
        required(&parent, "projectId")?,
        preset_model.unwrap_or(&run["modelSelection"]),
        preset_model.is_some(),
        &args["target"],
    )?;
    let string_vec = |key: &str| -> Vec<String> {
        args[key]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    let focus_files = briefing::paths(args, "focusFiles")?;
    let allowed_paths = briefing::paths(args, "allowedPaths")?;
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
                 WHERE t.thread_id = ?1 AND t.deleted_at IS NULL AND t.archived_at IS NULL
                    AND p.deleted_at IS NULL AND p.archived_at IS NULL",
                [&caller.thread_id],
                |r| r.get(0),
            )?)
        })
        .ok();
    let briefing_text = if let Some(root) = workspace_root.as_deref() {
        briefing::build_briefing_pack(std::path::Path::new(root), &focus_files, &allowed_paths)?
    } else if !focus_files.is_empty() || !allowed_paths.is_empty() {
        return Err(invalid("Workspace unavailable for briefing pack."));
    } else {
        None
    };
    let task = required(args, "task")?;
    let mut task_text = task.to_owned();
    if let Some(inst) = preset.as_ref().and_then(|p| p.instructions.as_deref()) {
        task_text = format!("{inst}\n\n{task_text}");
    }
    if let Some(pack) = briefing_text {
        task_text = format!("{pack}\n\n{task_text}");
    }
    let mut merged_skills = preset
        .as_ref()
        .map(|p| p.skills.clone())
        .unwrap_or_default();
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
    if read_only {
        let guard = coop_server_runtime::READ_ONLY_SUBAGENT_BRIEFING_GUARD;
        task_text = format!("{guard}\n\n{task_text}");
    }
    let source = if args.get("clientRequestId").is_some() {
        sha256_hex(
            &json!([
                scope.session_key(),
                caller.thread_id,
                run["id"],
                required(args, "clientRequestId")?,
                original_args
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
    if !allowed_paths.is_empty() {
        cmd["allowedPaths"] = json!(allowed_paths);
    }
    // Keep the guard and private instructions out of generated conversation titles.
    if (read_only || preset.is_some()) && args.get("title").is_none() {
        cmd["title"] = json!(task.trim().chars().take(80).collect::<String>());
    }
    if let Some(mut preset) = preset {
        preset.read_only = read_only;
        preset.attach(&mut cmd);
    } else if parent_read_only {
        cmd["presetReadOnly"] = json!(true);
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
    if cmd["interactionMode"] == "plan" {
        cmd["approvalDelegation"] = json!("user");
    }
    if args["isolation"] == "worktree" {
        worktree::dispatch(shell, &parent, cmd, args["syncDirtyWorktree"] != false, None).await?;
    } else {
        shell.dispatch_delegation(&cmd).map_err(|err| match err {
            crate::GatewayError::BadRequest { reason }
                if reason.starts_with("allowedPaths overlap:")
                    || reason.starts_with("Invalid allowedPaths.") =>
            {
                invalid(&reason)
            }
            _ => dispatch_error(shell, &caller.thread_id),
        })?;
    }
    if !waiting {
        return tasks::handle(services, scope, &id).await;
    }
    let mut upgrade = UpgradeWake {
        shell,
        parent: &caller.thread_id,
        id: &id,
        armed: true,
    };
    let state = tasks::wait(
        services,
        scope,
        &id,
        args.get("timeoutMs"),
        tasks::MAX_DELEGATE_WAIT_MS,
    )
    .await?;
    upgrade.armed = !tasks::terminal(&state["status"]);
    Ok(state)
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
            JOIN orchestration_v2_projection_threads p ON p.thread_id=?1 AND p.project_id=t.project_id
            JOIN orchestration_v2_projection_nodes n ON n.node_id=q.node_id AND n.thread_id=q.thread_id
            JOIN orchestration_v2_projection_runs r ON r.run_id=n.run_id AND r.thread_id=q.thread_id
            JOIN orchestration_v2_projection_subagents s ON s.thread_id=?1 AND s.child_thread_id=t.thread_id
                AND json_extract(r.payload_json,'$.delegatedTaskId')=s.subagent_id
            JOIN orchestration_v2_projection_turn_items i ON i.thread_id=t.thread_id AND i.node_id=n.node_id
                AND i.type='approval_request' AND i.status='waiting' AND i.run_id=r.run_id
                AND json_extract(i.payload_json,'$.requestId')=q.runtime_request_id
                AND json_extract(i.payload_json,'$.requestKind')=q.kind
                AND json_type(i.payload_json,'$.fullAccessOverride') IS NULL
                AND json_type(i.payload_json,'$.appName') IS NULL
            WHERE q.status='pending' AND q.kind IN ('command','file-change','permission')
                AND json_extract(q.payload_json,'$.responseCapability.type') IN ('live','local_approval')
                AND t.deleted_at IS NULL AND t.archived_at IS NULL
                AND p.deleted_at IS NULL AND p.archived_at IS NULL
                AND p.runtime_mode='full-access' AND p.interaction_mode='default'
                AND r.status IN ('starting','running','waiting','preparing')
                AND json_extract(q.payload_json,'$.parentReview.status')='reviewing'
                AND json_extract(q.payload_json,'$.parentReview.parentThreadId')=?1
                AND json_extract(t.payload_json,'$.lineage.parentThreadId')=?1
                AND json_extract(t.payload_json,'$.lineage.relationshipToParent')='subagent'
                AND s.origin='app_owned' AND json_extract(s.payload_json,'$.approvalDelegation')='parent'
                AND json_extract(s.payload_json,'$.remoteChild') IS NULL
                AND json_extract(s.payload_json,'$.cancelledRunId') IS NULL
                AND json_extract(s.payload_json,'$.result') IS NULL
                AND json_extract(s.payload_json,'$.completionDelivery.state') IS NOT 'disposed'
                AND s.status IN ('pending','running','waiting') AND (?2 IS NULL OR t.thread_id=?2)
                AND (?3 IS NULL OR q.runtime_request_id=?3) ORDER BY q.created_at,q.thread_id,q.runtime_request_id")?;
        Ok(stmt.query_map((parent,args["threadId"].as_str(),args["requestId"].as_str()),|r|Ok((
            r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?
        )))?.collect::<rusqlite::Result<Vec<_>>>()?)
    }).map_err(|_|denied())?;
    let mut items = Vec::new();
    for (thread, id, kind, row) in rows {
        let item: Value = serde_json::from_str(&row).map_err(|_| denied())?;
        let mut data = json!({});
        for key in ["prompt", "reason", "detail"] {
            if let Some(text) = item[key].as_str() {
                data[key] = json!(text);
            }
        }
        if let Some(options) = item["options"].as_array() {
            // Parent review can only approve once, decline or escalate to the user.
            data["options"] = Value::Array(
                options
                    .iter()
                    .filter(|option| {
                        matches!(option["decision"].as_str(), Some("accept" | "decline"))
                    })
                    .cloned()
                    .collect(),
            );
        }
        items.push(json!({"threadId":thread,"requestId":id,"kind":kind,"untrustedChildData":data}));
    }
    Ok(json!({"pending":items}))
}
