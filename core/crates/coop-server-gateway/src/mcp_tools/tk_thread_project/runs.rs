use std::time::Duration;

use rusqlite::OptionalExtension;
use tokio::sync::broadcast::error::RecvError;

use super::*;

fn run(
    shell: &ShellStore,
    id: &str,
    run_id: Option<&str>,
    active_only: bool,
) -> Result<Option<Value>, McpError> {
    shell.sqlite().read(|db| {
        Ok(db.query_row(
            "SELECT run_id,status,coalesce(provider_instance_id,provider),json_extract(payload_json,'$.userMessageId')
             FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND (?2 IS NULL OR run_id=?2)
             AND (NOT ?3 OR status IN ('starting','running','waiting','preparing'))
             ORDER BY ordinal DESC LIMIT 1",
            (id,run_id,active_only), |r| Ok(json!({"id":r.get::<_,String>(0)?,"status":r.get::<_,String>(1)?,
                "provider":r.get::<_,String>(2)?,"messageId":r.get::<_,Option<String>>(3)?}))).optional()?)
    }).map_err(|_| invalid("Run unavailable."))
}

pub(super) fn active(shell: &ShellStore, id: &str) -> Result<Option<Value>, McpError> {
    run(shell, id, None, true)
}

fn terminal(run: &Value) -> bool {
    matches!(
        run["status"].as_str(),
        Some("completed" | "failed" | "cancelled" | "interrupted" | "rolled_back")
    )
}

pub(super) fn interrupt(shell: &ShellStore, id: &str, args: &Value) -> ResultValue {
    let selected = if args.get("runId").is_some() {
        let run = run(shell, id, Some(field(args, "runId")?), false)?
            .ok_or_else(|| invalid("Unknown run for this thread."))?;
        if terminal(&run) {
            return Ok(json!({"threadId":id,"runId":run["id"],"status":run["status"]}));
        }
        run
    } else if let Some(current) = active(shell, id)? {
        current
    } else {
        return Ok(json!({"threadId":id,"runId":null,"status":"no_active_run"}));
    };
    // force_stop rechecks the exact pair and can signal an already claimed provider turn.
    shell
        .force_stop(&json!({"threadId":id,"runId":selected["id"]}))
        .map_err(|_| invalid("Run is no longer active or could not be interrupted."))?;
    Ok(json!({"threadId":id,"runId":selected["id"],"status":"interrupt_requested"}))
}

pub(super) async fn wait(
    shell: Arc<ShellStore>,
    scope: &McpInvocationScope,
    args: &Value,
) -> ResultValue {
    let id = field(args, "threadId")?.to_owned();
    let mut selected = args["runId"].as_str().map(str::to_owned);
    let timeout = args["timeoutMs"]
        .as_u64()
        .unwrap_or(30_000)
        .clamp(1, 45_000);
    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout);
    let mut events = shell.subscribe_thread(&id);
    let mut expired = false;
    loop {
        let store = Arc::clone(&shell);
        let scope = scope.clone();
        let thread_id = id.clone();
        let wanted = selected.clone();
        let current = tokio::task::spawn_blocking(move || -> Result<_, McpError> {
            let actor = caller(&store, &scope)?;
            let target = thread(&store, &thread_id)?;
            if scope.thread.is_some() {
                within_limit(&actor, &target)?;
            }
            if let Some(run_id) = wanted {
                return run(&store, &thread_id, Some(&run_id), false)?
                    .map(Some)
                    .ok_or_else(|| invalid("Unknown run for this thread."));
            }
            match active(&store, &thread_id)? {
                Some(active) => Ok(Some(active)),
                None => run(&store, &thread_id, None, false),
            }
        })
        .await
        .map_err(|_| invalid("Thread service unavailable."))??;
        let Some(current) = current else {
            return Ok(json!({"threadId":id,"runId":null,"status":"idle","timedOut":false}));
        };
        if terminal(&current) || expired {
            return Ok(
                json!({"threadId":id,"runId":current["id"],"status":current["status"],
                "timedOut":!terminal(&current)}),
            );
        }
        selected = Some(field(&current, "id")?.to_owned());
        loop {
            match tokio::time::timeout_at(deadline, events.recv()).await {
                Ok(Ok(e))
                    if !matches!(
                        e.event.event_type.as_str(),
                        "run.updated" | "thread.deleted"
                    ) =>
                {
                    continue;
                }
                Ok(Err(RecvError::Closed)) => return Err(invalid("Thread subscription closed.")),
                Err(_) => expired = true,
                _ => {}
            }
            break;
        }
    }
}

fn command(scope: &McpInvocationScope, operation: &str, target: &str, args: &Value) -> String {
    let key = args["clientRequestId"]
        .as_str()
        .map_or_else(|| random_hex(16), str::to_owned);
    format!(
        "mcp:{operation}:{}",
        sha256_hex(&json!([scope.environment_id, scope.session_key(), target, key]).to_string())
    )
}

fn check_turn(shell: &ShellStore, model: &Value) -> Result<(String, String), McpError> {
    let instance = field(model, "instanceId")?.to_owned();
    field(model, "model")?;
    let settings = crate::ws_rpc_settings::SettingsStore::open(shell.home_dir()).snapshot();
    let driver = crate::workspace_roots::resolve_driver_kind(&settings, &instance);
    let known = coop_server_runtime::built_in_provider_drivers()
        .iter()
        .any(|d| d.metadata().driver_kind == driver);
    if !known {
        return Err(invalid("The local provider cannot start this model selection."));
    }
    if !model["options"].is_null() {
        let options = model["options"]
            .as_array()
            .ok_or_else(|| invalid("The local provider cannot start this model selection."))?;
        let valid_opts = options.iter().all(|o| match o["id"].as_str() {
            Some("reasoningEffort") => {
                matches!(driver.as_str(), "codex" | "grok")
                    && matches!(
                        o["value"].as_str(),
                        Some("none" | "minimal" | "low" | "medium" | "high" | "xhigh")
                    )
            }
            Some("effort") => {
                driver == "claudeAgent"
                    && matches!(o["value"].as_str(), Some("low" | "medium" | "high" | "xhigh" | "max"))
            }
            Some("thinking" | "alwaysThinkingEnabled" | "fastMode" | "ultracode") => {
                driver == "claudeAgent" && o["value"].is_boolean()
            }
            _ => false,
        });
        if !valid_opts {
            return Err(invalid("The local provider cannot start this model selection."));
        }
    }
    if shell.executor().is_some() && !shell.supports_delegation(&instance, &model["options"]) {
        return Err(invalid("The local provider cannot start this model selection."));
    }
    Ok((instance, driver))
}

pub(super) fn send(
    shell: &ShellStore,
    scope: &McpInvocationScope,
    target: &Value,
    args: &Value,
) -> ResultValue {
    let id = field(target, "id")?;
    let command_id = command(scope, "send", id, args);
    let message_id = format!("msg:{command_id}");
    let run_id = format!("run:{command_id}");
    let project = project(shell, field(target, "projectId")?)?;
    if !target["worktreePath"].is_null()
        || !project["archivedAt"].is_null()
        || !target["archivedAt"].is_null()
    {
        return Err(invalid("Sending requires an active root workspace."));
    }
    let (instance, driver) = check_turn(shell, &target["modelSelection"])?;
    let previous = run(shell, id, None, false)?;
    let fresh = args["freshContext"] == true;
    if !fresh
        && previous.is_some()
        && run(shell, id, Some(&run_id), false)?.is_none()
        && !coop_server_runtime::provider_execution::can_resume_latest_for(
            shell.event_sink(),
            id,
            std::path::Path::new(field(&project, "workspaceRoot")?),
            &instance,
            &driver,
        )
    {
        return Err(invalid(
            "No compatible session is available. A fresh context is required.",
        ));
    }
    let delivery = if args["mode"] == "queue" {
        "queue_after_active"
    } else {
        "start_immediately"
    };
    shell
        .dispatch_command(
            &json!({"type":"message.dispatch","commandId":command_id,"threadId":id,
        "messageId":message_id,"text":args["message"],"attachments":[],"freshContext":fresh,
        "creationSource":"mcp","dispatchMode":{"type":delivery}}),
        )
        .map_err(|_| invalid("Message dispatch rejected."))?;
    let created = run(shell, id, Some(&run_id), false)?
        .filter(|r| r["messageId"] == message_id)
        .ok_or_else(|| invalid("Dispatched run unavailable."))?;
    Ok(
        json!({"threadId":id,"messageId":message_id,"runId":run_id,"status":created["status"],
        "delivery":if created["status"]=="queued" {"queued"} else {"started"}}),
    )
}

pub(super) fn launch(
    shell: &ShellStore,
    scope: &McpInvocationScope,
    actor: &Value,
    args: &Value,
) -> ResultValue {
    let project_id = if args.get("projectId").is_some() {
        field(args, "projectId")?
    } else {
        field(actor, "projectId")?
    };
    let project = project(shell, project_id)?;
    if !project["archivedAt"].is_null()
        || args
            .get("workspaceStrategy")
            .is_some_and(|s| s["type"] != "root")
    {
        return Err(invalid("Launch requires an active project root."));
    }
    let command_id = command(scope, "launch", project_id, args);
    let id = format!("thread:{command_id}");
    let selection = args
        .get("modelSelection")
        .or_else(|| {
            project
                .get("defaultModelSelection")
                .filter(|v| !v.is_null())
        })
        .or_else(|| actor.get("modelSelection"))
        .cloned()
        .unwrap_or_else(|| {
            json!({
                "instanceId": "codex",
                "model": crate::workspace_roots::default_model_for_provider("codex"),
                "options": []
            })
        });
    field(&selection, "instanceId")?;
    field(&selection, "model")?;
    let mut request = json!({"threadId":id,"commandId":command_id,"projectId":project_id,
        "title":field(args,"title")?,"modelSelection":selection,"createdBy":"agent","creationSource":"mcp",
        "runtimeMode":args.get("runtimeMode").unwrap_or(&actor["runtimeMode"]),
        "interactionMode":args.get("interactionMode").unwrap_or(&actor["interactionMode"])});
    within_limit(actor, &request)?;
    if let Some(message) = args.get("message") {
        check_turn(shell, &selection)?;
        request["initialMessage"] = json!({"text":message,"attachments":[]});
    }
    let result = shell
        .launch_thread(&request)
        .map_err(|_| invalid("Thread launch rejected."))?;
    let projection = &result["projection"];
    let thread = &projection["thread"];
    if thread["id"] != id || thread["projectId"] != project_id {
        return Err(denied());
    }
    let run = projection["runs"].as_array().and_then(|runs| {
        runs.iter()
            .find(|r| r["threadId"] == id && r["userMessageId"] == format!("msg:{command_id}"))
    });
    if request.get("initialMessage").is_some() && run.is_none() {
        return Err(invalid("Initial run unavailable."));
    }
    Ok(
        json!({"threadId":id,"projectId":project_id,"modelSelection":thread["modelSelection"],
        "runId":run.map(|r|&r["id"]),"status":run.map(|r|&r["status"])}),
    )
}
