//! MCP commands backed by the local orchestration store.
use std::sync::Arc;

use crate::{random_hex, ws_rpc_shell_store::ShellStore};
use coop_mcp::{McpError, McpInvocationScope, McpThreadScope};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};

use super::{ResultValue, Services, denied, invalid};

#[cfg(test)]
pub(crate) mod delegation;
#[cfg(not(test))]
mod delegation;
mod plan;
pub(crate) use plan::durations as plan_durations;
mod queue;
mod scheduled;
mod tasks;
#[cfg(test)]
mod tests;

pub(super) fn register(services: &Arc<Services>, install: &impl Fn(&str, Value, &[&str])) {
    if services.shell.is_none() || services.dispatcher.projects().is_none() {
        return;
    }
    let id = json!({"type":"string","minLength":1});
    let env = json!({"type":"string","const":services.env});
    install(
        "coop_queue",
        json!({
            "action":{"type":"string","enum":["list","read","edit","cancel","reorder"]},
            "threadId":id,"environmentId":env,"queuedRunId":id,
            "beforeRunId":{"anyOf":[id,{"type":"null"}]},
            "text":{"type":"string","minLength":1,"maxLength":100000},
            "cursor":{"type":"integer","minimum":0},
            "limit":{"type":"integer","minimum":1,"maximum":100}
        }),
        &["action"],
    );
    install(
        "task_plan",
        json!({
            "mode":{"type":"string","enum":["replace","merge"]},
            "steps":{"type":"array","minItems":1,"items":{
                "type":"object","additionalProperties":false,"required":["title","status"],
                "properties":{"id":{"type":"string"},"title":id,"detail":{"type":"string"},
                "status":{"type":"string","enum":["pending","in_progress","completed","failed"]}}
            }}
        }),
        &["steps"],
    );
    install("task_status", json!({"taskId":id}), &["taskId"]);
    install(
        "task_wait",
        json!({"taskId":id, "timeoutMs":{"type":"integer","minimum":1,"maximum":tasks::MAX_TASK_WAIT_MS}}),
        &["taskId"],
    );
    install(
        "task_cancel",
        json!({"taskId":id,"reason":{"type":"string","maxLength":2_000},"clientRequestId":{"type":"string","minLength":1,"maxLength":256}}),
        &["taskId"],
    );
    delegation::register(install);
    install(
        "request_secret",
        json!({"label":id,"reason":id,"url":id,"placeholder":id,
        "delivery":{"enum":["secretRef","file"]},"timeoutMs":{"type":"integer","minimum":1000,"maximum":3600000},
        "value":{"type":"string","minLength":1,"maxLength":65536}}),
        &["label", "reason"],
    );
    if services.dispatcher.scheduled().is_some() {
        install(
            "list_scheduled_tasks",
            json!({"projectId":id,"scheduledTaskId":id}),
            &[],
        );
    }
}

pub(super) async fn call(
    services: &Services,
    scope: &McpInvocationScope,
    name: &str,
    args: &Value,
) -> Option<ResultValue> {
    match name {
        "delegate_task"
        | "request_secret"
        | "coop_child_approval"
        | "coop_pending_request"
        | "coop_queue"
        | "task_plan"
        | "task_status"
        | "task_wait"
        | "task_cancel"
        | "list_scheduled_tasks" => Some(execute(services, scope, name, args).await),
        _ => None,
    }
}

fn required<'a>(args: &'a Value, key: &str) -> Result<&'a str, McpError> {
    args[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| invalid(&format!("Missing {key}.")))
}

const LIVE_RUN: &str = "SELECT r.payload_json FROM orchestration_v2_projection_threads t
   JOIN orchestration_v2_projection_runs r ON r.thread_id=t.thread_id
   WHERE t.thread_id=?1 AND t.deleted_at IS NULL AND t.archived_at IS NULL
     AND coalesce(t.provider_instance_id,json_extract(t.payload_json,'$.providerInstanceId'),t.default_provider)=?2
     AND r.status IN ('starting','running','waiting','preparing')
   ORDER BY r.ordinal DESC LIMIT 1";

fn live_run(shell: &ShellStore, caller: &McpThreadScope) -> ResultValue {
    let run = shell
        .sqlite()
        .read(|db| {
            Ok(db
                .query_row(
                    LIVE_RUN,
                    [&caller.thread_id, &caller.provider_instance_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?)
        })
        .map_err(|_| denied())?;
    let run: Value = serde_json::from_str(&run.ok_or_else(denied)?).map_err(|_| denied())?;
    if run["threadId"] != caller.thread_id
        || run["providerInstanceId"] != caller.provider_instance_id
        || caller.provider_instance_id.trim().is_empty()
        || caller.thread_id.trim().is_empty()
        || caller.thread_id.trim() != caller.thread_id
        || caller.provider_session_id.trim().is_empty()
        || !run["id"].is_string()
    {
        return Err(denied());
    }
    Ok(run)
}

async fn execute(
    services: &Services,
    scope: &McpInvocationScope,
    name: &str,
    args: &Value,
) -> ResultValue {
    let shell = services.shell.as_ref().ok_or_else(denied)?;
    if scope.environment_id != services.env
        || scope.authorize_tool_call(name).is_err()
        || scope.client.as_ref().is_some_and(|c| c.linked)
        || args
            .get("environmentId")
            .is_some_and(|env| env != &services.env)
    {
        return Err(denied());
    }
    if name == "task_plan" {
        return plan::publish(shell, scope.thread.as_ref().ok_or_else(denied)?, args).await;
    }
    if name == "request_secret" {
        let caller = scope.thread.as_ref().ok_or_else(denied)?;
        let thread = services.require_live_caller_thread(scope).await?;
        if caller.read_only || thread["interactionMode"] != "default" {
            return Err(denied());
        }
        required(args, "label")?;
        required(args, "reason")?;
        let run = live_run(shell, caller)?;
        return shell
            .secret_requests
            .request(shell, &run, args)
            .await
            .map_err(|_| invalid("Secret request unavailable."));
    }
    if let Some(caller) = &scope.thread {
        live_run(shell, caller)?;
    }
    if matches!(
        name,
        "delegate_task" | "coop_child_approval" | "coop_pending_request"
    ) {
        return delegation::call(services, shell, scope, name, args).await;
    }
    if name == "list_scheduled_tasks" {
        return scheduled::list(shell, scope, args);
    }
    if name == "task_cancel" {
        return tasks::cancel::subtree(services, scope, args).await;
    }
    if name == "task_status" {
        return tasks::handle(services, scope, required(args, "taskId")?).await;
    }
    if name == "task_wait" {
        return tasks::wait(
            services,
            scope,
            required(args, "taskId")?,
            args.get("timeoutMs"),
            tasks::MAX_TASK_WAIT_MS,
        )
        .await;
    }
    let tid = match args.get("threadId") {
        None if name == "coop_queue" => {
            scope.thread.as_ref().ok_or_else(denied)?.thread_id.as_str()
        }
        _ => required(args, "threadId")?,
    };
    if tid != tid.trim() {
        return Err(denied());
    }
    match name {
        "coop_queue" if matches!(args["action"].as_str(), Some("list" | "read")) => {
            queue::read(shell, tid, args)
        }
        "coop_queue" => {
            services.require_writes_thread(scope, tid).await?;
            queue::write(shell, tid, args)
        }
        _ => Err(denied()),
    }
}
