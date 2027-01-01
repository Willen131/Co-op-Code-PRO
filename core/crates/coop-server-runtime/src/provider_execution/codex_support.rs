//! Codex options validation, turn parameter construction, managed environment, and error classification.
use super::{Job, mcp_apps};
use crate::EventSink;
use crate::provider_execution::exec_error::{ExecResult, extract_json_error};
use crate::provider_execution::plan_context;
use coop_provider_codex::{
    ApprovalRequestMethod, CyberAccessProgram, JsonRpcError, JsonRpcId, JsonRpcRouter,
    TurnStartParamsInput, build_turn_start_params,
};
use serde_json::{Value, json};
use std::path::Path;

pub(in crate::provider_execution) fn supported_options(v: &Value) -> bool {
    crate::provider_execution::validate_driver_options("codex", v).is_ok()
}

pub(super) fn turn_params(job: &Job, thread_id: String, sink: &EventSink) -> Value {
    let selection = job.effective_selection();
    let option = |id: &str| {
        selection["options"]
            .as_array()?
            .iter()
            .find(|o| o["id"] == id)?["value"]
            .as_str()
            .map(str::to_owned)
    };
    build_turn_start_params(&TurnStartParamsInput {
        thread_id,
        input: std::iter::once(json!({
            "type":"text",
            "text":crate::provider_execution::plan_context::provider_prompt(job),
            "text_elements":[]
        }))
            .chain(
                job.images
                    .iter()
                    .map(|p| json!({"type":"localImage","path":p})),
            )
            .collect(),
        cwd: Some(job.cwd.clone()),
        model: selection["model"].as_str().map(str::to_owned),
        summary: None,
        runtime_mode: job.access.mode,
        interaction_mode: job.access.interaction,
        read_only: job.access.read_only,
        approval_policy: None,
        sandbox_policy: None,
        effort: option("reasoningEffort"),
        service_tier: option("serviceTier"),
        collaboration_mode: None,
        additional_context: mcp_apps::context(sink, &job.thread),
        cyber_access_program: option("cyberAccessProgram")
            .map(|value| CyberAccessProgram(Value::String(value))),
    })
}

pub(in crate::provider_execution) fn environment(
    home: Option<&Path>,
    variables: &[(String, String)],
    require_auth: bool,
) -> ExecResult<Vec<(std::ffi::OsString, std::ffi::OsString)>> {
    let mut env = super::super::native::sanitized_process_env(variables, &[]);
    if let Some(home) = home {
        let creds = home.join("auth.json");
        match creds.symlink_metadata() {
            Ok(meta) if meta.is_file() && !meta.is_symlink() && meta.len() > 0 => {}
            Err(err) if !require_auth && err.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err("Managed Codex sign-in required".into()),
        }
        env.retain(|(key, _)| !key.eq_ignore_ascii_case("CODEX_HOME"));
        env.push(("CODEX_HOME".into(), home.as_os_str().to_owned()));
    }
    Ok(env)
}

pub(super) fn terminal_failure(error: &Value) -> coop_provider_core::ProviderFailure {
    use coop_provider_core::{ProviderFailure, ProviderFailureClass as Class};
    let mut failure =
        ProviderFailure::from_error(error, error["message"].as_str().unwrap_or_default());
    // Only persist the public Codex error category, never the raw diagnostic.
    failure.message = match failure.class {
        Class::UsageLimit => "Codex usage limit reached",
        Class::TransportError => "Codex connection failed",
        Class::PermissionError => "Codex authentication or permission denied",
        _ => "Codex turn failed",
    }
    .to_owned();
    failure
}

pub(super) fn format_rpc_error(method: Option<&str>, err: &JsonRpcError) -> String {
    let label = method.unwrap_or("request");
    let msg = err.message.trim();
    let detail = err.data.as_ref().and_then(extract_json_error);
    match (msg.is_empty(), detail) {
        (false, Some(d)) if !msg.contains(&d) => {
            format!("Codex rejected {label} (code {}): {msg} ({d})", err.code)
        }
        (false, _) => format!("Codex rejected {label} (code {}): {msg}", err.code),
        (true, Some(d)) => format!("Codex rejected {label} (code {}): {d}", err.code),
        (true, None) => format!("Codex rejected {label} (code {})", err.code),
    }
}

const CODEX_DIRECT_ONLY_COOP_TOOLS: &[&str] = &[
    "coop_thread_wait",
    "delegate_task",
    "api_delegate",
    "task_plan",
];

pub(super) fn thread_params(job: &Job, tools: Option<&super::TurnTools>) -> (Value, Vec<String>) {
    let defaults =
        coop_provider_codex::codex_runtime_mode_defaults(job.access.mode, job.access.read_only);
    let sandbox = match defaults.sandbox_policy["type"].as_str() {
        Some("dangerFullAccess") => "danger-full-access",
        Some("workspaceWrite") => "workspace-write",
        _ => "read-only",
    };
    let mcp_servers = tools.map(|t| {
        coop_provider_codex::build_codex_mcp_server_config(
            &t.session.endpoint,
            Some(&t.session.raw_token),
            CODEX_DIRECT_ONLY_COOP_TOOLS,
        )
    });
    // Trust only the registrations issued with this turn's bearer.
    let trusted_mcp_servers = mcp_servers
        .as_ref()
        .and_then(Value::as_object)
        .map(|servers| servers.keys().cloned().collect())
        .unwrap_or_default();
    let mut extra = serde_json::Map::new();
    let task_plan = tools.is_some_and(|t| {
        t.definitions()
            .iter()
            .any(|tool| tool["name"] == "task_plan")
    });
    let section = plan_context::instructions(job, task_plan);
    if !section.is_empty() {
        extra.insert("developerInstructions".into(), json!(section));
    }
    extra.insert("cwd".into(), json!(job.cwd));
    extra.insert("model".into(), job.effective_selection()["model"].clone());
    extra.insert("sandbox".into(), json!(sandbox));
    extra.insert("approvalPolicy".into(), json!(defaults.approval_policy));
    extra.insert(
        "approvalsReviewer".into(),
        json!(defaults.approvals_reviewer),
    );
    let params = if let Some(id) = &job.resume {
        extra.insert("excludeTurns".into(), json!(true));
        coop_provider_codex::build_thread_resume_params_with_mcp(id, mcp_servers.as_ref(), &extra)
    } else {
        coop_provider_codex::turns::apply_thread_config(&mut extra, mcp_servers.as_ref());
        if let Some(tools) = tools {
            extra.insert("dynamicTools".into(), json!(tools.definitions()));
        }
        Value::Object(extra)
    };
    (params, trusted_mcp_servers)
}

pub(super) fn belongs_to_turn(method: &str, params: &Value, thread: &str, id: &str) -> bool {
    let mut matched_thread = false;
    for field in ["threadId", "conversationId"] {
        if let Some(value) = params.get(field) {
            if value.as_str() != Some(thread) {
                return false;
            }
            matched_thread = true;
        }
    }
    if !matched_thread
        || params["thread"]
            .get("id")
            .is_some_and(|value| value.as_str() != Some(thread))
    {
        return false;
    }
    let request = ApprovalRequestMethod::from_wire(method);
    let question = request == Some(ApprovalRequestMethod::ToolRequestUserInput);
    let allow_blank_turn =
        question || request == Some(ApprovalRequestMethod::McpServerElicitationRequest);
    let mut matched_turn = false;
    for value in [&params["turnId"], &params["turn"]["id"]] {
        match value {
            Value::Null => {}
            Value::String(turn) if turn == id => matched_turn = true,
            Value::String(turn) if allow_blank_turn && turn.trim().is_empty() => {}
            _ => return false,
        }
    }
    // A thread-only input request must name this active thread, not just a legacy conversation.
    matched_turn
        || (question && params["threadId"] == thread)
        || matches!(
            request,
            Some(
                ApprovalRequestMethod::CommandExecutionRequestApproval
                    | ApprovalRequestMethod::FileChangeRequestApproval
                    | ApprovalRequestMethod::PermissionsRequestApproval
                    | ApprovalRequestMethod::ExecCommandApproval
                    | ApprovalRequestMethod::ApplyPatchApproval
                    | ApprovalRequestMethod::McpServerElicitationRequest
            )
        )
}

fn log_id(value: &Value) -> Option<&str> {
    value.as_str().filter(|id| {
        id.len() <= 96
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':'))
    })
}

pub(super) fn reject_unmatched_request(
    rpc: &JsonRpcRouter,
    request_id: &JsonRpcId,
    method: &str,
    params: &Value,
) -> ExecResult<String> {
    let label = match method {
        "item/tool/call" => method,
        _ => ApprovalRequestMethod::from_wire(method).map_or("unknown", |m| m.as_wire()),
    };
    tracing::warn!(
        method = label,
        thread_id = ?log_id(&params["threadId"]),
        conversation_id = ?log_id(&params["conversationId"]),
        turn_id = ?log_id(&params["turnId"]),
        nested_turn_id = ?log_id(&params["turn"]["id"]),
        "Codex request does not belong to active turn"
    );
    rpc.encode_error_response(
        request_id,
        &JsonRpcError {
            code: -32602,
            message: "Codex request does not belong to active turn".into(),
            data: None,
        },
    )
    .map_err(|_| "Codex request rejection encoding failed".into())
}

#[cfg(test)]
#[test]
fn request_routing_requires_consistent_explicit_ids() {
    for method in ["item/tool/call", "item/tool/requestUserInput"] {
        assert!(belongs_to_turn(
            method,
            &json!({"threadId":"t","turn":{"id":"a"}}),
            "t",
            "a"
        ));
        assert!(!belongs_to_turn(
            method,
            &json!({"conversationId":"t"}),
            "t",
            "a"
        ));
        assert!(!belongs_to_turn(
            method,
            &json!({"threadId":"t","turnId":"other"}),
            "t",
            "a"
        ));
    }
    assert!(!belongs_to_turn(
        "item/tool/call",
        &json!({"threadId":"t"}),
        "t",
        "a"
    ));
    assert!(!belongs_to_turn(
        "item/tool/call",
        &json!({"threadId":"t","turnId":" "}),
        "t",
        "a"
    ));
    for params in [
        json!({}),
        json!({"turnId":"a"}),
        json!({"threadId":"other","turnId":"a"}),
        json!({"conversationId":"other","turnId":"a"}),
        json!({"threadId":"t","conversationId":"other","turnId":"a"}),
        json!({"threadId":"t","thread":{"id":"other"},"turnId":"a"}),
        json!({"threadId":"other","conversationId":"t","turnId":"a"}),
        json!({"threadId":"t","turnId":"a","turn":{"id":"b"}}),
        json!({"threadId":"t","turnId":"b","turn":{"id":"a"}}),
        json!({"threadId":"t","turn":{"id":false}}),
        json!({"threadId":"t","turnId":" "}),
    ] {
        assert!(!belongs_to_turn("execCommandApproval", &params, "t", "a"));
    }
}

#[cfg(test)]
#[test]
fn logged_request_ids_exclude_malformed_and_unbounded_fields() {
    assert_eq!(log_id(&json!("turn-42")), Some("turn-42"));
    for value in [
        json!("thread\nsecond log line"),
        json!("Bearer private"),
        json!("a".repeat(97)),
        json!({"id":"nested"}),
    ] {
        assert_eq!(log_id(&value), None);
    }
}

#[cfg(test)]
#[test]
fn approvals_and_elicitation_can_omit_the_turn_on_the_active_thread() {
    for method in [
        "mcpServer/elicitation/request",
        "item/tool/requestUserInput",
    ] {
        assert!(belongs_to_turn(method, &json!({"threadId":"t"}), "t", "a"));
        for turn in [json!(null), json!(" "), json!("a")] {
            assert!(belongs_to_turn(
                method,
                &json!({"threadId":"t","turnId":turn}),
                "t",
                "a"
            ));
        }
        for turn in [json!(1), json!(false), json!("b"), json!(" a ")] {
            assert!(!belongs_to_turn(
                method,
                &json!({"threadId":"t","turnId":turn}),
                "t",
                "a"
            ));
        }
        assert!(!belongs_to_turn(
            method,
            &json!({"threadId":"other"}),
            "t",
            "a"
        ));
        assert!(!belongs_to_turn(
            method,
            &json!({"threadId":"t","turnId":" ","turn":{"id":"other"}}),
            "t",
            "a"
        ));
    }
    for method in [
        "execCommandApproval",
        "applyPatchApproval",
        "item/commandExecution/requestApproval",
        "item/fileChange/requestApproval",
        "item/permissions/requestApproval",
    ] {
        assert!(belongs_to_turn(method, &json!({"threadId":"t"}), "t", "a"));
        assert!(belongs_to_turn(
            method,
            &json!({"conversationId":"t"}),
            "t",
            "a"
        ));
    }
}
