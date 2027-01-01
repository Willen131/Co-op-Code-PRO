//! Scoped MCP operations backed by the local orchestration store.
use std::sync::Arc;

use crate::{random_hex, ws_rpc_settings::SettingsStore, ws_rpc_shell_store::ShellStore};
use coop_mcp::{McpError, McpInvocationScope, registry::sha256_hex};
use coop_primitives::{InteractionMode, RuntimeMode};
use serde_json::{Value, json};

use super::{ResultValue, Services, denied, invalid};

mod batch;
mod files;
mod handoff;
mod refs;
mod runs;
mod tasks;
#[cfg(test)]
mod tests;

pub(super) fn register(services: &Arc<Services>, install: &impl Fn(&str, Value, &[&str])) {
    if services.shell.is_none() {
        return;
    }
    let id = json!({"type":"string","minLength":1});
    let env = json!({"type":"string","const":services.env});
    let request = json!({"type":"string","minLength":1,"maxLength":256});
    let message = json!({"type":"string","minLength":1,"maxLength":120000});
    batch::register(install, &services.env);
    if services.attachments.is_some() {
        files::register(install);
    }
    if services.dispatcher.scheduled().is_some() {
        tasks::register(install, &services.env);
    }
    let model = json!({"type":"object","additionalProperties":false,"required":["instanceId","model"],
    "properties":{"instanceId":id,"model":id,"options":{"type":"array","items":{
        "type":"object","required":["id","value"],"additionalProperties":false,
        "properties":{"id":id,"value":{"anyOf":[id,{"type":"boolean"}]}}
    }}}});
    install(
        "coop_thread_organize",
        json!({"environmentId":env,"threadId":id,
        "action":{"type":"string","enum":["pin","unpin","snooze","unsnooze","settle","unsettle","archive","unarchive"]},
        "snoozedUntil":{"type":"string","format":"date-time","maxLength":40}}),
        &["action"],
    );
    install(
        "coop_thread_configure",
        json!({"environmentId":env,"threadId":id,"modelSelection":model}),
        &[],
    );
    install(
        "coop_thread_interrupt",
        json!({"environmentId":env,"threadId":id,"runId":id}),
        &["threadId"],
    );
    install(
        "coop_thread_wait",
        json!({"environmentId":env,"threadId":id,"runId":id,
        "timeoutMs":{"type":"integer","minimum":0}}),
        &["threadId"],
    );
    install(
        "coop_thread_send",
        json!({"environmentId":env,"threadId":id,"message":message,
        "mode":{"type":"string","enum":["auto","queue"]},"freshContext":{"type":"boolean"},
        "clientRequestId":request}),
        &["threadId", "message"],
    );
    install(
        "coop_thread_launch",
        json!({"environmentId":env,"projectId":id,
        "title":{"type":"string","minLength":1,"maxLength":512},"modelSelection":model,
        "runtimeMode":{"type":"string","enum":["approval-required","auto-accept-edits","auto","full-access"]},
        "interactionMode":{"type":"string","enum":["default","plan"]},
        "workspaceStrategy":{"type":"object","additionalProperties":false,"required":["type"],
            "properties":{"type":{"type":"string","const":"root"}}},
        "message":message,"clientRequestId":request}),
        &["title"],
    );
    install(
        "coop_thread_transfer",
        json!({"environmentId":env,"threadId":id,
        "action":{"type":"string","enum":["status"]}}),
        &["action"],
    );
    install(
        "coop_project_delete",
        json!({"environmentId":env,"projectId":id,
        "force":{"type":"boolean","const":false}}),
        &["projectId"],
    );
    install(
        "coop_project_clone",
        json!({"environmentId":env,
            "provider":{"type":"string","const":"github"},"protocol":{"type":"string","enum":["https","auto"]},
            "repository":{"type":"string","minLength":3,"maxLength":160},
            "remoteUrl":{"type":"string","minLength":1,"maxLength":256},
            "destinationPath":{"type":"string","minLength":1,"description":"New folder name or absolute child of the managed projects directory."}
        }),
        &["destinationPath"],
    );
    install("coop_worktree_status", json!({}), &[]);
    install(
        "coop_worktree_handoff",
        json!({"branch":id,"baseRef":id,"startFromOrigin":{"type":"boolean"},
        "runSetupScript":{"type":"boolean"},"continuationPrompt":message}),
        &["branch"],
    );
    install(
        "coop_worktree_list",
        json!({"environmentId":env,"threadId":id,
        "query":{"type":"string","maxLength":256},"cursor":{"type":"integer","minimum":0},
        "limit":{"type":"integer","minimum":1,"maximum":200},
        "refKind":{"type":"string","enum":["all","local","remote"]},
        "includeMatchingRemoteRefs":{"type":"boolean"}}),
        &[],
    );
}

pub(super) async fn call(
    services: &Services,
    scope: &McpInvocationScope,
    name: &str,
    args: &Value,
) -> Option<ResultValue> {
    if !matches!(
        name,
        "coop_thread_organize"
            | "create_threads"
            | "coop_thread_send_attachments"
            | "schedule_task"
            | "delete_scheduled_task"
            | "run_scheduled_task_now"
            | "coop_thread_configure"
            | "coop_thread_interrupt"
            | "coop_thread_wait"
            | "coop_thread_send"
            | "coop_thread_launch"
            | "coop_thread_transfer"
            | "coop_project_delete"
            | "coop_project_clone"
            | "coop_worktree_status"
            | "coop_worktree_handoff"
            | "coop_worktree_list"
    ) {
        return None;
    }
    let name = coop_mcp::find_builtin_tool(name)?.name;
    if scope.environment_id != services.env
        || scope.session_key().trim().is_empty()
        || !scope
            .capabilities
            .contains(&coop_mcp::McpCapability::Orchestration)
        || args
            .get("environmentId")
            .is_some_and(|v| v != &services.env)
        || scope.authorize_tool_call(name).is_err()
        || scope.is_read_only_leaf()
        || scope.client.as_ref().is_some_and(|c| c.linked)
    {
        return Some(Err(denied()));
    }
    let Some(shell) = services.shell.clone() else {
        return Some(Err(denied()));
    };
    if name == "coop_thread_wait" {
        return Some(runs::wait(shell, scope, args).await);
    }
    if name == "coop_worktree_handoff" {
        let scope = scope.clone();
        let input = args.clone();
        return Some(
            tokio::spawn(async move { handoff::perform(&shell, &scope, &input).await })
                .await
                .unwrap_or_else(|_| Err(denied())),
        );
    }
    if name == "coop_thread_send_attachments" {
        return Some(files::send(services, scope, args).await);
    }
    if matches!(
        name,
        "schedule_task" | "delete_scheduled_task" | "run_scheduled_task_now"
    ) {
        return Some(tasks::call(services, scope, name, args).await);
    }
    let scope = scope.clone();
    let input = args.clone();
    let result = tokio::task::spawn_blocking(move || execute(&shell, &scope, name, &input))
        .await
        .unwrap_or_else(|_| Err(invalid("Thread service unavailable.")));
    Some(match (name, result) {
        ("coop_worktree_list", Ok(workspace)) => refs::list(&workspace, args).await,
        ("coop_project_clone", Ok(plan)) => refs::clone_repository(&plan).await,
        (_, result) => result,
    })
}

fn field<'a>(value: &'a Value, key: &str) -> Result<&'a str, McpError> {
    value[key]
        .as_str()
        .filter(|s| !s.is_empty() && s.trim() == *s && !s.chars().any(char::is_control))
        .ok_or_else(|| invalid("Expected a non-empty identifier."))
}

// Use the indexed row even for archived threads, without hydrating message history.
fn thread(shell: &ShellStore, id: &str) -> ResultValue {
    let raw: String = shell.sqlite().read(|db| {
        Ok(db.query_row("SELECT json_set(payload_json,'$.id',thread_id,'$.projectId',project_id,
            '$.providerInstanceId',coalesce(provider_instance_id,default_provider),
            '$.runtimeMode',runtime_mode,'$.interactionMode',interaction_mode,'$.archivedAt',archived_at)
            FROM orchestration_v2_projection_threads WHERE thread_id=?1 AND deleted_at IS NULL",
            [id], |row| row.get(0))?)
    }).map_err(|_| invalid("Thread unavailable."))?;
    serde_json::from_str(&raw).map_err(|_| invalid("Invalid thread projection."))
}

fn project(shell: &ShellStore, id: &str) -> ResultValue {
    let snapshot = crate::projection_sql_shell::load_projects_snapshot(shell.sqlite())
        .map_err(|_| invalid("Project service unavailable."))?;
    snapshot["projects"]
        .as_array()
        .and_then(|projects| projects.iter().find(|p| p["id"] == id))
        .cloned()
        .ok_or_else(|| invalid("Project unavailable."))
}

fn caller(shell: &ShellStore, scope: &McpInvocationScope) -> ResultValue {
    let Some(token) = &scope.thread else {
        let client = scope.client.as_ref().ok_or_else(denied)?;
        return Ok(
            json!({"runtimeMode":client.narrowed_runtime_mode.as_deref().unwrap_or("approval-required"),
            "interactionMode":client.narrowed_interaction_mode.as_deref().unwrap_or("default")}),
        );
    };
    let row = thread(shell, &token.thread_id)?;
    if token.provider_session_id.trim().is_empty()
        || token.provider_instance_id.trim().is_empty()
        || row["providerInstanceId"] != token.provider_instance_id
        || !row["archivedAt"].is_null()
        || !runs::active(shell, &token.thread_id)?
            .is_some_and(|r| r["provider"] == token.provider_instance_id)
    {
        return Err(denied());
    }
    Ok(row)
}

fn within_limit(caller: &Value, target: &Value) -> Result<(), McpError> {
    let modes = |row: &Value| -> Result<_, McpError> {
        Ok((
            serde_json::from_value::<RuntimeMode>(row["runtimeMode"].clone())
                .map_err(|_| denied())?,
            serde_json::from_value::<InteractionMode>(row["interactionMode"].clone())
                .map_err(|_| denied())?,
        ))
    };
    let (ceiling, interaction) = modes(caller)?;
    let (requested, mode) = modes(target)?;
    if requested > ceiling
        || (interaction == InteractionMode::Plan && mode != InteractionMode::Plan)
    {
        return Err(denied());
    }
    Ok(())
}

fn execute(
    shell: &ShellStore,
    scope: &McpInvocationScope,
    name: &str,
    args: &Value,
) -> ResultValue {
    let actor = caller(shell, scope)?;
    match name {
        "create_threads" => return batch::create(shell, scope, &actor, args),
        "coop_project_delete" | "coop_project_clone" => {
            if actor["runtimeMode"] != "full-access"
                || actor["interactionMode"] != "default"
                || args["force"] == true
            {
                return Err(denied());
            }
            if name == "coop_project_clone" {
                return refs::clone_plan(shell.home_dir(), args);
            }
            let id = field(args, "projectId")?;
            let row = project(shell, id)?;
            let root_str = field(&row, "workspaceRoot")?;
            let path = std::path::Path::new(root_str);
            let scratch = shell.home_dir().join("scratch");
            if id == "proj_scratch"
                || crate::workspace_roots::is_scratch_project_root(shell.home_dir(), root_str)
                || crate::workspace_roots::same_path(path, &scratch)
            {
                return Err(denied());
            }
            return shell
                .mutate_project(&json!({"type":"project.delete","projectId":id,
                "commandId":format!("mcp:delete:{}",random_hex(16))}))
                .map_err(|_| invalid("Could not delete project. The project must be empty."));
        }
        "coop_thread_launch" => return runs::launch(shell, scope, &actor, args),
        "coop_worktree_status" => {
            let id = field(&actor, "projectId")?;
            let project = project(shell, id)?;
            let settings = SettingsStore::open(shell.home_dir()).snapshot();
            let start = settings["projectSettingsOverrides"][id]["newWorktreesStartFromOrigin"]
                .as_bool()
                .or_else(|| settings["newWorktreesStartFromOrigin"].as_bool())
                .ok_or_else(denied)?;
            return Ok(
                json!({"attached":!actor["worktreePath"].is_null(),"worktreePath":actor["worktreePath"],
                "branch":actor["branch"],"projectWorkspaceRoot":field(&project,"workspaceRoot")?,
                "defaultStartFromOrigin":start}),
            );
        }
        _ => {}
    }
    let id = if args.get("threadId").is_some() {
        field(args, "threadId")?
    } else {
        field(&actor, "id")?
    };
    let other;
    let target = if actor["id"] == id {
        &actor
    } else {
        other = thread(shell, id)?;
        &other
    };
    within_limit(&actor, target)?;
    let mut cmd = json!({"commandId":format!("mcp:thread:{}",random_hex(16)),"threadId":id});
    match name {
        "coop_thread_organize" => {
            let action = field(args, "action")?;
            cmd["type"] = match action {
                "snooze" => {
                    let until = field(args, "snoozedUntil")?;
                    let valid = shell
                        .sqlite()
                        .read(|db| {
                            Ok(db.query_row(
                        "SELECT coalesce(strftime('%Y-%m-%dT%H:%M:%S',?1) = substr(?1,1,19),0)",
                        [until],|row|row.get::<_,bool>(0))?)
                        })
                        .map_err(|_| invalid("Invalid snooze time."))?;
                    if !valid || !until.ends_with('Z') {
                        return Err(invalid("Expected an ISO UTC snooze time."));
                    }
                    cmd["snoozedUntil"] = json!(until);
                    json!("thread.snooze")
                }
                "pin" | "unpin" | "unsnooze" | "settle" | "unsettle" | "archive" | "unarchive" => {
                    json!(format!("thread.{action}"))
                }
                _ => return Err(invalid("Unsupported organization action.")),
            };
        }
        "coop_thread_configure" => {
            let Some(model) = args.get("modelSelection") else {
                return Ok(
                    json!({"threadId":id,"modelSelection":target["modelSelection"],
                    "runtimeMode":target["runtimeMode"],"interactionMode":target["interactionMode"]}),
                );
            };
            if field(model, "instanceId")? != field(target, "providerInstanceId")? {
                return Err(invalid("Switching providers is unavailable."));
            }
            let requested = field(model, "model")?;
            let mut selection = model.clone();
            crate::provider_option_sanitizer::sanitize_selection(
                shell.home_dir(),
                &SettingsStore::open(shell.home_dir()).snapshot(),
                &mut selection,
                Some(requested),
                model.get("options").is_some(),
                true,
            )
            .map_err(|msg| invalid(&msg))?;
            cmd["type"] = json!("thread.model-selection.set");
            cmd["modelSelection"] = selection;
            let mut receipt = shell
                .dispatch_with_resolved_model(&cmd)
                .map_err(|_| invalid("Thread command rejected."))?;
            receipt["modelSelection"] = cmd["modelSelection"].take();
            return Ok(receipt);
        }
        "coop_thread_interrupt" => return runs::interrupt(shell, id, args),
        "coop_thread_send" => return runs::send(shell, scope, target, args),
        "coop_worktree_list" => {
            let project = project(shell, field(target, "projectId")?)?;
            return Ok(
                json!({"root":field(&project,"workspaceRoot")?, "worktreePath":target["worktreePath"]}),
            );
        }
        "coop_thread_transfer" if args["action"] == "status" => {
            let transfers = shell.sqlite().read(|db| {
                let mut stmt = db.prepare("SELECT context_transfer_id, source_thread_id, target_thread_id, status
                    FROM orchestration_v2_projection_context_transfers WHERE source_thread_id=?1 OR target_thread_id=?1 ORDER BY rowid")?;
                let rows = stmt.query_map([id], |r| Ok(json!({"id":r.get::<_,String>(0)?,
                    "sourceThreadId":r.get::<_,String>(1)?,"targetThreadId":r.get::<_,String>(2)?,
                    "status":r.get::<_,String>(3)?})))?;
                Ok(rows.collect::<Result<Vec<_>,_>>()?)
            }).map_err(|_| invalid("Transfer status unavailable."))?;
            return Ok(json!({"transfers":transfers}));
        }
        _ => return Err(denied()),
    }
    shell
        .dispatch_command(&cmd)
        .map_err(|_| invalid("Thread command rejected."))
}
