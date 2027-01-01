//! External MCP tools
//! Client scopes only
use crate::{GatewayState, ws_rpc_shell_store::ShellStore};
use coop_mcp::{McpError, McpInvocationScope};
use serde_json::Value;
use std::{path::PathBuf, sync::Arc};
pub mod auth;
pub mod control;
mod direct;
pub(crate) mod grants;
pub(crate) mod provider_selection;
pub mod router;
pub mod telemetry;
mod tools_direct_edit;
mod tools_direct_exec;
mod tools_direct_session;
pub mod tools_dispatch;
mod tools_thread_inspect;
pub mod tools_watch;
pub mod tools_workspace;
pub(crate) use direct::DirectSessionRegistry;
pub(crate) use tools_workspace::capabilities::sanitize_preset;

pub struct ExternalMcpConfig {
    pub enabled: bool,
    pub port: u16,
    pub static_bearer_token: Option<String>,
    pub allowed_roots: Vec<PathBuf>,
    pub default_runtime_mode: String,
}
impl Default for ExternalMcpConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            port: 3774,
            static_bearer_token: None,
            allowed_roots: vec![],
            default_runtime_mode: "approval-required".into(),
        }
    }
}
pub struct ExternalMcpContext {
    pub env_id: String,
    pub state: Arc<GatewayState>,
    pub shell: Arc<ShellStore>,
    pub diet: coop_server_runtime::provider_execution::OutputDietStore,
    pub config: Arc<ExternalMcpConfig>,
    pub access: parking_lot::RwLock<WorkspaceAccess>,
    pub telemetry: Arc<telemetry::ExternalMcpTelemetry>,
}

#[derive(Clone, Default)]
pub struct WorkspaceAccess {
    pub include_folders: bool,
    pub folders: Vec<PathBuf>,
}
type ResultValue = Result<Value, McpError>;
fn error(e: impl ToString) -> McpError {
    McpError::InvalidRequest {
        reason: e.to_string(),
    }
}
type Call = for<'a> fn(
    &'a Arc<ExternalMcpContext>,
    &'a McpInvocationScope,
    Value,
) -> coop_mcp::registry::BoxFuture<'a, ResultValue>;
struct Tool {
    name: &'static str,
    description: &'static str,
    schema: Value,
    write: bool,
    call: Call,
}

use coop_mcp::{McpCapability, McpServerRouter, McpToolContext, McpToolHandler};
use serde_json::json;

fn can_operate(scope: &McpInvocationScope) -> bool {
    scope.client.as_ref().is_some_and(|client| {
        client.scopes.iter().any(|s| s == "orchestration:operate")
            && client.narrowed_interaction_mode.as_deref() == Some("default")
            && client.narrowed_runtime_mode.is_some()
    })
}

struct Handler {
    ctx: Arc<ExternalMcpContext>,
    tool: Tool,
}

fn register(router: &McpServerRouter, ctx: &Arc<ExternalMcpContext>) {
    for tool in tools_workspace::tools()
        .into_iter()
        .chain(tools_dispatch::tools())
        .chain(tools_watch::tools())
        .chain(tools_direct_session::tools())
        .chain(tools_direct_edit::tools())
        .chain(tools_direct_exec::tools())
        .chain(tools_thread_inspect::tools())
    {
        router.register_tool(Arc::new(Handler {
            ctx: ctx.clone(),
            tool,
        }));
    }
}

impl McpToolHandler for Handler {
    fn name(&self) -> &str {
        self.tool.name
    }
    fn description(&self) -> &str {
        self.tool.description
    }
    fn input_schema(&self) -> Value {
        self.tool.schema.clone()
    }
    fn annotations(&self) -> Option<Value> {
        let read = matches!(
            self.tool.name,
            "coop_list_capabilities"
                | "coop_read_workspace"
                | "coop_watch_thread"
                | "coop_thread_diff"
                | "coop_read_thread"
        );
        Some(
            json!({"readOnlyHint":read,"destructiveHint":!read && self.tool.name != "coop_select_workspace"}),
        )
    }

    fn http_forbidden(&self) -> bool {
        self.tool.name.starts_with("coop_direct_") || self.tool.name == "coop_resolve_prompt"
    }

    fn on_denied(&self) {
        self.ctx.telemetry.record(
            self.tool.name,
            String::new(),
            std::time::Duration::ZERO,
            &Err(McpError::Forbidden {
                reason: "Tool unavailable for this caller".into(),
            }),
        );
    }

    fn available(&self, scope: &McpInvocationScope) -> bool {
        scope.environment_id == self.ctx.env_id
            && scope.thread.is_none()
            && scope.capabilities.contains(&McpCapability::Orchestration)
            && scope.client.as_ref().is_some_and(|client| {
                !client.linked
                    && !client.subject.trim().is_empty()
                    && client.scopes.iter().any(|s| s == "orchestration:read")
                    && (!self.tool.write || can_operate(scope))
            })
    }

    fn call<'a>(
        &'a self,
        ctx: &'a McpToolContext,
        args: Value,
    ) -> coop_mcp::registry::BoxFuture<'a, ResultValue> {
        Box::pin(async move {
            let started = std::time::Instant::now();
            let summary = telemetry::summary(&args);
            let result = async {
                if !args.is_object() {
                    return Err(error("Expected an arguments object"));
                }
                let _start = if self.tool.name == "coop_direct_session"
                    && matches!(args["action"].as_str(), Some("start" | "resume"))
                {
                    let guard = self.ctx.shell.direct.starts.read().await;
                    if !grants::active_namespace(&self.ctx, &ctx.scope.request_namespace) {
                        return Err(direct::denied());
                    }
                    Some(guard)
                } else {
                    None
                };
                let session = match self.tool.name {
                    "coop_direct_edit" | "coop_direct_exec" => {
                        args["threadId"].as_str().and_then(|id| {
                            self.ctx
                                .shell
                                .direct
                                .owned_session(id, &ctx.scope.request_namespace)
                        })
                    }
                    _ => None,
                };
                let mut value = (self.tool.call)(&self.ctx, &ctx.scope, args)
                    .await
                    .map_err(|e| {
                        if e.to_string().len() > 2048 {
                            error("Request failed")
                        } else {
                            e
                        }
                    })?;
                if let Some(session) = session {
                    tools_thread_inspect::attach_pending(&self.ctx, &session, &mut value);
                }
                render(value)
            }
            .await;
            self.ctx
                .telemetry
                .record(self.tool.name, summary, started.elapsed(), &result);
            result
        })
    }
}

mod response;
use response::render;

fn thread(ctx: &ExternalMcpContext, id: &str) -> ResultValue {
    use crate::projection_sql_history::{BoundedQuery, load_bounded_thread_snapshot};
    let mut snapshot = load_bounded_thread_snapshot(
        ctx.shell.sqlite(),
        id,
        0,
        &BoundedQuery {
            compact_turn_items: true,
            ..Default::default()
        },
    )
    .map_err(error)?;
    let projection = snapshot["projection"].take();
    validate_thread(ctx, id, &projection)?;
    Ok(projection)
}

fn validate_thread(ctx: &ExternalMcpContext, id: &str, projection: &Value) -> Result<(), McpError> {
    use crate::ws_rpc_shell_store::registered_checkout;
    let row = &projection["thread"];
    if row["id"] != id || !row["deletedAt"].is_null() {
        return Err(error("Thread unavailable"));
    }
    let project_id = row["projectId"]
        .as_str()
        .ok_or_else(|| error("Thread unavailable"))?;
    let project = tools_workspace::project(ctx, &json!({"projectId":project_id}), false)?;
    if let Some(path) = row["worktreePath"].as_str() {
        let root = project["workspaceRoot"]
            .as_str()
            .ok_or_else(|| error("Project unavailable"))?;
        if !registered_checkout(ctx.shell.home_dir(), ctx.shell.sqlite(), root, path, id) {
            return Err(error("Unverified project worktree"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_thread_responses_preserve_the_plan_and_cursor() -> Result<(), McpError> {
        let plan = json!({"completed":1,"total":2,"steps":[
            {"step":"Check","status":"completed"},{"step":"Review","status":"in_progress"}]});
        let result =
            render(json!({"threadId":"t","plan":plan,"offset":7,"messages":["a".repeat(45000)]}))?;
        assert_eq!(result["structuredContent"]["plan"], plan);
        assert_eq!(result["structuredContent"]["nextOffset"], 7);
        assert!(serde_json::to_vec(&result)?.len() <= 31 * 1024);
        Ok(())
    }

    #[test]
    fn text_only_clients_receive_the_same_page_and_can_resume() -> Result<(), McpError> {
        let content = "界🦀\n\u{0001}\\\"".repeat(5200);
        let mut offset = 0;
        while offset < content.len() {
            let result = render(json!({
                "text": &content[offset..], "offset": offset, "totalBytes": content.len(),
                "nextOffset": null, "dietRef": "ref"
            }))?;
            let text = result["content"][0]["text"]
                .as_str()
                .ok_or_else(|| error("missing text"))?;
            let page: Value = serde_json::from_str(text)?;
            assert_eq!(page, result["structuredContent"]);
            assert_eq!(page["dietRef"], "ref");
            let chunk = page["text"].as_str().ok_or_else(|| error("missing page"))?;
            assert!(!chunk.is_empty());
            assert!(content[offset..].starts_with(chunk));
            offset += chunk.len();
            assert_eq!(
                page["nextOffset"],
                json!((offset < content.len()).then_some(offset))
            );
            assert!(serde_json::to_vec(&result)?.len() <= 30 * 1024);
        }
        assert_eq!(offset, content.len());
        Ok(())
    }

    #[test]
    fn output_budget_includes_escaped_json_and_multibyte_characters() -> Result<(), McpError> {
        for text in ["多语言🦀", "\u{0001}", "\"\\", "line\r\n"] {
            for size in [1, 1900, 9000, 40_000] {
                let value = json!({"text":text.repeat(size)});
                let result = render(value.clone())?;
                let text = result["content"][0]["text"]
                    .as_str()
                    .ok_or_else(|| error("missing text"))?;
                assert_eq!(
                    serde_json::from_str::<Value>(text)?,
                    result["structuredContent"]
                );
                let response = json!({"jsonrpc":"2.0","id":"\u{0001}".repeat(128),"result":result});
                assert!(serde_json::to_vec(&response)?.len() <= 31 * 1024);
                if size == 1 {
                    assert_eq!(result["structuredContent"], value);
                } else if size == 40_000 {
                    assert_eq!(result["structuredContent"]["truncated"], true);
                }
            }
        }
        Ok(())
    }
}
