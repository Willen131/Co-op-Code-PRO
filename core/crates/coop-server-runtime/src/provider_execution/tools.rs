//! Bind the turn sandbox and its host-only MCP bearer to the same persisted access.
use super::{Job, exec_error::ExecResult};
use coop_mcp::{McpHttpRequest, McpIssuedSession, McpServerRouter, McpSessionRequest};
use coop_primitives::{InteractionMode, RuntimeMode};
use serde_json::{Value, json};
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct TurnAccess {
    pub mode: RuntimeMode,
    pub interaction: InteractionMode,
    pub read_only: bool,
    // An approved plan exit cannot remove a persistent thread restriction.
    pub(super) tagged_read_only: bool,
    pub(super) subagent: bool,
}

impl TurnAccess {
    pub fn load(
        sink: &crate::EventSink,
        thread: &str,
        run: &str,
        instance: &str,
    ) -> Result<Self, crate::RuntimeError> {
        let (mode, interaction, metadata, subagent, runtime_limit, interaction_limit) = sink
            .kernel()
            .read(|db| {
                Ok(db.query_row(
                    "SELECT t.runtime_mode,t.interaction_mode,t.payload_json,
                     json_extract(r.payload_json,'$.delegatedTaskId') IS NOT NULL,
                     r.payload_json -> '$.presetRuntimeModeCeiling',
                     r.payload_json -> '$.presetInteractionModeCeiling'
                     FROM orchestration_v2_projection_threads t JOIN orchestration_v2_projection_runs r
                     ON t.thread_id=r.thread_id WHERE t.thread_id=?1 AND r.run_id=?2 AND t.archived_at IS NULL
                     AND t.deleted_at IS NULL AND r.status='starting' AND r.completed_at IS NULL
                     AND coalesce(nullif(t.provider_instance_id,''),json_extract(t.payload_json,'$.providerInstanceId'),t.default_provider)=?3
                     AND r.provider_instance_id=?3
                     AND (json_extract(r.payload_json,'$.presetReadOnly') IS NOT 1
                          OR (t.runtime_mode='approval-required' AND t.interaction_mode='plan'
                              AND EXISTS(SELECT 1 FROM json_each(t.payload_json,'$.tags')
                                         WHERE value IN ('coop:read-only','read-only'))))",
                    (thread, run, instance),
                    |row| Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, bool>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, Option<String>>(5)?,
                    )),
                )?)
            })
            .map_err(super::error)?;
        let mut mode: RuntimeMode = serde_json::from_value(json!(mode)).map_err(super::error)?;
        let mut interaction: InteractionMode =
            serde_json::from_value(json!(interaction)).map_err(super::error)?;
        // A queued preset cannot acquire later thread privileges. SQLite's ->
        // preserves explicit JSON null so malformed limits fail deserialization.
        if let Some(limit) = runtime_limit {
            mode = mode.clamp_ceiling(serde_json::from_str(&limit).map_err(super::error)?);
        }
        if let Some(limit) = interaction_limit {
            interaction = interaction.min(serde_json::from_str(&limit).map_err(super::error)?);
        }
        let metadata: Value = serde_json::from_str(&metadata).map_err(super::error)?;
        let tagged = metadata.get("tags").is_some_and(|tags| {
            tags.as_array().is_none_or(|a| {
                a.iter()
                    .any(|tag| tag.as_str().is_none_or(|s| matches!(s, "coop:read-only" | "read-only")))
            })
        });
        Ok(Self {
            mode,
            interaction,
            read_only: tagged || interaction == InteractionMode::Plan,
            tagged_read_only: tagged,
            subagent: subagent || metadata["lineage"]["relationshipToParent"] == "subagent",
        })
    }
}

pub(super) struct TurnTools {
    router: Arc<McpServerRouter>,
    pub(super) session: McpIssuedSession,
    definitions: Vec<Value>,
}

impl Drop for TurnTools {
    fn drop(&mut self) {
        self.router
            .sessions()
            .revoke_provider_session(&self.session.provider_session_id);
    }
}

impl TurnTools {
    pub(super) async fn open(job: &Job) -> ExecResult<Option<Self>> {
        let Some(router) = job.router.upgrade() else {
            return Ok(None);
        };
        let mut request = McpSessionRequest::new(
            &job.thread,
            job.run["providerInstanceId"]
                .as_str()
                .ok_or("Missing provider instance")?,
        );
        request.read_only = job.access.read_only;
        request.subagent = job.access.subagent;
        let groups = |field: &str| -> Vec<String> {
            if job.access.read_only {
                return Vec::new();
            }
            job.run[field]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        };
        let resolved_groups = coop_context_diet::resolve_prewarm_tool_groups_with_context(
            &groups("prewarmToolGroups"),
            &groups("presetPrewarmToolGroups"),
            job.context.as_ref(),
            &job.raw_text,
            job.access.read_only,
        );
        request.prewarmed_groups = resolved_groups
            .iter()
            .filter_map(|g| match g.as_str() {
                "browser" => Some(coop_mcp::McpExtensionGroup::Browser),
                "preview" => Some(coop_mcp::McpExtensionGroup::Preview),
                "devices" => Some(coop_mcp::McpExtensionGroup::Devices),
                _ => None,
            })
            .collect();
        let session = router.sessions().issue(request);
        let mut tools = Self {
            router,
            session,
            definitions: Vec::new(),
        };
        let mut result = tools
            .request("tools/list", json!({}))
            .await
            .ok_or("MCP tool discovery failed")?;
        let entries = result["tools"]
            .as_array_mut()
            .ok_or("Invalid MCP tool list")?;
        entries.retain(|entry| {
            entry["name"].as_str().is_some_and(|name| {
                tools.session.scope.authorize_tool_call(name).is_ok()
                    && (name != "coop_smart_exec"
                        || matches!(job.access.mode, RuntimeMode::Auto | RuntimeMode::FullAccess))
            })
        });
        tools.definitions = std::mem::take(entries);
        Ok((!tools.definitions.is_empty()).then_some(tools))
    }

    async fn request(&self, method: &str, params: Value) -> Option<Value> {
        let body =
            serde_json::to_vec(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
                .ok()?;
        let req = McpHttpRequest::new(&self.session.endpoint, body).with_header(
            "authorization",
            format!("Bearer {}", self.session.raw_token),
        );
        let mut reply = self.router.handle(&req).await.json_body()?;
        Some(reply.get_mut("result")?.take())
    }

    pub(super) fn definitions(&self) -> &[Value] {
        &self.definitions
    }

    pub(super) async fn invoke(&self, params: &Value) -> Value {
        let known = self.definitions.iter().any(|d| d["name"] == params["tool"]);
        let result = if known {
            self.request(
                "tools/call",
                json!({"name":params["tool"],"arguments":params["arguments"]}),
            )
            .await
        } else {
            None
        };
        let (success, text) = match result {
            Some(v) if v["isError"] == true => (
                false,
                v["content"][0]["text"]
                    .as_str()
                    .unwrap_or("MCP tool rejected the call.")
                    .to_owned(),
            ),
            Some(v) if v.get("structuredContent").is_some() => {
                (true, v["structuredContent"].to_string())
            }
            _ if !known => (false, "Tool unavailable in this turn.".into()),
            _ => (false, "MCP request failed.".into()),
        };
        json!({"success":success,"contentItems":[{"type":"inputText","text":text}]})
    }
}
