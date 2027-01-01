use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterruptSource {
    User,
    ParentCancel,
    BudgetGuard,
    System,
}

/// Optional omission markers emitted by `orchestrationV2DedupedBodies.ts` / `WireProjection.ts`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DedupedMarkers {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_omitted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_omitted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_omitted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_omitted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_omitted: Option<bool>,
}

/// All 28 `OrchestrationV2TurnItem` variants (26 inline + `secret_request` + `link_request`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TurnItem {
    Notification {
        #[serde(flatten)]
        fields: Map<String, Value>,
    },
    UserMessage {
        #[serde(flatten)]
        fields: Map<String, Value>,
    },
    AssistantMessage {
        #[serde(flatten)]
        fields: Map<String, Value>,
    },
    Reasoning {
        #[serde(flatten)]
        fields: Map<String, Value>,
    },
    ProposedPlan {
        #[serde(flatten)]
        fields: Map<String, Value>,
    },
    TodoList {
        #[serde(flatten)]
        fields: Map<String, Value>,
    },
    UserInputRequest {
        #[serde(flatten)]
        fields: Map<String, Value>,
    },
    FileChange {
        #[serde(flatten)]
        fields: Map<String, Value>,
    },
    CommandExecution {
        #[serde(flatten)]
        fields: Map<String, Value>,
    },
    FileSearch {
        #[serde(flatten)]
        fields: Map<String, Value>,
    },
    WebSearch {
        #[serde(flatten)]
        fields: Map<String, Value>,
    },
    ApprovalRequest {
        #[serde(flatten)]
        fields: Map<String, Value>,
    },
    Checkpoint {
        #[serde(flatten)]
        fields: Map<String, Value>,
    },
    RunInterruptRequest {
        #[serde(flatten)]
        fields: Map<String, Value>,
    },
    RunInterruptResult {
        #[serde(
            rename = "interruptSource",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        interrupt_source: Option<InterruptSource>,
        #[serde(flatten)]
        fields: Map<String, Value>,
    },
    SystemNotice {
        #[serde(flatten)]
        fields: Map<String, Value>,
    },
    Error {
        #[serde(flatten)]
        fields: Map<String, Value>,
    },
    Compaction {
        #[serde(flatten)]
        fields: Map<String, Value>,
    },
    Handoff {
        #[serde(flatten)]
        fields: Map<String, Value>,
    },
    Fork {
        #[serde(flatten)]
        fields: Map<String, Value>,
    },
    Run {
        #[serde(flatten)]
        fields: Map<String, Value>,
    },
    Node {
        #[serde(flatten)]
        fields: Map<String, Value>,
    },
    ProviderThread {
        #[serde(flatten)]
        fields: Map<String, Value>,
    },
    ThreadCreated {
        #[serde(flatten)]
        fields: Map<String, Value>,
    },
    SecretRequest {
        #[serde(flatten)]
        fields: Map<String, Value>,
    },
    LinkRequest {
        #[serde(flatten)]
        fields: Map<String, Value>,
    },
    Subagent {
        #[serde(flatten)]
        fields: Map<String, Value>,
    },
    DynamicTool {
        #[serde(flatten)]
        fields: Map<String, Value>,
    },
}

impl TurnItem {
    pub fn type_tag(&self) -> &'static str {
        match self {
            Self::Notification { .. } => "notification",
            Self::UserMessage { .. } => "user_message",
            Self::AssistantMessage { .. } => "assistant_message",
            Self::Reasoning { .. } => "reasoning",
            Self::ProposedPlan { .. } => "proposed_plan",
            Self::TodoList { .. } => "todo_list",
            Self::UserInputRequest { .. } => "user_input_request",
            Self::FileChange { .. } => "file_change",
            Self::CommandExecution { .. } => "command_execution",
            Self::FileSearch { .. } => "file_search",
            Self::WebSearch { .. } => "web_search",
            Self::ApprovalRequest { .. } => "approval_request",
            Self::Checkpoint { .. } => "checkpoint",
            Self::RunInterruptRequest { .. } => "run_interrupt_request",
            Self::RunInterruptResult { .. } => "run_interrupt_result",
            Self::SystemNotice { .. } => "system_notice",
            Self::Error { .. } => "error",
            Self::Compaction { .. } => "compaction",
            Self::Handoff { .. } => "handoff",
            Self::Fork { .. } => "fork",
            Self::Run { .. } => "run",
            Self::Node { .. } => "node",
            Self::ProviderThread { .. } => "provider_thread",
            Self::ThreadCreated { .. } => "thread_created",
            Self::SecretRequest { .. } => "secret_request",
            Self::LinkRequest { .. } => "link_request",
            Self::Subagent { .. } => "subagent",
            Self::DynamicTool { .. } => "dynamic_tool",
        }
    }

    pub fn fields(&self) -> &Map<String, Value> {
        match self {
            Self::Notification { fields }
            | Self::UserMessage { fields }
            | Self::AssistantMessage { fields }
            | Self::Reasoning { fields }
            | Self::ProposedPlan { fields }
            | Self::TodoList { fields }
            | Self::UserInputRequest { fields }
            | Self::FileChange { fields }
            | Self::CommandExecution { fields }
            | Self::FileSearch { fields }
            | Self::WebSearch { fields }
            | Self::ApprovalRequest { fields }
            | Self::Checkpoint { fields }
            | Self::RunInterruptRequest { fields }
            | Self::RunInterruptResult { fields, .. }
            | Self::SystemNotice { fields }
            | Self::Error { fields }
            | Self::Compaction { fields }
            | Self::Handoff { fields }
            | Self::Fork { fields }
            | Self::Run { fields }
            | Self::Node { fields }
            | Self::ProviderThread { fields }
            | Self::ThreadCreated { fields }
            | Self::SecretRequest { fields }
            | Self::LinkRequest { fields }
            | Self::Subagent { fields }
            | Self::DynamicTool { fields } => fields,
        }
    }

    pub fn deduped_markers(&self) -> DedupedMarkers {
        let f = self.fields();
        DedupedMarkers {
            text_omitted: f.get("textOmitted").and_then(Value::as_bool),
            files_omitted: f.get("filesOmitted").and_then(Value::as_bool),
            prompt_omitted: f.get("promptOmitted").and_then(Value::as_bool),
            result_omitted: f.get("resultOmitted").and_then(Value::as_bool),
            output_omitted: f.get("outputOmitted").and_then(Value::as_bool),
        }
    }
}
