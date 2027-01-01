//! Launch, message and stop threads for external MCP clients.
//! Clamp new modes to consent and reject writes above either client ceiling.

use super::provider_selection::{resolve_default_selection, resolve_preset_model, selection};
use super::*;
use crate::agent_presets::{ResolvedPreset, enforce_read_only, resolve_preset};
use coop_primitives::{InteractionMode, RuntimeMode};
use serde::Deserialize;
use serde_json::json;

#[path = "tools_dispatch_delegated.rs"]
mod delegated;

const MAX_BATCH_TASKS: usize = 8;

pub(super) fn tools() -> Vec<Tool> {
    let s = json!({"type":"string"});
    let string = json!({"type":"string","minLength":1});
    let options = json!({"anyOf":[
        {"type":"null"},
        {"type":"object","additionalProperties":{"type":["string","boolean"]}},
        {"type":"array","items":{"type":"object","additionalProperties":false,"required":["id","value"],
            "properties":{"id":&s,"value":{"type":["string","boolean"]}}}}
    ]});
    let model = json!({"type":"object","required":["instanceId","model"],
        "additionalProperties":false,
        "properties":{"instanceId":&s,"model":&s,"options":options}});
    let task_props = json!({
        "projectId":&s,"workspacePath":&s,"title":&s,"prompt":&s,
        "modelSelection":model,"presetId":&string,
        "parentThreadId":&string,
        "isolation":{"type":"string","enum":["root","shared","worktree"]},
        "syncDirtyWorktree":{"type":"boolean","description":"Only for delegated worktrees. Defaults to true."},
        "runtimeMode":{"type":"string",
            "enum":["approval-required","auto-accept-edits","auto","full-access"]},
        "interactionMode":{"type":"string","enum":["default","plan"]}
    });
    let task_item = json!({
        "type":"object","required":["title","prompt"],"additionalProperties":false,
        "properties":&task_props
    });
    let mut top_props = task_props;
    top_props["tasks"] =
        json!({"type":"array","minItems":1,"maxItems":MAX_BATCH_TASKS,"items":task_item});
    vec![
        Tool {
            name: "coop_dispatch_task",
            description: "Launch a task or 1-8 tasks[]. Supply projectId or workspacePath, or parentThreadId for an active Direct session (shared by default, or worktree). A batch parent applies to every item.",
            write: true,
            schema: json!({"type":"object","additionalProperties":false,"properties":top_props}),
            call: |ctx, scope, args| Box::pin(dispatch(ctx, scope, args)),
        },
        Tool {
            name: "coop_send_followup",
            description: "Send a prompt to a root or worktree thread, immediately or after its active run.",
            write: true,
            schema: json!({
                "type":"object","required":["threadId","prompt"],"additionalProperties":false,
                "properties":{
                    "threadId":&string,"prompt":&string,"freshContext":{"type":"boolean"},
                    "delivery":{"type":"string","default":"start_immediately",
                        "enum":["start_immediately","queue_after_active"]}
                }
            }),
            call: |ctx, scope, args| blocking(ctx, scope, args, followup),
        },
        Tool {
            name: "coop_stop_thread",
            description: "Stop a thread in an authorized project.",
            write: true,
            schema: json!({
                "type":"object","required":["threadId"],"additionalProperties":false,
                "properties":{"threadId":&string}
            }),
            call: |ctx, scope, args| blocking(ctx, scope, args, stop),
        },
    ]
}

fn blocking<'a>(
    ctx: &Arc<ExternalMcpContext>,
    scope: &McpInvocationScope,
    args: Value,
    operation: fn(&ExternalMcpContext, &McpInvocationScope, Value) -> ResultValue,
) -> coop_mcp::registry::BoxFuture<'a, ResultValue> {
    let ctx = Arc::clone(ctx);
    let scope = scope.clone();
    Box::pin(async move {
        tokio::task::spawn_blocking(move || operation(&ctx, &scope, args))
            .await
            .map_err(|_| error("Dispatch worker unavailable"))?
    })
}

fn denied() -> McpError {
    McpError::Forbidden {
        reason: "Thread modes exceed or lack verified client permissions".into(),
    }
}

fn ceilings(scope: &McpInvocationScope) -> Result<(RuntimeMode, InteractionMode), McpError> {
    let client = scope.client.as_ref().ok_or_else(denied)?;
    let runtime =
        serde_json::from_value(json!(client.narrowed_runtime_mode)).map_err(|_| denied())?;
    let interaction =
        serde_json::from_value(json!(client.narrowed_interaction_mode)).map_err(|_| denied())?;
    Ok((runtime, interaction))
}

pub(super) fn check_target(
    ctx: &ExternalMcpContext,
    scope: &McpInvocationScope,
    id: &str,
) -> ResultValue {
    let (runtime, interaction) = ceilings(scope)?;
    let projection = super::thread(ctx, id)?;
    let row = &projection["thread"];
    if row["id"] != id || !row["deletedAt"].is_null() || !row["archivedAt"].is_null() {
        return Err(error("Thread unavailable"));
    }
    let target_runtime =
        serde_json::from_value::<RuntimeMode>(row["runtimeMode"].clone()).map_err(|_| denied())?;
    let target_interaction =
        serde_json::from_value::<InteractionMode>(row["interactionMode"].clone())
            .map_err(|_| denied())?;
    if target_runtime > runtime || target_interaction > interaction {
        return Err(denied());
    }
    Ok(projection)
}

fn settings_snapshot(ctx: &ExternalMcpContext) -> Value {
    ctx.state
        .ws_rpc
        .dispatcher
        .settings()
        .map(|store| store.snapshot())
        .unwrap_or_else(|| {
            crate::provider_option_sanitizer::selection_settings(ctx.shell.home_dir())
                .as_ref()
                .clone()
        })
}

fn err_text(err: McpError) -> String {
    let text = err.to_string();
    if text.len() > 2048 {
        "Request failed".into()
    } else {
        text
    }
}

async fn dispatch(
    ctx: &Arc<ExternalMcpContext>,
    scope: &McpInvocationScope,
    mut args: Value,
) -> ResultValue {
    let Some(obj) = args.as_object_mut() else {
        return Err(error("Expected an arguments object"));
    };
    let parent = delegated::take_parent(obj)?;
    let settings = Arc::new(std::sync::OnceLock::new());
    let cancelled = tokio_util::sync::CancellationToken::new();
    let _cancel_on_drop = cancelled.clone().drop_guard();
    enum Prepared {
        Root(Value),
        Delegated(Box<delegated::Child>),
    }
    let start = |mut task: Value| {
        let (ctx, scope) = (Arc::clone(ctx), scope.clone());
        let settings = Arc::clone(&settings);
        let parent = parent.clone();
        let cancelled = cancelled.clone();
        tokio::spawn(async move {
            let worker = ctx.clone();
            let prepared = tokio::task::spawn_blocking(move || {
                let obj = task
                    .as_object_mut()
                    .ok_or_else(|| error("Expected a task object"))?;
                let local = delegated::take_parent(obj)?;
                if parent.is_some() && local.is_some() && parent != local {
                    return Err(error("Conflicting parentThreadId"));
                }
                let settings = settings.get_or_init(|| settings_snapshot(&worker));
                if let Some(id) = parent.as_deref().or(local.as_deref()) {
                    return delegated::prepare(&worker, &scope, id, task, settings)
                        .map(Box::new)
                        .map(Prepared::Delegated);
                }
                launch(&worker, &scope, task, settings).map(Prepared::Root)
            })
            .await
            .map_err(|_| error("Dispatch worker unavailable"))??;
            match prepared {
                Prepared::Delegated(child) => child.dispatch(&ctx, &cancelled).await,
                Prepared::Root(root) => Ok(root),
            }
        })
    };
    if obj.contains_key("tasks") {
        ceilings(scope)?;
        if obj.len() != 1 {
            return Err(error("Do not combine `tasks` with top-level task fields"));
        }
        let Some(Value::Array(tasks)) = obj.remove("tasks") else {
            return Err(error("`tasks` must be an array of 1 to 8 items"));
        };
        if tasks.is_empty() || tasks.len() > MAX_BATCH_TASKS {
            return Err(error("`tasks` must contain between 1 and 8 items"));
        }
        let handles: Vec<_> = tasks.into_iter().map(start).collect();
        let mut results = Vec::with_capacity(handles.len());
        let (mut succeeded, mut failed) = (0usize, 0usize);
        for (index, handle) in handles.into_iter().enumerate() {
            match handle.await {
                Ok(Ok(mut val)) => {
                    if let Some(map) = val.as_object_mut() {
                        map.insert("index".into(), json!(index));
                        map.insert("ok".into(), json!(true));
                    }
                    succeeded += 1;
                    results.push(val);
                }
                Ok(Err(err)) => {
                    failed += 1;
                    results.push(json!({"index":index,"ok":false,"error":err_text(err)}));
                }
                Err(_) => {
                    failed += 1;
                    results.push(json!({
                        "index":index,"ok":false,"error":"Dispatch worker unavailable"
                    }));
                }
            }
        }
        return Ok(json!({"results":results,"succeeded":succeeded,"failed":failed}));
    }
    start(args)
        .await
        .map_err(|_| error("Dispatch worker unavailable"))?
}

fn nonempty<'a>(value: &'a str, field: &str) -> Result<&'a str, McpError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(error(format!("{field} must not be empty")));
    }
    Ok(trimmed)
}

fn title(mut value: &str) -> Result<String, McpError> {
    const PREFIX: &str = "[Gemini]";
    value = value.trim();
    while let Some((prefix, rest)) = value.split_at_checked(PREFIX.len())
        && prefix.eq_ignore_ascii_case(PREFIX)
    {
        value = rest.trim_start();
    }
    Ok(format!("{PREFIX} {}", nonempty(value, "title")?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Launch {
    project_id: Option<String>,
    workspace_path: Option<String>,
    title: String,
    prompt: String,
    model_selection: Option<Value>,
    isolation: Option<String>,
    #[serde(default)]
    runtime_mode: RuntimeMode,
    #[serde(default)]
    interaction_mode: InteractionMode,
}

fn preset_by_id(settings: &Value, id: &str) -> Result<ResolvedPreset, McpError> {
    resolve_preset(settings, id).map_err(|reason| {
        error(reason.replace(
            "Use orchestrator_capabilities ",
            "Use coop_list_capabilities ",
        ))
    })
}

fn require_project_provider(
    settings: &Value,
    project_id: &str,
    model: &Value,
) -> Result<(), McpError> {
    let instance = model["instanceId"]
        .as_str()
        .ok_or_else(|| error("Missing instance"))?;
    let driver = crate::workspace_roots::resolve_driver_kind(settings, instance);
    if !super::provider_selection::instance_allowed_for_project(
        instance, &driver, settings, project_id,
    ) {
        return Err(error("Provider is unavailable for this project."));
    }
    Ok(())
}

fn parse_launch(
    mut args: Value,
    settings: &Value,
) -> Result<(Launch, Option<ResolvedPreset>), McpError> {
    let preset = args
        .as_object_mut()
        .and_then(|o| o.remove("presetId"))
        .map(|id| {
            preset_by_id(
                settings,
                id.as_str().ok_or_else(|| error("Invalid presetId"))?,
            )
        })
        .transpose()?;
    let explicit_interaction = args.get("interactionMode").is_some();
    let mut input: Launch = serde_json::from_value(args).map_err(error)?;
    nonempty(&input.title, "title")?;
    nonempty(&input.prompt, "prompt")?;
    if let Some(preset) = &preset {
        if preset.read_only {
            // Check the requested modes before applying the client's ceilings.
            let mut modes = json!({"runtimeMode":input.runtime_mode,"workspaceStrategy":{"type":input.isolation}});
            if explicit_interaction {
                modes["interactionMode"] = json!(input.interaction_mode);
            }
            enforce_read_only(&mut modes, Some(&preset.id)).map_err(error)?;
            input.runtime_mode = RuntimeMode::ApprovalRequired;
            input.interaction_mode = InteractionMode::Plan;
        }
        input.prompt = preset.prompt(&input.prompt);
    }
    Ok((input, preset))
}

fn explicit_model(
    ctx: &ExternalMcpContext,
    settings: &Value,
    input: &Launch,
) -> Result<Option<Value>, McpError> {
    input
        .model_selection
        .as_ref()
        .map(|value| selection(&ctx.shell, settings, value, true))
        .transpose()
}

fn resolve_model(
    ctx: &ExternalMcpContext,
    settings: &Value,
    project: &Value,
    id: &str,
    model: Option<Value>,
    preset: Option<&ResolvedPreset>,
) -> ResultValue {
    Ok(if let Some(model) = model {
        require_project_provider(settings, id, &model)?;
        model
    } else if let Some(model) = preset.and_then(|p| p.model_selection.as_ref()) {
        resolve_preset_model(&ctx.shell, settings, id, model)?
    } else {
        resolve_default_selection(&ctx.shell, settings, project, id)?
    })
}

fn launch(
    ctx: &ExternalMcpContext,
    scope: &McpInvocationScope,
    args: Value,
    settings: &Value,
) -> ResultValue {
    let (runtime, interaction) = ceilings(scope)?;
    let (input, preset) = parse_launch(args, settings)?;
    let title = title(&input.title)?;
    let strategy = match input.isolation.as_deref() {
        None | Some("root") => json!({"type":"root"}),
        Some("worktree") => json!({"type":"worktree","baseRef":"HEAD"}),
        _ => return Err(error("Invalid isolation")),
    };
    let runtime = input.runtime_mode.clamp_ceiling(runtime);
    let interaction = input.interaction_mode.min(interaction);
    let model = explicit_model(ctx, settings, &input)?;
    let lookup = match (input.project_id, input.workspace_path) {
        (Some(id), None) => json!({"projectId":nonempty(&id, "projectId")?}),
        (None, Some(path)) => json!({"path":nonempty(&path, "workspacePath")?}),
        _ => return Err(error("Provide exactly one of projectId and workspacePath")),
    };
    let project = tools_workspace::project(ctx, &lookup, lookup.get("path").is_some())?;
    let id = project["projectId"]
        .as_str()
        .ok_or_else(|| error("Missing projectId"))?;
    // The shell silently converts scratch worktrees to root launches.
    if strategy["type"] == "worktree"
        && project["workspaceRoot"].as_str().is_some_and(|root| {
            crate::workspace_roots::is_scratch_project_root(ctx.shell.home_dir(), root)
        })
    {
        return Err(error("Scratch projects cannot use worktree isolation"));
    }
    let mut request = json!({
        "projectId":id,"title":title,"createdBy":"agent","creationSource":"mcp",
        "runtimeMode":runtime,"interactionMode":interaction,"workspaceStrategy":strategy,
        "initialMessage":{"text":input.prompt,"attachments":[]}
    });
    request["modelSelection"] = resolve_model(ctx, settings, &project, id, model, preset.as_ref())?;
    if let Some(preset) = &preset {
        preset.attach(&mut request);
    }
    ctx.shell
        .check_delegation(&request["modelSelection"])
        .map_err(error)?;
    let result = ctx
        .shell
        .launch_with_resolved_model_async(&request)
        .map_err(error)?;
    let run = &result["projection"]["runs"][0];
    let mut response = json!({
        "threadId":result["threadId"],"projectId":id,"sequence":result["sequence"],
        "isolation":strategy["type"],"runtimeMode":runtime,"interactionMode":interaction,
        "status":run["status"],"runId":run["id"]
    });
    if let Some(preset) = preset {
        response["presetId"] = json!(preset.id);
        response["presetReadOnly"] = json!(preset.read_only);
    }
    Ok(response)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Followup {
    thread_id: String,
    prompt: String,
    delivery: Option<String>,
    #[serde(default)]
    fresh_context: bool,
}

fn followup(ctx: &ExternalMcpContext, scope: &McpInvocationScope, args: Value) -> ResultValue {
    let input: Followup = serde_json::from_value(args).map_err(error)?;
    let id = nonempty(&input.thread_id, "threadId")?;
    nonempty(&input.prompt, "prompt")?;
    let delivery = match input.delivery.as_deref() {
        None | Some("start_immediately") => "start_immediately",
        Some("queue_after_active") => "queue_after_active",
        _ => return Err(error("Invalid delivery")),
    };
    let command = format!("mcp:followup:{}", crate::auth::random_hex(16));
    let message = format!("msg:{command}");
    let projection = check_target(ctx, scope, id)?;
    let inherited = projection["thread"]
        .get("modelSelection")
        .filter(|v| v.is_object());
    let is_direct = projection["runs"].as_array().is_some_and(|runs| {
        runs.iter().any(|r| {
            r["id"]
                .as_str()
                .is_some_and(|rid| rid.starts_with("direct-run:"))
                && matches!(r["status"].as_str(), Some("running" | "waiting"))
        })
    });
    if !is_direct
        && inherited
            .is_some_and(|m| m["instanceId"] == "antigravity" && m["model"] == "gemini-direct")
    {
        return Err(error(
            "Direct session ended. Select a local model or call coop_direct_session with action=resume.",
        ));
    }
    let mut request = json!({
        "type":"message.dispatch","threadId":id,"commandId":command,"messageId":message,
        "text":input.prompt,"attachments":[],"freshContext":input.fresh_context,
        "maxRuntimeModeCeiling":ceilings(scope)?.0,
        "creationSource":"mcp","dispatchMode":{"type":delivery}
    });
    let thread = &projection["thread"];
    let tags = thread["tags"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut bindings = tags
        .iter()
        .filter_map(Value::as_str)
        .filter_map(|tag| tag.strip_prefix("coop:preset:"));
    let bound = bindings.next();
    if bindings.next().is_some() || (is_direct && bound.is_some()) {
        return Err(denied());
    }
    if !is_direct {
        let settings = settings_snapshot(ctx);
        if let Some(model) = inherited
            && model["instanceId"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty())
            && model["model"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty())
        {
            request["modelSelection"] = selection(&ctx.shell, &settings, model, false)?;
        }
        if let Some(id) = bound {
            // An explicit launch override can differ from the preset's saved model.
            // Recheck the active thread's provider against today's project grant.
            let project = thread["projectId"].as_str().ok_or_else(denied)?;
            require_project_provider(&settings, project, &request["modelSelection"])?;
            let preset = preset_by_id(&settings, id)?;
            let read_only = tags
                .iter()
                .any(|tag| tag == "coop:read-only" || tag == "read-only");
            if preset.id != id
                || read_only != preset.read_only
                || (read_only
                    && (thread["runtimeMode"] != "approval-required"
                        || thread["interactionMode"] != "plan"))
            {
                return Err(denied());
            }
            request["text"] = json!(preset.prompt(&input.prompt));
            preset.attach(&mut request);
        }
    }
    let result = ctx
        .shell
        .dispatch_with_resolved_model(&request)
        .map_err(error)?;
    // Direct sessions append the message to the active run instead of creating a new one.
    let run_id: String = ctx.shell.sqlite().read(|db| {
        Ok(db.query_row(
            "SELECT run_id FROM orchestration_v2_projection_messages WHERE thread_id=?1 AND message_id=?2",
            (id, &message), |row| row.get(0),
        )?)
    }).map_err(error)?;
    Ok(json!({
        "threadId":id,"messageId":message,"runId":run_id,
        "sequence":result["sequence"],"delivery":delivery
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Stop {
    thread_id: String,
}

fn stop(ctx: &ExternalMcpContext, scope: &McpInvocationScope, args: Value) -> ResultValue {
    let input: Stop = serde_json::from_value(args).map_err(error)?;
    let id = nonempty(&input.thread_id, "threadId")?;
    check_target(ctx, scope, id)?;
    let mut result = ctx
        .shell
        .force_stop(&json!({"threadId":id,"maxRuntimeModeCeiling":ceilings(scope)?.0}))
        .map_err(error)?;
    result["threadId"] = json!(id);
    Ok(result)
}
