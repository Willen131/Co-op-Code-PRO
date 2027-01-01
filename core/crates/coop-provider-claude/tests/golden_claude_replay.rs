use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use coop_provider_claude::{
    CLAUDE_READ_ONLY_ALLOWED_TOOLS, ClaudeDriver, ClaudeHistory, MAX_WIN32_CMDLINE_UTF16_UNITS,
    can_use_tool_response, claude_resume_session_at, control, history, launch_args,
    prepare_windows_args, stream_json, user_frame, windows_command_line_utf16_units,
};
use coop_provider_core::{
    ProviderAdapterEvent as Event, ProviderDriver, ProviderFailureClass, ProviderTurnRequest,
    TurnTerminalSuccessStatus as Status,
};
use serde_json::{Value, json};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> std::io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "coop-golden-{prefix}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn turn_request(read_only: bool, options: Value) -> TestResult<ProviderTurnRequest> {
    Ok(serde_json::from_value(json!({
        "threadId": "thread-claude-1",
        "turnId": "turn-claude-1",
        "model": "sonnet",
        "prompt": "/goal summarize changes",
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "readOnly": read_only,
        "mcpEndpoint": "http://127.0.0.1:43123/mcp",
        "mcpAuthToken": "mcp-secret-token",
        "options": options
    }))?)
}

fn replay_lines(driver: &ClaudeDriver, lines: &[Value]) -> TestResult<Vec<Event>> {
    let mut events = Vec::new();
    for frame in lines {
        let wire = stream_json::encode_frame(frame)?;
        assert_eq!(wire.iter().filter(|b| **b == b'\n').count(), 1);
        let decoded = stream_json::decode_frame(&wire)?;
        events.extend(driver.normalize_raw_frame(&decoded)?);
    }
    Ok(events)
}

#[test]
fn plan_keeps_questions_live_without_enabling_writes() -> TestResult {
    let mut req = turn_request(true, json!({}))?;
    req.interaction_mode = coop_primitives::InteractionMode::Plan;
    let driver = ClaudeDriver::for_turn(&req);
    let args = launch_args("claude", &req, &std::env::current_dir()?)?.args;
    let tools = args
        .windows(2)
        .find(|w| w[0] == "--tools")
        .ok_or("missing tools")?;
    assert!(tools[1].split(',').any(|t| t == "AskUserQuestion"));
    assert!(tools[1].split(',').any(|t| t == "ExitPlanMode"));
    assert!(!tools[1].split(',').any(|t| t == "Bash"));
    for (tool, denied) in [("AskUserQuestion", false), ("Write", true)] {
        let frame = json!({"type":"control_request","request_id":"id","request":{
            "subtype":"can_use_tool","tool_name":tool,"input":{},"decision":{"behavior":"allow"}
        }});
        let events = driver.normalize_raw_frame(&frame)?;
        let [
            Event::RuntimeRequestUpdated {
                runtime_request, ..
            },
        ] = events.as_slice()
        else {
            return Err("missing request".into());
        };
        assert_eq!(runtime_request.get("decision").is_some(), denied);
        if denied {
            assert_eq!(runtime_request["decision"]["behavior"], "deny");
        }
    }
    Ok(())
}

#[test]
fn exit_plan_needs_a_fresh_decision_without_granting_write_access() -> TestResult {
    for (read_only, plan) in [(true, false), (false, true), (false, false)] {
        let mut req = turn_request(read_only, json!({}))?;
        if plan {
            req.interaction_mode = coop_primitives::InteractionMode::Plan;
        }
        let driver = ClaudeDriver::for_turn(&req);
        let restricted = read_only || plan;
        for (idx, tool) in [
            "ExitPlanMode",
            "exitPlanMode",
            "EXIT_PLAN_MODE",
            "exit-plan-mode",
        ]
        .into_iter()
        .enumerate()
        {
            let id = format!("exit-{idx}");
            let mut frame = json!({"type":"control_request","request_id":id,"request":{
                "subtype":"can_use_tool","tool_name":tool,"tool_use_id":"tool-1",
                "input":{"plan":"Review changes","allowedPrompts":[]},
                "decision":{"behavior":"allow"},
                "permission_suggestions":[{"type":"addRules","behavior":"allow",
                    "destination":"session","rules":[{"toolName":tool}]}]
            }});
            if idx == 1 {
                let body = frame["request"].as_object_mut().ok_or("missing body")?;
                body.remove("tool_name");
                body.insert("toolName".into(), json!(tool));
            }
            let events = replay_lines(&driver, std::slice::from_ref(&frame))?;
            assert!(
                matches!(events.as_slice(), [Event::RuntimeRequestUpdated { runtime_request, .. }]
                if runtime_request["requestId"] == id && runtime_request.get("decision").is_none())
            );
            assert!(control::session_rule(&frame["request"]).is_none());
            let response = can_use_tool_response(&frame, restricted, true)?;
            assert_eq!(response["response"]["request_id"], id);
            assert_eq!(
                response["response"]["response"],
                json!({"behavior":"allow","updatedInput":frame["request"]["input"]})
            );
            let denied = can_use_tool_response(&frame, restricted, false)?;
            assert_eq!(denied["response"]["response"]["behavior"], "deny");
        }
        for tool in [
            "Write",
            "Bash",
            "Edit",
            "ExitPlanModeExtra",
            "mcp__x__ExitPlanMode",
        ] {
            let frame = json!({"type":"control_request","request_id":"next","request":{
                "subtype":"can_use_tool","tool_name":tool,"input":{}
            }});
            let events = replay_lines(&driver, &[frame])?;
            assert!(
                matches!(events.as_slice(), [Event::RuntimeRequestUpdated { runtime_request, .. }]
                if (runtime_request["decision"]["behavior"] == "deny") == restricted)
            );
        }
    }
    Ok(())
}

#[test]
fn golden_control_handshake_and_can_use_tool_policy() -> TestResult {
    let controls = [
        control::initialize("req-init", Some("Replay Session")),
        control::mcp_set_servers(
            "req-mcp",
            json!({"coop-code":{"type":"http","url":"http://127.0.0.1/mcp"}}),
        ),
        control::set_model("req-model", "claude-sonnet-4-5"),
        control::set_permission_mode("req-mode", "plan"),
        control::interrupt("req-int"),
        control::stop_task("req-stop", "task-7"),
        control::get_usage("req-usage"),
    ];
    for frame in &controls {
        let bytes = stream_json::encode_frame(frame)?;
        assert_eq!(stream_json::decode_frame(&bytes)?, *frame);
        assert_eq!(frame["type"], "control_request");
    }
    assert_eq!(controls[0]["request"]["subtype"], "initialize");
    assert_eq!(controls[1]["request"]["subtype"], "mcp_set_servers");

    let driver = ClaudeDriver::for_turn(&turn_request(true, json!({}))?);
    let ok_resp = json!({
        "type": "control_response",
        "response": {"subtype": "success", "request_id": "req-init", "response": {}}
    });
    let err_resp = json!({
        "type": "control_response",
        "response": {"subtype": "error", "request_id": "req-usage", "error": "usage failed"}
    });
    let emitted = replay_lines(&driver, &[ok_resp, err_resp])?;
    assert_eq!(emitted.len(), 2);

    let read_req = json!({
        "type": "control_request",
        "request_id": "perm-allow",
        "request": {"subtype": "can_use_tool", "tool_name": "Read", "input": {"file_path": "lib.rs"}}
    });
    let allow = can_use_tool_response(&read_req, false, true)?;
    assert_eq!(allow["response"]["response"]["behavior"], "allow");
    assert_eq!(
        allow["response"]["response"]["updatedInput"],
        json!({"file_path": "lib.rs"})
    );
    let deny = can_use_tool_response(&read_req, false, false)?;
    assert_eq!(deny["response"]["response"]["behavior"], "deny");

    for allowed in CLAUDE_READ_ONLY_ALLOWED_TOOLS {
        let req = json!({
            "type": "control_request",
            "request_id": format!("ro-{allowed}"),
            "request": {"subtype": "can_use_tool", "tool_name": allowed, "input": {}}
        });
        assert_eq!(
            can_use_tool_response(&req, true, true)?["response"]["response"]["behavior"],
            "allow"
        );
    }
    for blocked in ["Write", "Edit", "Bash", "ReadExtra"] {
        let req = json!({
            "type": "control_request",
            "request_id": format!("ro-{blocked}"),
            "request": {"subtype": "can_use_tool", "tool_name": blocked, "input": {"cmd": "rm"}}
        });
        let resp = can_use_tool_response(&req, true, true)?;
        assert_eq!(resp["response"]["response"]["behavior"], "deny");
        let events = driver.normalize_raw_frame(&req)?;
        assert!(matches!(
            events.as_slice(),
            [Event::RuntimeRequestUpdated { runtime_request, .. }]
                if runtime_request["decision"]["behavior"] == "deny"
                    && runtime_request["requestId"] == format!("ro-{blocked}")
        ));
    }
    let bad = json!({"type":"control_request","request_id":"b","request":{"subtype":"can_use_tool","tool_name":"Read","input":"nope"}});
    assert!(can_use_tool_response(&bad, false, true).is_err());
    Ok(())
}

#[test]
fn golden_stream_json_deltas_no_duplication_and_result_is_error() -> TestResult {
    let driver = ClaudeDriver::for_turn(&turn_request(false, json!({"runOrdinal": 1}))?);
    let transcript = [
        json!({"type":"system","subtype":"init","session_id":"sess-g1","turn_id":"turn-g1"}),
        json!({"type":"stream_event","session_id":"sess-g1","event":{"type":"message_start","message":{"id":"msg-1"}}}),
        json!({"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello, "}}}),
        json!({"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"world"}}}),
        json!({"type":"stream_event","event":{"type":"content_block_delta","index":1,"delta":{"type":"thinking_delta","thinking":"plan "}}}),
        json!({"type":"stream_event","event":{"type":"content_block_delta","index":1,"delta":{"type":"thinking_delta","thinking":"step"}}}),
        json!({"type":"stream_event","event":{"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"tu-1","name":"Read","input":{}}}}),
        json!({"type":"stream_event","event":{"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}}),
        json!({"type":"stream_event","event":{"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"\"a.rs\"}"}}}),
    ];
    let events = replay_lines(&driver, &transcript)?;
    let streamed_text: String = events
        .iter()
        .filter_map(|e| match e {
            Event::MessageUpdated { message, .. } => message["text"].as_str(),
            _ => None,
        })
        .collect();
    assert_eq!(streamed_text, "Hello, world");

    let full_assistant = json!({
        "type": "assistant",
        "session_id": "sess-g1",
        "message": {
            "id": "msg-1",
            "content": [
                {"type": "text", "text": "Hello, world!"},
                {"type": "thinking", "thinking": "plan step"},
                {"type": "tool_use", "id": "tu-1", "name": "Read", "input": {"path": "a.rs"}}
            ]
        }
    });
    let suffix_events = replay_lines(&driver, std::slice::from_ref(&full_assistant))?;
    assert!(matches!(
        suffix_events.as_slice(),
        [Event::MessageUpdated { message, .. }] if message["text"] == "!"
    ));
    assert!(replay_lines(&driver, &[full_assistant])?.is_empty());

    let tool_res = json!({
        "type": "user",
        "message": {"id": "u-1", "content": [{"type": "tool_result", "tool_use_id": "tu-1", "content": "ok"}]}
    });
    assert!(matches!(
        replay_lines(&driver, &[tool_res])?.as_slice(),
        [Event::TurnItemUpdated { turn_item, .. }] if turn_item["tool_use_id"] == "tu-1"
    ));

    let auth_error = json!({
        "type": "result",
        "subtype": "success",
        "is_error": true,
        "api_error_status": 401,
        "result": "Failed to authenticate"
    });
    let failed = replay_lines(&driver, &[auth_error])?;
    assert!(matches!(
        failed.as_slice(),
        [Event::TurnTerminalFailed { failure, .. }]
            if failure.class == ProviderFailureClass::PermissionError
                && failure.code.as_deref() == Some("401")
                && failure.message == "Failed to authenticate"
                && failure.retryable == Some(false)
    ));

    let recovery = [
        json!({"type":"system","subtype":"init","session_id":"sess-g1","turn_id":"turn-g2"}),
        json!({"type":"assistant","message":{"id":"msg-2","content":"recovered"}}),
        json!({"type":"result","subtype":"success","is_error":false,"result":"recovered"}),
    ];
    let ok_events = replay_lines(&driver, &recovery)?;
    assert!(matches!(
        ok_events.last(),
        Some(Event::TurnTerminalCompleted { status: Status::Completed, .. })
    ));
    Ok(())
}

#[test]
fn golden_background_subagent_wakeup_and_late_completion() -> TestResult {
    let driver = ClaudeDriver::new();
    let initial = [
        json!({"type":"system","subtype":"init","session_id":"sess-bg","turn_id":"turn-bg"}),
        json!({"type":"system","subtype":"task_started","task_id":"sub-1"}),
        json!({"type":"stream_event","parent_tool_use_id":null,"event":{"type":"message_start","message":{"id":"m-root"}}}),
        json!({"type":"stream_event","parent_tool_use_id":null,"event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"ROOT_STARTED"}}}),
        json!({"type":"stream_event","parent_tool_use_id":"tu-agent-1","event":{"type":"message_start","message":{"id":"m-sub"}}}),
        json!({"type":"stream_event","parent_tool_use_id":"tu-agent-1","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"SUB_STEP_1"}}}),
    ];
    let events = replay_lines(&driver, &initial)?;
    assert!(events.iter().any(|e| matches!(
        e, Event::BackgroundWorkUpdated { pending: true, .. }
    )));
    assert!(events.iter().any(|e| matches!(
        e, Event::MessageUpdated { message, extra, .. }
            if message["text"] == "ROOT_STARTED" && extra["parent_tool_use_id"] == Value::Null
    )));
    assert!(events.iter().any(|e| matches!(
        e, Event::MessageUpdated { message, extra, .. }
            if message["text"] == "SUB_STEP_1" && extra["parent_tool_use_id"] == "tu-agent-1"
    )));

    let early_fail = replay_lines(
        &driver,
        &[
            json!({"type":"system","subtype":"task_progress","task_id":"sub-2"}),
            json!({"type":"result","subtype":"success","is_error":true,"result":"rate limited","api_error_status":429}),
        ],
    )?;
    assert!(matches!(
        early_fail.last(),
        Some(Event::TurnTerminalFailed {
            failure,
            child_turns_continue: Some(true),
            ..
        }) if failure.class == ProviderFailureClass::UsageLimit && failure.retryable == Some(true)
    ));

    let wake_one = replay_lines(
        &driver,
        &[json!({"type":"system","subtype":"task_notification","task_id":"sub-1","status":"completed"})],
    )?;
    assert!(matches!(
        wake_one.last(),
        Some(Event::BackgroundWorkUpdated { pending: true, .. })
    ));
    let wake_two = replay_lines(
        &driver,
        &[json!({"type":"system","subtype":"task_notification","task_id":"sub-2","status":"completed"})],
    )?;
    assert!(matches!(
        wake_two.last(),
        Some(Event::BackgroundWorkUpdated { pending: false, .. })
    ));
    let roster_on = replay_lines(
        &driver,
        &[json!({"type":"system","subtype":"background_tasks_changed","tasks":[{"id":"mon-1"}]})],
    )?;
    assert!(matches!(
        roster_on.as_slice(),
        [Event::BackgroundWorkUpdated { pending: true, .. }]
    ));
    let roster_off = replay_lines(
        &driver,
        &[json!({"type":"system","subtype":"background_tasks_changed","tasks":[]})],
    )?;
    assert!(matches!(
        roster_off.as_slice(),
        [Event::BackgroundWorkUpdated { pending: false, .. }]
    ));
    Ok(())
}

#[test]
fn golden_history_interrupted_rollback_and_fork() -> TestResult {
    let dir = TempDir::new("claude-hist")?;
    let project = dir.0.join("projects").join("workspace-hash");
    fs::create_dir_all(project.join("sess_main/subagents"))?;
    let rows = [
        json!({"type":"user","sessionId":"sess_main","uuid":"u1","message":{"content":"start"}}),
        json!({"type":"assistant","sessionId":"sess_main","uuid":"a1","parentUuid":"u1","message":{"content":[{"type":"text","text":"working"}]}}),
        json!({"type":"user","sessionId":"sess_main","uuid":"rej1","parentUuid":"a1","message":{"content":[{"type":"tool_result","is_error":true,"content":"The user doesn't want to proceed with this tool use. cancelled"}]}}),
        json!({"type":"user","sessionId":"sess_main","uuid":"int1","parentUuid":"rej1","message":{"content":"[Request interrupted by user for tool use]"}}),
        json!({"type":"assistant","sessionId":"sess_main","uuid":"branch2","parentUuid":"u1","message":{"content":[]}}),
    ];
    let src_path = project.join("sess_main.jsonl");
    let raw = rows
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(&src_path, &raw)?;
    fs::write(
        project.join("sess_main/subagents/agent-sub1.jsonl"),
        rows[0].to_string(),
    )?;

    assert_eq!(claude_resume_session_at(&rows[..4]), Some("a1"));
    assert_eq!(claude_resume_session_at(&rows[..2]), None);
    assert_eq!(
        history::RESUME_ENV,
        [
            ("CLAUDE_CODE_RESUME_INTERRUPTED_TURN", "1"),
            ("CLAUDE_CODE_RESUME_REASON", "user_resume"),
        ]
    );

    let store = ClaudeHistory::new(&dir.0);
    assert_eq!(store.read_agent("sess_main", "sub1")?.len(), 1);
    assert_eq!(store.rollback("sess_main", Some("int1"))?, "a1");
    assert_eq!(store.rollback("sess_main", Some("rej1"))?, "rej1");
    assert_eq!(store.rollback("sess_main", None)?, "branch2");
    assert!(store.rollback("sess_main", Some("unknown")).is_err());
    assert!(store.fork_session("sess_main", "../escape", None).is_err());
    assert_eq!(
        store.fork_session("sess_main", "sess_fork", Some("a1"))?,
        "a1"
    );
    assert!(store.fork_session("sess_main", "sess_fork", None).is_err());
    let forked = store.read_session("sess_fork")?;
    assert_eq!(forked.len(), 2);
    assert_eq!(forked[0]["sessionId"], "sess_fork");
    assert_eq!(forked[0]["parentUuid"], Value::Null);
    assert_eq!(forked[1]["parentUuid"], "u1");
    assert_eq!(fs::read_to_string(&src_path)?, raw);
    Ok(())
}

#[test]
fn golden_windows_over_32kb_utf16_spill_and_raii_cleanup() -> TestResult {
    let tricky = ["", "a b\\", "a\\\"b", "界😄"].map(String::from);
    let expected = "\"c d\" \"\" \"a b\\\\\" \"a\\\\\\\"b\" 界😄\0";
    assert_eq!(
        windows_command_line_utf16_units("c d", &tricky),
        expected.encode_utf16().count()
    );

    let dir = TempDir::new("claude-winargs")?;
    let mut exact = vec!["--system-prompt".to_string(), String::new()];
    let overhead = windows_command_line_utf16_units("claude", &exact) - 2;
    exact[1] = "z".repeat(MAX_WIN32_CMDLINE_UTF16_UNITS - overhead);
    let kept_inline = prepare_windows_args("claude", exact.clone(), &dir.0)?;
    assert!(kept_inline.files.is_empty());

    exact[1].push('z');
    let spilled_one = prepare_windows_args("claude", exact.clone(), &dir.0)?;
    assert_eq!(spilled_one.args[0], "--system-prompt-file");
    let spilled_path = PathBuf::from(&spilled_one.args[1]);
    assert!(spilled_path.is_file());
    assert_eq!(fs::read_to_string(&spilled_path)?, exact[1]);
    drop(spilled_one);
    assert!(!spilled_path.exists());
    assert!(fs::read_dir(&dir.0)?.next().is_none());

    let big_append = "界😄".repeat(16_500);
    let big_settings = "s".repeat(33_000);
    let req = turn_request(
        true,
        json!({
            "thinking": true,
            "appendSystemPrompt": big_append,
            "settings": {"custom": big_settings}
        }),
    )?;
    let prepared = launch_args("claude", &req, &dir.0)?;
    assert_eq!(prepared.files.len(), 2);
    assert!(
        prepared
            .args
            .contains(&"--append-system-prompt-file".to_owned())
    );
    assert!(prepared.args.contains(&"--settings".to_owned()));
    assert!(!prepared.args.iter().any(|arg| arg.contains("mcp-secret-token")
        || arg.contains("/goal")
        || arg.contains("127.0.0.1:43123")
        || arg == "bypassPermissions"));
    let saved_paths: Vec<PathBuf> = prepared.files.iter().map(|g| g.path().to_owned()).collect();
    for path in &saved_paths {
        assert!(path.is_file());
    }
    drop(prepared);
    for path in &saved_paths {
        assert!(!path.exists());
    }
    assert!(fs::read_dir(&dir.0)?.next().is_none());

    let mut unspillable = vec!["--model".to_string(), "m".repeat(33_000)];
    assert!(prepare_windows_args("claude", unspillable.clone(), &dir.0).is_err());
    unspillable.push("a\0b".into());
    assert!(prepare_windows_args("claude", unspillable, &dir.0).is_err());
    assert!(fs::read_dir(&dir.0)?.next().is_none());

    let user = user_frame(req.prompt.as_str(), Some("u-goal-1"));
    let decoded = stream_json::decode_frame(&stream_json::encode_frame(&user)?)?;
    assert_eq!(decoded["message"]["content"], req.prompt);
    assert_eq!(decoded["uuid"], "u-goal-1");
    Ok(())
}
