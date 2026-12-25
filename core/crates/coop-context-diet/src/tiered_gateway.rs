//! @layer L2
//! @purpose Tiered MCP tool visibility, gateway access guards, compact TS signatures and fuzzy healing
//! @invariants Zero coop-mcp coupling; readonly_leaf exposes exactly 4 tools; recursive gateway denied
//! @public-surface McpMountTier, McpExtensionToolGroup, MountedMcpProfile, ToolVisibilityScope, EnabledWhen, CompactToolSpec, GatewayAccessDenial, McpTieredGateway

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use crate::tiered_gateway_schema::{
    enhance_validation_error_text, find_closest_tool_names, format_unknown_tool_message,
    levenshtein_distance, render_json_schema_type, strip_coop_tool_prefix,
};
use crate::tiered_gateway_schema::summarize_description;

pub const COOP_TOOL_HELP_NAME: &str = "coop_tool_help";
pub const COOP_TOOL_CALL_NAME: &str = "coop_tool_call";
pub const TOOL_SEARCH_NAME: &str = "tool_search";

pub const MAX_SCHEMA_DEPTH: usize = 4;
pub const MAX_ENUM_LITERALS: usize = 12;
pub const MAX_DESCRIPTION_CHARS: usize = 90;

pub const MCP_READONLY_LEAF_TOOL_NAMES: &[&str] = &[
    "task_plan",
    "send_to_user",
    "coop_web_fetch",
    "coop_expand_ref",
];

pub const MCP_CORE_TOOL_NAMES: &[&str] = &[
    "orchestrator_capabilities",
    "delegate_task",
    "task_status",
    "task_cancel",
    "api_delegate",
    "task_plan",
    "request_secret",
    "send_to_user",
    "coop_background_wait",
    "coop_expand_ref",
    "coop_smart_exec",
];

pub const MCP_GATEWAY_TOOL_NAMES: &[&str] = &[COOP_TOOL_HELP_NAME, COOP_TOOL_CALL_NAME];

pub const MCP_BROWSER_GROUP_TOOLS: &[&str] = &[
    "preview_status",
    "preview_open",
    "preview_dialog",
    "preview_navigate",
    "preview_resize",
    "preview_set_appearance",
    "preview_snapshot",
    "preview_act",
    "preview_evaluate",
    "preview_wait_for",
    "preview_recording_start",
    "preview_recording_stop",
    "coop_preview_list",
    "coop_preview_close",
];

pub const MCP_PREVIEW_GROUP_TOOLS: &[&str] = &["html_preview", "html_render"];

pub const MCP_DEVICES_GROUP_TOOLS: &[&str] = &[
    "device_list",
    "device_open",
    "device_screenshot",
    "device_close",
];

pub const SUBAGENT_HIDDEN_TOOLS: &[&str] = &[
    "coop_child_approval",
    "api_delegate",
    "watch_pull_request",
    "unwatch_pull_request",
];

pub const LINKS_ONLY_TOOLS: &[&str] = &[
    "coop_environment_links",
    "coop_environment_link",
    "coop_environment_unlink",
];

pub const FORGE_ONLY_TOOLS: &[&str] = &[
    "pull_request_read",
    "pull_request_list",
    "pull_request_create",
    "pull_request_update",
    "pull_request_respond",
    "pull_request_review",
    "pull_request_merge",
    "ci_logs",
    "ci_rerun",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpMountTier {
    ReadonlyLeaf,
    SmartTiered,
    FullEager,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpExtensionToolGroup {
    Browser,
    Preview,
    Devices,
}

impl McpExtensionToolGroup {
    pub const fn tools(self) -> &'static [&'static str] {
        match self {
            Self::Browser => MCP_BROWSER_GROUP_TOOLS,
            Self::Preview => MCP_PREVIEW_GROUP_TOOLS,
            Self::Devices => MCP_DEVICES_GROUP_TOOLS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountedMcpProfile {
    pub tier: McpMountTier,
    pub prewarmed_groups: Vec<McpExtensionToolGroup>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnabledWhen {
    HiddenFromOutsideClients,
    HiddenFromSubagents,
    HiddenWhileLinksOff,
    HiddenWithoutForge,
}

#[derive(Debug, Clone, Default)]
pub struct ToolVisibilityScope {
    pub capabilities: Option<HashSet<String>>,
    pub subagent: bool,
    pub linked_environments: Option<bool>,
    pub forge: Option<bool>,
    pub read_only: bool,
    pub mounted_profile: Option<MountedMcpProfile>,
    pub has_thread_caller: bool,
    pub has_child_approval: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactToolSpec {
    pub name: String,
    pub description: Option<String>,
    pub input_schema: Option<Value>,
    pub enabled_when: Option<EnabledWhen>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayAccessDenial {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct McpTieredGateway;

fn contains_str(list: &[&str], value: &str) -> bool {
    list.contains(&value)
}

impl McpTieredGateway {
    pub fn is_read_only_leaf_scope(scope: &ToolVisibilityScope) -> bool {
        scope.read_only
            || scope
                .mounted_profile
                .as_ref()
                .is_some_and(|p| p.tier == McpMountTier::ReadonlyLeaf)
    }

    fn effective_profile(scope: &ToolVisibilityScope) -> Option<MountedMcpProfile> {
        if scope.read_only {
            Some(MountedMcpProfile {
                tier: McpMountTier::ReadonlyLeaf,
                prewarmed_groups: Vec::new(),
            })
        } else {
            scope.mounted_profile.clone()
        }
    }

    pub fn is_tool_permitted_for_scope(
        tool_name: &str,
        scope: &ToolVisibilityScope,
        enabled_when: Option<EnabledWhen>,
    ) -> bool {
        if tool_name == "coop_child_approval" && !scope.has_thread_caller {
            return false;
        }
        if Self::is_read_only_leaf_scope(scope) {
            return contains_str(MCP_READONLY_LEAF_TOOL_NAMES, tool_name);
        }
        if contains_str(MCP_GATEWAY_TOOL_NAMES, tool_name) || tool_name == TOOL_SEARCH_NAME {
            return scope.has_thread_caller;
        }
        if contains_str(MCP_BROWSER_GROUP_TOOLS, tool_name)
            && scope
                .capabilities
                .as_ref()
                .is_some_and(|caps| !caps.contains("preview"))
        {
            return false;
        }
        if contains_str(MCP_DEVICES_GROUP_TOOLS, tool_name)
            && scope
                .capabilities
                .as_ref()
                .is_some_and(|caps| !caps.contains("device"))
        {
            return false;
        }
        if scope.subagent && contains_str(SUBAGENT_HIDDEN_TOOLS, tool_name) {
            return false;
        }
        if scope.linked_environments == Some(false) && contains_str(LINKS_ONLY_TOOLS, tool_name) {
            return false;
        }
        if scope.forge == Some(false) && contains_str(FORGE_ONLY_TOOLS, tool_name) {
            return false;
        }
        match enabled_when {
            Some(EnabledWhen::HiddenFromOutsideClients) if !scope.has_thread_caller => false,
            Some(EnabledWhen::HiddenFromSubagents) if scope.subagent => false,
            Some(EnabledWhen::HiddenWhileLinksOff) if scope.linked_environments == Some(false) => {
                false
            }
            Some(EnabledWhen::HiddenWithoutForge) if scope.forge == Some(false) => false,
            _ => true,
        }
    }

    pub fn is_tool_visible_for_profile(
        tool_name: &str,
        scope: &ToolVisibilityScope,
        enabled_when: Option<EnabledWhen>,
    ) -> bool {
        let profile = Self::effective_profile(scope);
        if tool_name == "coop_child_approval" {
            let permitted = Self::is_tool_permitted_for_scope(tool_name, scope, enabled_when);
            let tier_ok = profile
                .as_ref()
                .is_none_or(|p| p.tier != McpMountTier::SmartTiered)
                || scope.has_child_approval;
            return permitted && tier_ok;
        }
        let Some(profile) = profile else {
            return !contains_str(MCP_GATEWAY_TOOL_NAMES, tool_name);
        };
        if profile.tier == McpMountTier::ReadonlyLeaf {
            return contains_str(MCP_READONLY_LEAF_TOOL_NAMES, tool_name);
        }
        if tool_name == TOOL_SEARCH_NAME {
            return false;
        }
        if profile.tier == McpMountTier::FullEager {
            if contains_str(MCP_GATEWAY_TOOL_NAMES, tool_name) {
                return false;
            }
            return Self::is_tool_permitted_for_scope(tool_name, scope, enabled_when);
        }
        if contains_str(MCP_GATEWAY_TOOL_NAMES, tool_name) {
            return scope.has_thread_caller;
        }
        if !Self::is_tool_permitted_for_scope(tool_name, scope, enabled_when) {
            return false;
        }
        if contains_str(MCP_CORE_TOOL_NAMES, tool_name) {
            return true;
        }
        let has_browser_or_preview = profile.prewarmed_groups.iter().any(|g| {
            matches!(
                g,
                McpExtensionToolGroup::Browser | McpExtensionToolGroup::Preview
            )
        });
        if has_browser_or_preview
            && (contains_str(MCP_BROWSER_GROUP_TOOLS, tool_name)
                || contains_str(MCP_PREVIEW_GROUP_TOOLS, tool_name))
        {
            return true;
        }
        profile
            .prewarmed_groups
            .iter()
            .any(|group| contains_str(group.tools(), tool_name))
    }

    pub fn filter_listed_tools_for_profile<'a>(
        tools: &'a [CompactToolSpec],
        scope: &ToolVisibilityScope,
    ) -> Vec<&'a CompactToolSpec> {
        tools
            .iter()
            .filter(|tool| Self::is_tool_visible_for_profile(&tool.name, scope, tool.enabled_when))
            .collect()
    }

    pub fn check_gateway_target_access(
        target_name: &str,
        scope: &ToolVisibilityScope,
        enabled_when: Option<EnabledWhen>,
    ) -> Option<GatewayAccessDenial> {
        let target_name = strip_coop_tool_prefix(target_name);
        if !scope.has_thread_caller {
            return Some(GatewayAccessDenial {
                code: String::from("thread_credential_required"),
                message: format!("{COOP_TOOL_CALL_NAME} requires a Co-op Code thread credential."),
            });
        }
        if Self::is_read_only_leaf_scope(scope) {
            return Some(GatewayAccessDenial {
                code: String::from("capability_denied"),
                message: String::from(
                    "Read-only leaf sessions cannot invoke tools through the tiered gateway.",
                ),
            });
        }
        if contains_str(MCP_GATEWAY_TOOL_NAMES, target_name) || target_name == TOOL_SEARCH_NAME {
            return Some(GatewayAccessDenial {
                code: String::from("invalid_request"),
                message: format!("Recursive gateway call to \"{target_name}\" is not allowed."),
            });
        }
        if contains_str(MCP_BROWSER_GROUP_TOOLS, target_name)
            && scope
                .capabilities
                .as_ref()
                .is_some_and(|c| !c.contains("preview"))
        {
            return Some(GatewayAccessDenial {
                code: String::from("capability_denied"),
                message: format!(
                    "Tool \"{target_name}\" requires the \"preview\" browser capability, which is disabled for this session."
                ),
            });
        }
        if contains_str(MCP_DEVICES_GROUP_TOOLS, target_name)
            && scope
                .capabilities
                .as_ref()
                .is_some_and(|c| !c.contains("device"))
        {
            return Some(GatewayAccessDenial {
                code: String::from("capability_denied"),
                message: format!(
                    "Tool \"{target_name}\" requires the \"device\" capability, which is disabled for this session."
                ),
            });
        }
        Self::check_scope_restrictions(target_name, scope, enabled_when)
    }

    fn check_scope_restrictions(
        target_name: &str,
        scope: &ToolVisibilityScope,
        enabled_when: Option<EnabledWhen>,
    ) -> Option<GatewayAccessDenial> {
        let deny = |message: String| GatewayAccessDenial {
            code: String::from("capability_denied"),
            message,
        };
        if scope.subagent
            && (contains_str(SUBAGENT_HIDDEN_TOOLS, target_name)
                || enabled_when == Some(EnabledWhen::HiddenFromSubagents))
        {
            return Some(deny(format!(
                "Tool \"{target_name}\" is not available to delegated subagent sessions."
            )));
        }
        if scope.linked_environments == Some(false)
            && (contains_str(LINKS_ONLY_TOOLS, target_name)
                || enabled_when == Some(EnabledWhen::HiddenWhileLinksOff))
        {
            return Some(deny(format!(
                "Tool \"{target_name}\" is unavailable while Linked environments is off."
            )));
        }
        if scope.forge == Some(false)
            && (contains_str(FORGE_ONLY_TOOLS, target_name)
                || enabled_when == Some(EnabledWhen::HiddenWithoutForge))
        {
            return Some(deny(format!(
                "Tool \"{target_name}\" is unavailable because this project has no configured forge."
            )));
        }
        None
    }

    pub fn format_compact_tool_signature(tool: &CompactToolSpec) -> String {
        let mut params = String::new();
        if let Some(Value::Object(schema)) = tool.input_schema.as_ref()
            && let Some(Value::Object(props)) = schema.get("properties")
            && !props.is_empty()
        {
            let required: HashSet<&str> = schema
                .get("required")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let fields: Vec<String> = props
                .iter()
                .map(|(key, val)| {
                    let opt = if required.contains(key.as_str()) { "" } else { "?" };
                    format!("{key}{opt}: {}", render_json_schema_type(val, 1))
                })
                .collect();
            params = format!("args: {{ {} }}", fields.join("; "));
        }
        let comment = summarize_description(tool.description.as_deref());
        if comment.is_empty() {
            format!("{}({params})", tool.name)
        } else {
            format!("{}({params}) // {comment}", tool.name)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixed_recursion_denied_and_none_capabilities_aligned() {
        let scope_none_caps = ToolVisibilityScope {
            has_thread_caller: true,
            capabilities: None,
            ..ToolVisibilityScope::default()
        };
        for target in ["mcp__coop-code__coop_tool_call", "mcp_coop-code_coop_tool_help"] {
            let denial = McpTieredGateway::check_gateway_target_access(target, &scope_none_caps, None);
            assert!(denial.is_some_and(|d| d.code == "invalid_request"));
        }
        assert!(McpTieredGateway::is_tool_permitted_for_scope("preview_open", &scope_none_caps, None));
        assert!(McpTieredGateway::check_gateway_target_access("preview_open", &scope_none_caps, None).is_none());
        assert!(McpTieredGateway::check_gateway_target_access("device_open", &scope_none_caps, None).is_none());

        let scope_empty_caps = ToolVisibilityScope {
            has_thread_caller: true,
            capabilities: Some(HashSet::new()),
            ..ToolVisibilityScope::default()
        };
        assert!(!McpTieredGateway::is_tool_permitted_for_scope("preview_open", &scope_empty_caps, None));
        assert!(McpTieredGateway::check_gateway_target_access("preview_open", &scope_empty_caps, None).is_some());
    }
}




