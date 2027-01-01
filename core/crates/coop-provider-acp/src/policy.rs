//! ACP permission policy, MCP bridge environment builder, HTTP transport detection, and frame normalization
//! Read-only always denies non-`read|search|think` tools

use coop_primitives::RuntimeMode;
use coop_provider_core::{DiagnosticLogLevel, ProviderAdapterEvent};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::acp_wire::{
    AcpMcpServerConfig, AcpNameValue, COOP_CODE_ACP_MCP_AUTHORIZATION_ENV,
    COOP_CODE_ACP_MCP_ENDPOINT_ENV, COOP_CODE_ACP_MCP_ENTRYPOINT_ENV, COOP_CODE_ACP_MCP_NODE_ENV,
    COOP_CODE_THREAD_ID_ENV, ELECTRON_RUN_AS_NODE_ENV, methods,
};
use crate::error::AcpProviderError;
pub use crate::multimodal::{
    ACP_MAX_IMAGE_BYTES, acp_supports_image_prompts, build_acp_image_block, build_acp_image_blocks,
    build_acp_prompt_blocks, is_acp_native_image_mime,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AcpPermissionDisposition {
    Allow,
    Ask,
    Deny,
}

pub fn is_acp_read_kind(tool_kind: &str) -> bool {
    matches!(tool_kind, "read" | "search" | "think")
}

/// Validate the machine name when a driver supplies one alongside its read kind.
pub fn is_skill_reader(tool: &Value) -> bool {
    let kind = tool["kind"].as_str().unwrap_or("other");
    if !matches!(kind, "read" | "other") {
        return false;
    }
    let Some(name) = tool.get("toolName").or_else(|| tool.get("name")) else {
        return kind == "read";
    };
    name.as_str().is_some_and(|name| {
        matches!(
            name.trim()
                .to_ascii_lowercase()
                .replace(['_', '-'], "")
                .as_str(),
            "read"
                | "readfile"
                | "readtextfile"
                | "readmultiplefiles"
                | "view"
                | "viewfile"
                | "clientviewfile"
                | "openfile"
                | "getfile"
                | "loadfile"
                | "inspectfile"
                | "showfile"
                | "fsget"
                | "fsreadfile"
                | "fsreadtextfile"
                | "readfiles"
                | "fileread"
                | "readskill"
        )
    })
}

/// An activation is only a candidate for read access. The runtime must still
/// verify the arguments, the instance root and the on-disk skill manifest.
pub fn is_skill_activation(tool: &Value) -> bool {
    let recognized = |name: &str| {
        matches!(
            name.trim().to_ascii_lowercase().as_str(),
            "skill"
                | "activate_skill"
                | "activateskill"
                | "activate skill"
                | "load_skill"
                | "loadskill"
                | "load skill"
                | "use_skill"
                | "useskill"
        )
    };
    let kind = tool["kind"].as_str().unwrap_or("other");
    if !matches!(kind, "other" | "read") && !recognized(kind) {
        return false;
    }
    if let Some(name) = tool.get("toolName").or_else(|| tool.get("name")) {
        return name.as_str().is_some_and(recognized);
    }
    recognized(kind) || tool["title"].as_str().is_some_and(recognized)
}

/// Evaluates ACP `session/request_permission` policy. Read-only mode always denies
/// non-`read|search|think` tools even when `runtime_mode` is `Auto` or `FullAccess`.
pub fn evaluate_permission_policy(
    read_only: bool,
    runtime_mode: RuntimeMode,
    tool_kind: Option<&str>,
    requires_review: bool,
) -> AcpPermissionDisposition {
    let kind = tool_kind.unwrap_or("other");
    if read_only && !is_acp_read_kind(kind) {
        return AcpPermissionDisposition::Deny;
    }
    if requires_review {
        return AcpPermissionDisposition::Ask;
    }
    if is_acp_read_kind(kind) {
        return AcpPermissionDisposition::Allow;
    }
    match runtime_mode {
        RuntimeMode::ApprovalRequired => AcpPermissionDisposition::Ask,
        RuntimeMode::AutoAcceptEdits => {
            if kind == "edit" {
                AcpPermissionDisposition::Allow
            } else {
                AcpPermissionDisposition::Ask
            }
        }
        RuntimeMode::Auto | RuntimeMode::FullAccess => AcpPermissionDisposition::Allow,
    }
}

/// Option ids are opaque. A selection must identify exactly one offered option.
pub fn valid_permission_options(options: &[Value]) -> bool {
    let mut ids = std::collections::HashSet::new();
    (1..=128).contains(&options.len())
        && options.iter().all(|option| {
            option["optionId"].as_str().is_some_and(|id| {
                id.len() <= 1024
                    && !id.trim().is_empty()
                    && !id.contains(char::is_control)
                    && ids.insert(id)
            }) && option
                .get("kind")
                .is_none_or(|kind| kind.as_str().is_some_and(|kind| !kind.trim().is_empty()))
        })
}

/// Builds the response payload for `session/request_permission` (`selected` vs `cancelled`).
pub fn build_permission_response(
    selected_option_id: Option<&str>,
    offered_options: &[Value],
) -> Value {
    let Some(option_id) = selected_option_id.filter(|_| valid_permission_options(offered_options))
    else {
        return json!({ "outcome": { "outcome": "cancelled" } });
    };
    let selected = offered_options
        .iter()
        .find(|opt| opt["optionId"] == option_id);
    if selected.is_some_and(|opt| match opt["kind"].as_str() {
        Some("reject_always") => false,
        Some("reject_once") => {
            offered_options
                .iter()
                .filter(|opt| opt["kind"] == "reject_once")
                .count()
                == 1
        }
        _ => true,
    }) {
        json!({ "outcome": { "outcome": "selected", "optionId": option_id } })
    } else {
        json!({ "outcome": { "outcome": "cancelled" } })
    }
}

#[cfg(test)]
mod tests;

/// Builds the ACP MCP bridge environment map and stdio server definition.
pub fn build_acp_mcp_bridge_env(
    thread_id: &str,
    endpoint: &str,
    authorization_header: &str,
    node_command: &str,
    entrypoint: Option<&str>,
) -> (Vec<(String, String)>, AcpMcpServerConfig) {
    let mut process_env = vec![
        (COOP_CODE_THREAD_ID_ENV.to_owned(), thread_id.to_owned()),
        (
            COOP_CODE_ACP_MCP_ENDPOINT_ENV.to_owned(),
            endpoint.to_owned(),
        ),
        (
            COOP_CODE_ACP_MCP_AUTHORIZATION_ENV.to_owned(),
            authorization_header.to_owned(),
        ),
        (
            COOP_CODE_ACP_MCP_NODE_ENV.to_owned(),
            node_command.to_owned(),
        ),
    ];
    let mut bridge_args = Vec::new();
    if let Some(ep) = entrypoint.filter(|s| !s.is_empty()) {
        process_env.push((COOP_CODE_ACP_MCP_ENTRYPOINT_ENV.to_owned(), ep.to_owned()));
        bridge_args.push(ep.to_owned());
    }
    bridge_args.push("acp-mcp-bridge".to_owned());

    let server = AcpMcpServerConfig::stdio(
        "coop-code",
        node_command,
        bridge_args,
        vec![
            AcpNameValue {
                name: ELECTRON_RUN_AS_NODE_ENV.to_owned(),
                value: "1".to_owned(),
            },
            AcpNameValue {
                name: COOP_CODE_ACP_MCP_ENDPOINT_ENV.to_owned(),
                value: endpoint.to_owned(),
            },
            AcpNameValue {
                name: COOP_CODE_ACP_MCP_AUTHORIZATION_ENV.to_owned(),
                value: authorization_header.to_owned(),
            },
        ],
    );
    (process_env, server)
}

/// Returns `true` when an ACP agent must receive Coop's MCP endpoint over HTTP rather than
/// stdio (for example Command Code on Windows, where `cmd.exe` splits unquoted paths with spaces).
pub fn prefers_http_mcp_transport(command_path: &str, command_args: &[String]) -> bool {
    let executable = command_path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let exe_stem = executable.strip_suffix(".exe").unwrap_or(&executable);
    if matches!(exe_stem, "cmdc" | "command-code" | "commandcode") {
        return true;
    }
    command_args.iter().any(|arg| {
        let lower = arg.replace('\\', "/").to_ascii_lowercase();
        lower.contains("/node_modules/command-code/")
            || lower.starts_with("node_modules/command-code/")
            || lower.ends_with("/command-code/dist/index.mjs")
            || lower.ends_with("/command-code/dist/cli.mjs")
            || lower == "command-code/dist/index.mjs"
            || lower == "command-code/dist/cli.mjs"
    })
}

/// Shared ACP raw-frame normalizer mapping `session/update`, permissions, and unknown frames.
pub fn normalize_acp_frame(
    driver: &str,
    raw: &Value,
) -> Result<Vec<ProviderAdapterEvent>, AcpProviderError> {
    let obj = raw
        .as_object()
        .ok_or_else(|| AcpProviderError::MalformedFrame {
            reason: "raw ACP frame must be a JSON object".to_owned(),
        })?;
    let method = obj.get("method").and_then(Value::as_str);
    let params = obj.get("params").unwrap_or(raw);
    let mut extra = Map::new();
    if let Some(meta) = params.get("_meta") {
        extra.insert("_meta".to_owned(), meta.clone());
    }
    if let Some(m) = method {
        if crate::ClientRequest::classify(driver, m).is_some() {
            if !crate::is_root_frame(raw) {
                return Ok(Vec::new());
            }
            return Ok(vec![ProviderAdapterEvent::RuntimeRequestUpdated {
                driver: driver.to_owned(),
                thread_id: None,
                runtime_request: params.clone(),
                extra,
            }]);
        }
        if m == methods::SESSION_UPDATE {
            let update = params.get("update").unwrap_or(params);
            let kind = update
                .get("sessionUpdate")
                .and_then(Value::as_str)
                .unwrap_or("");
            let event = match kind {
                "agent_message_chunk" | "agent_thought_chunk" | "user_message_chunk" => {
                    ProviderAdapterEvent::MessageUpdated {
                        driver: driver.to_owned(),
                        message: update.clone(),
                        extra,
                    }
                }
                "tool_call" | "tool_call_update" => ProviderAdapterEvent::TurnItemUpdated {
                    driver: driver.to_owned(),
                    turn_item: update.clone(),
                    session_scoped: None,
                    extra,
                },
                "plan" | "todo_list" => ProviderAdapterEvent::PlanUpdated {
                    driver: driver.to_owned(),
                    observed_at: None,
                    plan: update.clone(),
                    extra,
                },
                _ => ProviderAdapterEvent::DiagnosticLog {
                    driver: driver.to_owned(),
                    level: DiagnosticLogLevel::Debug,
                    message: format!("acp session/update: {kind}"),
                    frame: Some(raw.clone()),
                    extra,
                },
            };
            return Ok(vec![event]);
        }
    }
    Ok(vec![ProviderAdapterEvent::DiagnosticLog {
        driver: driver.to_owned(),
        level: DiagnosticLogLevel::Debug,
        message: format!("acp frame: {}", method.unwrap_or("unknown")),
        frame: Some(raw.clone()),
        extra,
    }])
}

/// Canonical base capability set shared across all 5 ACP-family drivers.
pub fn base_acp_capabilities() -> coop_provider_core::ProviderCapabilities {
    use coop_provider_core::{
        ApprovalCapabilities, CheckpointCapabilities, ContextCapabilities, IdentityCapabilities,
        NativeRefStrength, PlanningCapabilities, ProviderCapabilities, RuntimePolicyCapabilities,
        RuntimePolicyEnforcement, SessionCapabilities, StreamingCapabilities, SubagentCapabilities,
        TerminalStatusQuality, ThreadCapabilities, ToolCapabilities, TurnCapabilities,
    };
    ProviderCapabilities {
        sessions: SessionCapabilities {
            supports_provider_switching_via_handoff: true,
            ..SessionCapabilities::default()
        },
        threads: ThreadCapabilities {
            can_create_empty_thread: true,
            can_rollback_thread: true,
            exposes_native_thread_id: true,
            ..ThreadCapabilities::default()
        },
        turns: TurnCapabilities {
            emits_turn_started: true,
            emits_turn_completed: true,
            supports_interrupt: true,
            supports_native_resume: Some(false),
            supports_steering_by_interrupt_restart: true,
            supports_queued_messages: true,
            terminal_status_quality: TerminalStatusQuality::Strong,
            ..TurnCapabilities::default()
        },
        streaming: StreamingCapabilities {
            streams_assistant_text: true,
            streams_reasoning: true,
            streams_tool_output: true,
            streams_plan_text: false,
            emits_message_completed: true,
        },
        tools: ToolCapabilities {
            exposes_tool_item_ids: true,
            emits_tool_started: true,
            emits_tool_completed: true,
            emits_tool_output: true,
            supports_mcp_tools: true,
            ..ToolCapabilities::default()
        },
        approvals: ApprovalCapabilities {
            supports_command_approval: true,
            supports_file_read_approval: true,
            supports_file_change_approval: true,
            approvals_have_native_request_ids: true,
            approval_callbacks_are_live_only: true,
            ..ApprovalCapabilities::default()
        },
        planning: PlanningCapabilities {
            emits_plan_updated: true,
            emits_todo_list: true,
            emits_proposed_plan: false,
            supports_structured_questions: true,
            ..PlanningCapabilities::default()
        },
        subagents: SubagentCapabilities::default(),
        context: ContextCapabilities {
            accepts_synthetic_user_context: true,
            can_generate_summaries: true,
            can_consume_handoff_summaries: true,
            supports_delta_handoff: true,
            supports_full_thread_handoff: true,
            ..ContextCapabilities::default()
        },
        checkpointing: CheckpointCapabilities {
            app_can_checkpoint_filesystem: true,
            supports_nested_checkpoint_scopes: true,
            provider_can_rollback_conversation: false,
            provider_rollback_returns_snapshot: true,
            provider_can_read_conversation_snapshot: false,
        },
        identity: IdentityCapabilities {
            native_thread_ids: NativeRefStrength::Strong,
            native_turn_ids: NativeRefStrength::Weak,
            native_item_ids: NativeRefStrength::Weak,
            native_request_ids: NativeRefStrength::Weak,
        },
        runtime_policy: RuntimePolicyCapabilities {
            enforcement: RuntimePolicyEnforcement::ClientBoundary,
        },
    }
}

/// Builds a process-guarded `SpawnSpec` for an ACP agent subprocess with parent-death cleanup.
pub fn build_acp_spawn_spec(
    program: impl Into<std::path::PathBuf>,
    args: impl IntoIterator<Item = impl Into<std::ffi::OsString>>,
    cwd: Option<std::path::PathBuf>,
    envs: impl IntoIterator<Item = (impl Into<std::ffi::OsString>, impl Into<std::ffi::OsString>)>,
) -> coop_process_guard::SpawnSpec {
    coop_process_guard::SpawnSpec {
        program: program.into(),
        args: args.into_iter().map(Into::into).collect(),
        cwd,
        env_clear: true,
        envs: coop_provider_core::process_env::provider_environment(
            envs.into_iter().map(|(k, v)| (k.into(), v.into())),
        ),
        kill_on_parent_death: true,
        hide_window: true,
        extra_pipes: 0,
    }
}
