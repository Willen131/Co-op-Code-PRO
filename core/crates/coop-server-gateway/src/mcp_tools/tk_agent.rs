//! Host-owned output references, bounded public HTTP reads and live caller execution.
use super::{ResultValue, Services, denied, invalid};
use coop_mcp::{McpError, McpInvocationScope};
use coop_primitives::ThreadId;
use coop_server_runtime::provider_execution::{
    ExpandCallerScope, ExpandRefInput, OutputDietStore, StoreAndFoldInput,
};
use serde_json::{Value, json};
use std::sync::Arc;

mod capabilities;
mod exec;
#[cfg(test)]
mod tests;
mod web;

pub(super) fn register(services: &Arc<Services>, install: &impl Fn(&str, Value, &[&str])) {
    let string = json!({"type":"string","minLength":1});
    let integer = json!({"type":"integer"});
    install(
        "coop_web_fetch",
        json!({"url":string,"maxChars":integer,"offset":{"type":"integer","minimum":0}}),
        &["url"],
    );
    if services.shell.is_some() {
        install(
            "coop_expand_ref",
            json!({"refId":string,"startLine":integer,"endLine":integer,"grep":{"type":"string"},
                "maxChars":{"type":"integer","minimum":256,"maximum":32000},
                "byteOffset":{"type":"integer","minimum":0},
                "maxBytes":{"type":"integer","minimum":1,"maximum":32000}}),
            &["refId"],
        );
        install(
            "coop_smart_exec",
            json!({"command":string,"cwd":{"type":"string"},"timeoutMs":integer}),
            &["command"],
        );
        if services.dispatcher.settings().is_some() {
            install(
                "orchestrator_capabilities",
                json!({"search":{"type":"string"}}),
                &[],
            );
        }
    }
}

pub(super) async fn fetch_public(url: &str) -> Result<String, McpError> {
    let result = web::fetch(url, 32000, 0).await?;
    if !matches!(result["status"].as_u64(), Some(200..=299)) {
        return Err(invalid("Public HTTP request failed."));
    }
    result["content"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(denied)
}

pub(super) async fn call(
    services: &Services,
    scope: &McpInvocationScope,
    name: &str,
    args: &Value,
) -> Option<ResultValue> {
    if scope.environment_id != services.env
        || scope.authorize_tool_call(name).is_err()
        || args
            .get("environmentId")
            .is_some_and(|e| e != &services.env)
        || scope.client.as_ref().is_some_and(|c| c.linked)
    {
        return Some(Err(denied()));
    }
    Some(match name {
        "coop_web_fetch" => {
            web::fetch(
                args["url"].as_str().unwrap_or_default(),
                args["maxChars"].as_i64().unwrap_or(16000).clamp(1, 32000) as usize,
                args["offset"].as_u64().unwrap_or_default() as usize,
            )
            .await
        }
        "orchestrator_capabilities" => capabilities::list(services, scope, args).await,
        "coop_expand_ref" | "coop_smart_exec" => {
            let Some(caller) = scope.thread.as_ref() else {
                return Some(Err(denied()));
            };
            let Ok(id) = ThreadId::new(&caller.thread_id) else {
                return Some(Err(denied()));
            };
            if name == "coop_expand_ref" {
                let Some(shell) = services.shell.as_ref() else {
                    return Some(Err(denied()));
                };
                expand(&services.diet, id, args, |owner| {
                    let parent:String=shell.sqlite().read(|db|Ok(db.query_row(
                        "SELECT json_extract(payload_json,'$.lineage.parentThreadId')
                           FROM orchestration_v2_projection_threads WHERE thread_id=?1 AND deleted_at IS NULL",
                        [owner.as_str()],|r|r.get(0))?)).ok()?;
                    ThreadId::new(parent).ok()
                })
            } else if scope.is_read_only_leaf() {
                Err(denied())
            } else {
                exec::run(services, caller, id, args).await
            }
        }
        _ => return None,
    })
}

fn expand(
    diet: &OutputDietStore,
    id: ThreadId,
    args: &Value,
    parent_of: impl FnMut(&ThreadId) -> Option<ThreadId>,
) -> ResultValue {
    let line = |key: &str| args[key].as_i64().map(|n| n.max(1) as usize);
    if args.get("byteOffset").is_some() || args.get("maxBytes").is_some() {
        if ["startLine", "endLine", "grep", "maxChars"].iter().any(|k| args.get(k).is_some()) {
            return Err(invalid("Byte pages cannot be combined with line options."));
        }
        let page = diet.expand_bytes(
            args["refId"].as_str().ok_or_else(denied)?,
            &ExpandCallerScope::Thread(id),
            args["byteOffset"].as_u64().unwrap_or_default() as usize,
            args["maxBytes"].as_u64().unwrap_or(8000) as usize,
            parent_of,
        ).map_err(|_| invalid("Invalid reference, UTF-8 offset or byte budget."))?;
        return Ok(serde_json::to_value(page)?);
    }
    let found = diet
        .expand_ref(
            &ExpandRefInput {
                ref_id: args["refId"].as_str().ok_or_else(denied)?,
                caller: ExpandCallerScope::Thread(id),
                start_line: line("startLine"),
                end_line: line("endLine"),
                grep: args["grep"].as_str(),
                max_chars: line("maxChars"),
            },
            parent_of,
        )
        .map_err(|_| invalid("Unknown or inaccessible output reference."))?;
    Ok(
        json!({"refId":found.ref_id,"totalLines":found.total_lines,"startLine":found.start_line,
        "endLine":found.end_line,"clamped":found.clamped,"truncated":found.truncated || found.clamped,"text":found.text}),
    )
}
