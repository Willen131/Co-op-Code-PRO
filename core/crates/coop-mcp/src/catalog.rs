use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum McpToolkit {
    Orchestrator,
    PullRequests,
    Preview,
    Issues,
    Thread,
    Project,
    Device,
    Attachment,
    Worktree,
    Environment,
    Theme,
    PreviewControls,
    TokenDiet,
    Html,
    ApiDelegation,
    TaskPlan,
    Message,
    ReadonlyWebFetch,
    ToolSearch,
    Gateway,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpProfileTier {
    ReadonlyLeaf,
    SmartTiered,
    FullEager,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpExtensionGroup {
    Browser,
    Preview,
    Devices,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct McpToolSpec {
    pub name: &'static str,
    pub toolkit: McpToolkit,
    pub description: &'static str,
    pub readonly: bool,
    pub hidden_from_outside: bool,
    pub always_load: bool,
}

const fn tool(
    name: &'static str,
    toolkit: McpToolkit,
    description: &'static str,
    readonly: bool,
    hidden_from_outside: bool,
    always_load: bool,
) -> McpToolSpec {
    McpToolSpec {
        name,
        toolkit,
        description,
        readonly,
        hidden_from_outside,
        always_load,
    }
}

pub const BUILTIN_TOOLS: &[McpToolSpec] = &[
    // orchestrator (22)
    tool("orchestrator_capabilities", McpToolkit::Orchestrator, "List providers, models, options, and runtime modes for delegate_task.", true, false, false),
    tool("delegate_task", McpToolkit::Orchestrator, "Start a child task. Check orchestrator_capabilities for model slugs and driver options. For parallel edits, use worktree isolation or disjoint allowedPaths. Run cargo xtask arch and vp run verify:all once in the parent after integration.", false, false, false),
    tool("coop_child_approval", McpToolkit::Orchestrator, "Review or decide a pending approval request for a delegated child agent.", false, true, false),
    tool("task_status", McpToolkit::Orchestrator, "Read delegated task status and available result.", true, false, false),
    tool("task_wait", McpToolkit::Orchestrator, "Wait for a delegated task result or a request for input and report progress.", true, false, false),
    tool("task_cancel", McpToolkit::Orchestrator, "Stop a running delegated task.", false, false, false),
    tool("coop_workflow_stop", McpToolkit::Orchestrator, "Stop an active workflow execution.", false, false, false),
    tool("coop_background_wait", McpToolkit::Orchestrator, "Keep thread working while background tasks run.", true, true, false),
    tool("schedule_task", McpToolkit::Orchestrator, "Schedule a recurring or one-shot task.", false, false, false),
    tool("list_scheduled_tasks", McpToolkit::Orchestrator, "List scheduled tasks in the current environment.", true, false, false),
    tool("delete_scheduled_task", McpToolkit::Orchestrator, "Delete a scheduled task by id.", false, false, false),
    tool("request_secret", McpToolkit::Orchestrator, "Request a secret or login credential from the user.", false, true, false),
    tool("create_threads", McpToolkit::Orchestrator, "Create new top-level threads.", false, false, false),
    tool("coop_thread_list", McpToolkit::Orchestrator, "List threads across projects.", true, false, false),
    tool("coop_thread_read", McpToolkit::Orchestrator, "Read a thread summary and messages.", true, false, false),
    tool("coop_thread_update", McpToolkit::Orchestrator, "Update thread metadata such as title or archive state.", false, false, false),
    tool("coop_thread_send", McpToolkit::Orchestrator, "Send a follow-up prompt to a thread.", false, false, false),
    tool("coop_thread_wait", McpToolkit::Orchestrator, "Wait for a thread turn to complete.", true, false, false),
    tool("coop_thread_interrupt", McpToolkit::Orchestrator, "Interrupt a running thread turn.", false, false, false),
    tool("coop_environment_links", McpToolkit::Orchestrator, "List linked remote environments.", true, false, false),
    tool("coop_environment_link", McpToolkit::Orchestrator, "Link another Co-op Code environment.", false, false, false),
    tool("coop_environment_unlink", McpToolkit::Orchestrator, "Remove a linked environment.", false, false, false),
    // pullRequests (18)
    tool("link_pull_request", McpToolkit::PullRequests, "Link a pull request URL to the current thread.", false, false, false),
    tool("link_pull_requests", McpToolkit::PullRequests, "Link multiple pull request URLs to the current thread.", false, false, false),
    tool("unlink_pull_request", McpToolkit::PullRequests, "Unlink a pull request URL from the current thread.", false, false, false),
    tool("unlink_pull_requests", McpToolkit::PullRequests, "Unlink multiple pull request URLs from the current thread.", false, false, false),
    tool("list_thread_pull_requests", McpToolkit::PullRequests, "List pull requests linked to the thread.", true, false, false),
    tool("watch_pull_request", McpToolkit::PullRequests, "Watch a pull request for checks, reviews, and conflicts.", false, true, false),
    tool("unwatch_pull_request", McpToolkit::PullRequests, "Stop watching a pull request.", false, true, false),
    tool("write_pull_request_guides", McpToolkit::PullRequests, "Write structured review guides for a pull request.", false, true, false),
    tool("read_pull_request_guide", McpToolkit::PullRequests, "Read the review guide for a pull request.", true, true, false),
    tool("pull_request_read", McpToolkit::PullRequests, "Read pull request details, diff, and comments.", true, false, false),
    tool("pull_request_list", McpToolkit::PullRequests, "List pull requests for a repository.", true, false, false),
    tool("pull_request_create", McpToolkit::PullRequests, "Create a new pull request.", false, false, false),
    tool("pull_request_update", McpToolkit::PullRequests, "Update pull request title, body, or state.", false, false, false),
    tool("pull_request_respond", McpToolkit::PullRequests, "Reply to a pull request comment or thread.", false, false, false),
    tool("pull_request_review", McpToolkit::PullRequests, "Submit a pull request review.", false, false, false),
    tool("pull_request_merge", McpToolkit::PullRequests, "Merge a pull request.", false, false, false),
    tool("ci_logs", McpToolkit::PullRequests, "Fetch CI log tails or page one named check with byte offset, starting at 0.", true, false, false),
    tool("ci_rerun", McpToolkit::PullRequests, "Rerun failed CI checks for a pull request.", false, false, false),
    // preview (12)
    tool("preview_status", McpToolkit::Preview, "Inspect active browser preview tab status.", true, true, false),
    tool("preview_open", McpToolkit::Preview, "Open a URL in the embedded browser preview.", false, true, false),
    tool("preview_dialog", McpToolkit::Preview, "Handle alert, confirm, or prompt dialogs in preview.", false, true, false),
    tool("preview_navigate", McpToolkit::Preview, "Navigate the active preview tab.", false, true, false),
    tool("preview_resize", McpToolkit::Preview, "Resize the preview viewport.", false, true, false),
    tool("preview_set_appearance", McpToolkit::Preview, "Set light or dark appearance in preview.", false, true, false),
    tool("preview_snapshot", McpToolkit::Preview, "Capture bounded ARIA and text snapshot of preview.", true, true, false),
    tool("preview_act", McpToolkit::Preview, "Interact with preview elements by ref or selector.", false, true, false),
    tool("preview_evaluate", McpToolkit::Preview, "Evaluate JavaScript in the preview page.", false, true, false),
    tool("preview_wait_for", McpToolkit::Preview, "Wait for text or selector in preview.", true, true, false),
    tool("preview_recording_start", McpToolkit::Preview, "Start video recording of the preview tab.", false, true, false),
    tool("preview_recording_stop", McpToolkit::Preview, "Stop video recording of the preview tab.", false, true, false),
    // issues (8)
    tool("list_issues", McpToolkit::Issues, "List issues from connected trackers.", true, false, false),
    tool("read_issue", McpToolkit::Issues, "Read full details of an issue.", true, false, false),
    tool("create_issue", McpToolkit::Issues, "Create a new issue.", false, false, false),
    tool("comment_on_issue", McpToolkit::Issues, "Post a comment on an issue.", false, false, false),
    tool("set_issue_state", McpToolkit::Issues, "Update an issue state.", false, false, false),
    tool("link_issue", McpToolkit::Issues, "Link an issue to the current thread.", false, false, false),
    tool("unlink_issue", McpToolkit::Issues, "Unlink an issue from the current thread.", false, false, false),
    tool("list_thread_issues", McpToolkit::Issues, "List issues linked to the current thread.", true, false, false),
    // thread (7)
    tool("coop_thread_organize", McpToolkit::Thread, "Organize or settle a thread state.", false, false, false),
    tool("coop_queue", McpToolkit::Thread, "Inspect or modify a thread prompt queue.", false, false, false),
    tool("coop_pending_request", McpToolkit::Thread, "Inspect or answer a pending thread runtime request.", false, false, false),
    tool("coop_thread_configure", McpToolkit::Thread, "Configure provider, model, or mode for a thread.", false, false, false),
    tool("coop_thread_transfer", McpToolkit::Thread, "Transfer a thread context to another workspace or project.", false, false, false),
    tool("coop_thread_search", McpToolkit::Thread, "Search threads by keyword.", true, false, false),
    tool("run_scheduled_task_now", McpToolkit::Thread, "Trigger a scheduled task immediately.", false, false, false),
    // project (7)
    tool("coop_project_list", McpToolkit::Project, "List projects in the environment.", true, false, false),
    tool("coop_project_read", McpToolkit::Project, "Read project metadata and settings.", true, false, false),
    tool("coop_project_create", McpToolkit::Project, "Register a new project.", false, false, false),
    tool("coop_project_update", McpToolkit::Project, "Update project metadata or settings.", false, false, false),
    tool("coop_project_delete", McpToolkit::Project, "Delete a project record.", false, false, false),
    tool("coop_project_clone", McpToolkit::Project, "Clone a repository into a new project.", false, false, false),
    tool("coop_thread_launch", McpToolkit::Project, "Launch a new thread in a project.", false, false, false),
    // device (4)
    tool("device_list", McpToolkit::Device, "List available simulator and emulator devices.", true, true, false),
    tool("device_open", McpToolkit::Device, "Open a device stream session.", false, true, false),
    tool("device_screenshot", McpToolkit::Device, "Capture a screenshot from a device.", true, true, false),
    tool("device_close", McpToolkit::Device, "Close a device session.", false, true, false),
    // attachment (3)
    tool("coop_attachment_prepare_upload", McpToolkit::Attachment, "Prepare a signed upload slot for an attachment.", false, false, false),
    tool("coop_attachment_discard", McpToolkit::Attachment, "Discard an uncommitted attachment upload.", false, false, false),
    tool("coop_thread_send_attachments", McpToolkit::Attachment, "Send uploaded attachments to a thread.", false, false, false),
    // worktree (3)
    tool("coop_worktree_handoff", McpToolkit::Worktree, "Hand off a git worktree checkout to another thread.", false, false, false),
    tool("coop_worktree_status", McpToolkit::Worktree, "Inspect git worktree status.", true, false, false),
    tool("coop_worktree_list", McpToolkit::Worktree, "List managed git worktrees.", true, false, false),
    // environment (2)
    tool("coop_environment_read", McpToolkit::Environment, "Read environment metadata and capabilities.", true, false, false),
    tool("coop_environment_preferences_update", McpToolkit::Environment, "Update environment preferences.", false, false, false),
    // theme (2)
    tool("coop_theme_read", McpToolkit::Theme, "Read current UI theme settings.", true, false, false),
    tool("coop_theme_set", McpToolkit::Theme, "Update UI theme settings.", false, false, false),
    // previewControls (2)
    tool("coop_preview_list", McpToolkit::PreviewControls, "List open preview tabs.", true, true, false),
    tool("coop_preview_close", McpToolkit::PreviewControls, "Close a preview tab.", false, true, false),
    // tokenDiet (2)
    tool("coop_expand_ref", McpToolkit::TokenDiet, "Read #ref by lines/grep or request raw UTF-8 with byteOffset and maxBytes. Resume at nextByteOffset.", true, true, false),
    tool("coop_smart_exec", McpToolkit::TokenDiet, "Run build, test, or lint with folded output and #ref handle.", false, true, false),
    // html (2)
    tool("html_preview", McpToolkit::Html, "Check a self-contained HTML page before html_render.", true, true, false),
    tool("html_render", McpToolkit::Html, "Show a finished HTML page inline in this thread.", true, true, false),
    // apiDelegation (1)
    tool("api_delegate", McpToolkit::ApiDelegation, "Delegate a stateless API model call.", false, true, false),
    // taskPlan (1)
    tool("task_plan", McpToolkit::TaskPlan, "Update the thread task plan checklist.", true, true, true),
    // message (1)
    tool("send_to_user", McpToolkit::Message, "Show user verbatim Markdown mid-turn.", true, true, true),
    // readonlyWebFetch (1)
    tool("coop_web_fetch", McpToolkit::ReadonlyWebFetch, "Fetch a web URL. Resume cleaned text at nextOffset (characters).", true, true, false),
    // toolSearch (1)
    tool("tool_search", McpToolkit::ToolSearch, "Load Co-op Code tools you do not have yet, then call them by name.", true, true, false),
    // gateway (2)
    tool("coop_tool_help", McpToolkit::Gateway, "Inspect compact TypeScript signatures for unmounted extension tools.", true, true, false),
    tool("coop_tool_call", McpToolkit::Gateway, "Invoke an unmounted Co-op Code extension tool by name and args.", false, true, false),
];

pub const READONLY_LEAF_TOOLS: &[&str] = &[
    "task_plan",
    "send_to_user",
    "coop_web_fetch",
    "coop_expand_ref",
];

pub const CORE_TIERED_TOOLS: &[&str] = &[
    "orchestrator_capabilities",
    "delegate_task",
    "task_status",
    "task_wait",
    "task_cancel",
    "api_delegate",
    "task_plan",
    "request_secret",
    "send_to_user",
    "coop_background_wait",
    "coop_expand_ref",
    "coop_smart_exec",
];

pub const GATEWAY_TOOLS: &[&str] = &["coop_tool_help", "coop_tool_call"];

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

pub const fn extension_group_tools(group: McpExtensionGroup) -> &'static [&'static str] {
    match group {
        McpExtensionGroup::Browser => &[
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
        ],
        McpExtensionGroup::Preview => &["html_preview", "html_render"],
        McpExtensionGroup::Devices => &["device_list", "device_open", "device_screenshot", "device_close"],
    }
}

pub fn find_builtin_tool(name: &str) -> Option<&'static McpToolSpec> {
    BUILTIN_TOOLS.iter().find(|spec| spec.name == name)
}

pub fn is_readonly_leaf_tool(name: &str) -> bool {
    READONLY_LEAF_TOOLS.contains(&name)
}

pub fn is_core_tool(name: &str) -> bool {
    CORE_TIERED_TOOLS.contains(&name)
}

pub fn is_gateway_tool(name: &str) -> bool {
    GATEWAY_TOOLS.contains(&name)
}

pub fn is_subagent_hidden_tool(name: &str) -> bool {
    SUBAGENT_HIDDEN_TOOLS.contains(&name)
}

pub fn tool_count_by_toolkit(toolkit: McpToolkit) -> usize {
    BUILTIN_TOOLS.iter().filter(|spec| spec.toolkit == toolkit).count()
}
