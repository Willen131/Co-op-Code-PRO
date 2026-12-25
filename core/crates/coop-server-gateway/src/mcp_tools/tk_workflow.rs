//! Resolve native task identities at the thread boundary. A background mark may precede the app run.
use super::{ResultValue, Services, denied, invalid};
use crate::{GatewayError, ws_rpc_shell_store::ShellStore};
use coop_mcp::{McpCapability, McpError, McpInvocationScope};
use serde_json::{Value, json};
use std::sync::Arc;

const WAIT: &str = "coop_background_wait";
const STOP: &str = "coop_workflow_stop";

pub(super) fn register(services: &Arc<Services>, install: &impl Fn(&str, Value, &[&str])) {
    if services.shell.is_none() {
        return;
    }
    install(
        WAIT,
        json!({"taskIds":{"type":"array","minItems":1,"maxItems":20,"items":{"type":"string","minLength":1}},
        "waiting":{"type":"boolean"}}),
        &["taskIds"],
    );
    install(
        STOP,
        json!({"threadId":{"type":"string","minLength":1},"subagentId":{"type":"string","minLength":1},
        "environmentId":{"type":"string","const":services.env}}),
        &["threadId", "subagentId"],
    );
}

fn failure(name: &str, reason: &str) -> McpError {
    match reason {
        "not-running" | "unsupported" | "unmatched" | "invalid_request" => invalid(reason),
        _ => McpError::ToolFailed {
            name: name.into(),
            message: reason.into(),
        },
    }
}

fn field<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args[key]
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty())
}

pub(crate) async fn stop_workflow(
    shell: &ShellStore,
    payload: &Value,
) -> Result<Value, GatewayError> {
    let bad = || GatewayError::BadRequest {
        reason: "Expected threadId and subagentId.".into(),
    };
    let thread = field(payload, "threadId").ok_or_else(bad)?;
    let task = field(payload, "subagentId").ok_or_else(bad)?;
    shell
        .claude_tasks
        .stop_workflow(shell.sqlite(), thread, task, None)
        .await
        .map_err(|reason| match reason {
            "not-running" | "unsupported" => GatewayError::BadRequest {
                reason: reason.into(),
            },
            _ => GatewayError::ServiceUnavailable {
                reason: reason.into(),
            },
        })?;
    Ok(Value::Null)
}

pub(super) async fn call(
    services: &Services,
    scope: &McpInvocationScope,
    name: &str,
    args: &Value,
) -> Option<ResultValue> {
    if !matches!(name, WAIT | STOP) {
        return None;
    }
    Some(dispatch(services, scope, name, args).await)
}

async fn dispatch(
    services: &Services,
    scope: &McpInvocationScope,
    name: &str,
    args: &Value,
) -> ResultValue {
    services.require_capability(scope, McpCapability::Orchestration)?;
    let shell = services.shell.as_ref().ok_or_else(denied)?;
    if name == WAIT {
        let caller = services.require_thread_scope(scope)?;
        let ids = args["taskIds"]
            .as_array()
            .filter(|v| (1..=20).contains(&v.len()))
            .ok_or_else(|| invalid("Expected one to twenty task IDs."))?
            .iter()
            .map(|id| {
                id.as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .ok_or_else(|| invalid("Invalid task ID."))
            })
            .collect::<Result<Vec<_>, _>>()?;
        return shell
            .claude_tasks
            .await_background_tasks(
                shell.sqlite(),
                &caller.thread_id,
                &caller.provider_session_id,
                &caller.provider_instance_id,
                &ids,
                args["waiting"].as_bool().unwrap_or(true),
            )
            .await
            .map_err(|why| failure(WAIT, why));
    }
    let thread = field(args, "threadId").ok_or_else(|| invalid("Missing threadId."))?;
    let task = field(args, "subagentId").ok_or_else(|| invalid("Missing subagentId."))?;
    let target = services.require_writes_thread(scope, thread).await?;
    let modes = (
        field(&target, "runtimeMode").ok_or_else(denied)?,
        field(&target, "interactionMode").ok_or_else(denied)?,
    );
    shell
        .claude_tasks
        .stop_workflow(shell.sqlite(), thread, task, Some(modes))
        .await
        .map_err(|why| failure(STOP, why))?;
    Ok(json!({}))
}
