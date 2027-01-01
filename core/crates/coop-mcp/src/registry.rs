//! Authorize MCP tool invocation and track session lifetimes and tool exposure.
//! Reject unavailable tools before dispatch.
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use parking_lot::Mutex;
use rand::RngCore as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::McpError;
use crate::catalog::{
    McpExtensionGroup, McpProfileTier, McpToolkit, extension_group_tools, find_builtin_tool,
    is_core_tool, is_gateway_tool, is_readonly_leaf_tool, is_subagent_hidden_tool,
};

pub const TOOL_SEARCH_NAME: &str = "tool_search";
pub const COOP_TOOL_HELP_NAME: &str = "coop_tool_help";
pub const COOP_TOOL_CALL_NAME: &str = "coop_tool_call";
pub const MCP_TOOL_EXPOSURE_HEADER: &str = "coop-tool-exposure";
pub const MAX_SEARCH_RESULTS: usize = 10;
pub const MAX_EXPOSURE_SESSIONS: usize = 256;
pub const DEFAULT_LIVENESS_WINDOW_MS: u64 = 30 * 60 * 1_000;
pub const STALE_RECORD_WINDOWS: u64 = 7;

pub const DIRECT_DEFERRED_TOOLS: &[&str] = &[
    "orchestrator_capabilities",
    "delegate_task",
    "task_status",
    "task_wait",
    "api_delegate",
    "task_plan",
    TOOL_SEARCH_NAME,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum McpCapability {
    Orchestration,
    Worktree,
    PullRequests,
    Issues,
    Preview,
    Device,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpThreadScope {
    pub thread_id: String,
    pub provider_session_id: String,
    pub provider_instance_id: String,
    pub subagent: bool,
    pub profile_tier: McpProfileTier,
    pub prewarmed_groups: Vec<McpExtensionGroup>,
    pub read_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpClientScope {
    pub subject: String,
    pub scopes: Vec<String>,
    pub linked: bool,
    pub link_expires_at: Option<String>,
    pub narrowed_runtime_mode: Option<String>,
    pub narrowed_interaction_mode: Option<String>,
    pub sender_thread: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpInvocationScope {
    pub environment_id: String,
    pub request_namespace: String,
    pub thread: Option<McpThreadScope>,
    pub client: Option<McpClientScope>,
    pub capabilities: BTreeSet<McpCapability>,
    pub linked_environments: bool,
    pub forge_available: bool,
    pub issued_at_ms: u64,
}

impl McpInvocationScope {
    pub fn session_key(&self) -> &str {
        self.thread
            .as_ref()
            .map(|t| t.provider_session_id.as_str())
            .unwrap_or(self.request_namespace.as_str())
    }

    pub fn is_read_only_leaf(&self) -> bool {
        self.thread
            .as_ref()
            .is_some_and(|t| t.read_only || t.profile_tier == McpProfileTier::ReadonlyLeaf)
    }

    pub fn authorize_tool_call(&self, raw_name: &str) -> Result<(), String> {
        let name = strip_coop_tool_prefix(raw_name);
        if self.client.is_some() == self.thread.is_some() {
            return Err("Expected exactly one MCP caller.".into());
        }
        let Some(spec) = find_builtin_tool(name) else {
            return Err(format!("Unknown built-in MCP tool \"{name}\"."));
        };
        if (!self.linked_environments && crate::catalog::LINKS_ONLY_TOOLS.contains(&name))
            || (!self.forge_available && crate::catalog::FORGE_ONLY_TOOLS.contains(&name))
        {
            return Err(format!("Tool \"{name}\" is disabled for this environment."));
        }
        let is_env_write = matches!(
            name,
            "coop_project_create"
                | "coop_thread_update"
                | "coop_project_update"
                | "coop_project_delete"
                | "coop_project_clone"
                | "coop_environment_preferences_update"
                | "coop_theme_set"
                | "run_scheduled_task_now"
                | "coop_environment_link"
                | "coop_environment_unlink"
        );
        if let Some(client) = &self.client {
            let allowed = |scope: &str| client.scopes.iter().any(|s| s == scope);
            if client.subject.trim().is_empty()
                || !allowed("orchestration:read")
                || (!spec.readonly && !allowed("orchestration:operate"))
                || spec.hidden_from_outside
                || is_gateway_tool(name)
                || name == TOOL_SEARCH_NAME
            {
                return Err(format!("Tool \"{name}\" is not available to this client."));
            }
            if is_env_write
                && (client.linked
                    || !allowed("settings:write")
                    || client.narrowed_runtime_mode.as_deref() != Some("full-access")
                    || client.narrowed_interaction_mode.as_deref() != Some("default"))
            {
                return Err("This operation requires a full-access/default client.".into());
            }
        }
        if let Some(thread) = &self.thread {
            if name == "coop_thread_update" {
                return Err("Thread rename requires an authorized client.".into());
            }
            if thread.read_only || thread.profile_tier == McpProfileTier::ReadonlyLeaf {
                if !is_readonly_leaf_tool(name) || find_builtin_tool(name).is_some_and(|s| !s.readonly) {
                    return Err(format!("Tool \"{name}\" is not authorized for read-only leaf sessions."));
                }
                return Ok(());
            }
            if thread.subagent && is_subagent_hidden_tool(name) {
                return Err(format!("Tool \"{name}\" is not available to delegated subagent sessions."));
            }
        }
        if let Some(cap) = required_capability_for_tool(name) && !self.capabilities.contains(&cap) {
            return Err(format!("Tool \"{name}\" requires capability {cap:?}, which is disabled for this session."));
        }
        Ok(())
    }

    pub fn is_tool_visible_in_list(&self, name: &str, deferred: bool, exposure: &McpToolExposure) -> bool {
        if self.authorize_tool_call(name).is_err() {
            return false;
        }
        let sid = self.session_key();
        let Some(thread) = &self.thread else {
            return !deferred || exposure.is_listed(sid, name);
        };
        if thread.read_only || thread.profile_tier == McpProfileTier::ReadonlyLeaf {
            return is_readonly_leaf_tool(name);
        }
        match thread.profile_tier {
            McpProfileTier::ReadonlyLeaf => is_readonly_leaf_tool(name),
            McpProfileTier::FullEager => !is_gateway_tool(name) && (!deferred || exposure.is_listed(sid, name)),
            McpProfileTier::SmartTiered if deferred => {
                exposure.is_listed(sid, name) || is_prewarmed_for_groups(&thread.prewarmed_groups, name)
            }
            McpProfileTier::SmartTiered => {
                is_core_tool(name)
                    || is_gateway_tool(name)
                    || is_prewarmed_for_groups(&thread.prewarmed_groups, name)
                    || exposure.is_activated(sid, name)
            }
        }
    }
}

pub fn strip_coop_tool_prefix(name: &str) -> &str {
    let trimmed = name.trim();
    trimmed
        .strip_prefix("mcp__coop-code__")
        .or_else(|| trimmed.strip_prefix("mcp_coop-code_"))
        .unwrap_or(trimmed)
}

#[path = "tool_capabilities.rs"]
mod tool_capabilities;
use tool_capabilities::*;

#[derive(Debug, Clone)]
pub struct McpToolContext {
    pub scope: McpInvocationScope,
    pub tool_name: String,
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait McpToolHandler: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn input_schema(&self) -> Value;
    fn annotations(&self) -> Option<Value> {
        None
    }
    fn on_denied(&self) {}
    fn http_forbidden(&self) -> bool {
        false
    }
    fn compact_signature(&self) -> Option<String> {
        None
    }
    fn available(&self, _scope: &McpInvocationScope) -> bool {
        true
    }
    fn call<'a>(&'a self, ctx: &'a McpToolContext, args: Value) -> BoxFuture<'a, Result<Value, McpError>>;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListedTool {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Default)]
struct ExposureState {
    order: VecDeque<String>,
    loaded: HashMap<String, BTreeSet<String>>,
}

#[derive(Debug, Clone, Default)]
pub struct McpToolExposure {
    state: Arc<Mutex<ExposureState>>,
}

impl McpToolExposure {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn search(
        &self,
        provider_session_id: &str,
        query: &str,
        catalog: &[ListedTool],
    ) -> Vec<ListedTool> {
        let terms: Vec<String> = query
            .to_ascii_lowercase()
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        let mut scored: Vec<(usize, &ListedTool)> = catalog
            .iter()
            .filter(|tool| tool.name != TOOL_SEARCH_NAME)
            .filter_map(|tool| {
                let s = score_tool(tool, &terms);
                (s > 0).then_some((s, tool))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
        let found: Vec<ListedTool> = scored
            .into_iter()
            .take(MAX_SEARCH_RESULTS)
            .map(|(_, tool)| tool.clone())
            .collect();
        if !found.is_empty() {
            self.load(provider_session_id, found.iter().map(|t| t.name.as_str()));
        }
        found
    }

    pub fn is_listed(&self, provider_session_id: &str, tool_name: &str) -> bool {
        if DIRECT_DEFERRED_TOOLS.contains(&tool_name) {
            return true;
        }
        self.is_activated(provider_session_id, tool_name)
    }

    pub fn is_activated(&self, provider_session_id: &str, tool_name: &str) -> bool {
        self.state
            .lock()
            .loaded
            .get(provider_session_id)
            .is_some_and(|set| set.contains(tool_name))
    }

    pub fn activate(&self, provider_session_id: &str, tool_name: &str) {
        self.load(provider_session_id, std::iter::once(tool_name));
    }

    pub fn session_count(&self) -> usize {
        self.state.lock().loaded.len()
    }

    fn load<'a>(&self, provider_session_id: &str, names: impl Iterator<Item = &'a str>) {
        let mut state = self.state.lock();
        if let Some(pos) = state.order.iter().position(|id| id == provider_session_id) {
            state.order.remove(pos);
        }
        state.order.push_back(provider_session_id.to_owned());
        let entry = state.loaded.entry(provider_session_id.to_owned()).or_default();
        for name in names {
            entry.insert(name.to_owned());
        }
        while state.loaded.len() > MAX_EXPOSURE_SESSIONS {
            if let Some(oldest) = state.order.pop_front() {
                state.loaded.remove(&oldest);
            } else {
                break;
            }
        }
    }
}

fn score_tool(tool: &ListedTool, terms: &[String]) -> usize {
    let name = tool.name.to_ascii_lowercase();
    let desc = tool.description.to_ascii_lowercase();
    let mut total = 0usize;
    for term in terms {
        if term == &name {
            total += 100;
        } else if name.contains(term.as_str()) {
            total += 3;
        } else if desc.contains(term.as_str()) {
            total += 1;
        }
    }
    total
}
#[path = "session_registry.rs"]
mod session_registry;
pub use session_registry::*;

#[cfg(test)]
#[path = "registry_access_tests.rs"]
mod access_tests;
