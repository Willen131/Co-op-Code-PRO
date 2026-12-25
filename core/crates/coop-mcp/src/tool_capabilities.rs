//! Match built-in tools to required capabilities and prewarmed groups.
use super::*;

pub(super) fn required_capability_for_tool(name: &str) -> Option<McpCapability> {
    match find_builtin_tool(name)?.toolkit {
        McpToolkit::Preview | McpToolkit::PreviewControls => Some(McpCapability::Preview),
        McpToolkit::Device => Some(McpCapability::Device),
        McpToolkit::PullRequests => Some(McpCapability::PullRequests),
        McpToolkit::Issues => Some(McpCapability::Issues),
        McpToolkit::Worktree => Some(McpCapability::Worktree),
        McpToolkit::Orchestrator | McpToolkit::Project | McpToolkit::Thread
        | McpToolkit::Attachment => Some(McpCapability::Orchestration),
        _ => None,
    }
}

pub(super) fn is_prewarmed_for_groups(groups: &[McpExtensionGroup], name: &str) -> bool {
    let has_bp = groups
        .iter()
        .any(|g| matches!(g, McpExtensionGroup::Browser | McpExtensionGroup::Preview));
    if has_bp
        && (extension_group_tools(McpExtensionGroup::Browser).contains(&name)
            || extension_group_tools(McpExtensionGroup::Preview).contains(&name))
    {
        return true;
    }
    groups.iter().any(|g| extension_group_tools(*g).contains(&name))
}
