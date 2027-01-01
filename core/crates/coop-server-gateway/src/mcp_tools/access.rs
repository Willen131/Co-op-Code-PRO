//! Caller scope, mode-ceiling, and live-thread authorization helpers for MCP toolkits.
use coop_mcp::{McpCapability, McpError, McpInvocationScope};
use serde_json::Value;

use super::{ResultValue, Services, denied, invalid, reads};

pub(super) fn mode_rank(runtime_mode: &str) -> usize {
    match runtime_mode {
        "approval-required" => 0,
        "auto-accept-edits" => 1,
        "auto" => 2,
        "full-access" => 3,
        _ => 0,
    }
}

pub(super) fn interaction_within_limit(target_mode: &str, ceiling_mode: &str) -> bool {
    !(ceiling_mode == "plan" && target_mode != "plan")
}

impl Services {
    pub(super) fn require_thread_scope<'a>(
        &self,
        scope: &'a McpInvocationScope,
    ) -> Result<&'a coop_mcp::McpThreadScope, McpError> {
        scope
            .thread
            .as_ref()
            .ok_or_else(|| invalid("thread_credential_required: Requires a thread session token."))
    }

    pub(super) fn require_capability(
        &self,
        scope: &McpInvocationScope,
        cap: McpCapability,
    ) -> Result<(), McpError> {
        if scope.capabilities.contains(&cap) {
            Ok(())
        } else {
            Err(denied())
        }
    }

    /// Verifies `actsAsCaller`: requires thread scope + live non-archived caller thread matching `providerInstanceId`
    /// with an active run (or pending background subagent) and non-readonly session.
    pub(super) async fn require_live_caller_thread(
        &self,
        scope: &McpInvocationScope,
    ) -> ResultValue {
        if scope.is_read_only_leaf() {
            return Err(denied());
        }
        let thread_scope = self.require_thread_scope(scope)?;
        let snapshot = self.snapshot(scope).await?;
        let caller = reads::caller(&snapshot, scope)?.ok_or_else(denied)?;
        let has_active_run = caller["activeRunId"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
            && matches!(
                caller["activityRunStatus"].as_str(),
                Some("starting" | "running" | "waiting" | "preparing")
            );
        if caller["providerInstanceId"] != thread_scope.provider_instance_id
            || !has_active_run
            || caller.get("archivedAt") != Some(&Value::Null)
            || caller.get("deletedAt") != Some(&Value::Null)
        {
            return Err(denied());
        }
        Ok(caller.clone())
    }

    /// Verifies `writesEnvironment`: full-access/default client with `settings:write` OR live full-access/default thread.
    pub(super) async fn require_writes_environment(
        &self,
        scope: &McpInvocationScope,
    ) -> Result<(), McpError> {
        self.require_capability(scope, McpCapability::Orchestration)?;
        if let Some(client) = &scope.client {
            if client.linked
                || !client.scopes.iter().any(|s| s == "settings:write")
                || client.narrowed_runtime_mode.as_deref() != Some("full-access")
                || client.narrowed_interaction_mode.as_deref() != Some("default")
            {
                return Err(denied());
            }
            return Ok(());
        }
        let caller = self.require_live_caller_thread(scope).await?;
        if caller["runtimeMode"].as_str() != Some("full-access")
            || caller["interactionMode"].as_str() != Some("default")
        {
            return Err(denied());
        }
        Ok(())
    }
    /// Verifies `writesThreads`: caller can write and target thread mode does not exceed caller ceiling.
    pub(super) async fn require_writes_thread(
        &self,
        scope: &McpInvocationScope,
        target_thread_id: &str,
    ) -> Result<Value, McpError> {
        self.require_capability(scope, McpCapability::Orchestration)?;
        let snapshot = self.snapshot(scope).await?;
        let target = snapshot["threads"]
            .as_array()
            .and_then(|rows| rows.iter().find(|t| t["id"] == target_thread_id))
            .filter(|t| t.get("deletedAt") == Some(&Value::Null))
            .cloned()
            .ok_or_else(|| invalid("Thread not found."))?;
        let target_rm = target["runtimeMode"].as_str().unwrap_or("full-access");
        let target_im = target["interactionMode"].as_str().unwrap_or("default");

        if let Some(client) = &scope.client {
            if client.linked || !client.scopes.iter().any(|s| s == "orchestration:operate") {
                return Err(denied());
            }
            let ceiling_rm = client
                .narrowed_runtime_mode
                .as_deref()
                .unwrap_or("approval-required");
            let ceiling_im = client
                .narrowed_interaction_mode
                .as_deref()
                .unwrap_or("default");
            if mode_rank(target_rm) > mode_rank(ceiling_rm)
                || !interaction_within_limit(target_im, ceiling_im)
            {
                return Err(denied());
            }
            return Ok(target);
        }
        let caller = self.require_live_caller_thread(scope).await?;
        if caller["id"] != target_thread_id {
            let caller_rm = caller["runtimeMode"]
                .as_str()
                .unwrap_or("approval-required");
            let caller_im = caller["interactionMode"].as_str().unwrap_or("default");
            if mode_rank(target_rm) > mode_rank(caller_rm)
                || !interaction_within_limit(target_im, caller_im)
            {
                return Err(denied());
            }
        }
        Ok(target)
    }
}
