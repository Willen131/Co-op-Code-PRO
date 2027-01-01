use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use coop_provider_core::{
    ProviderAdapterEvent as Event, ProviderDriver, ProviderFailureClass, ProviderTurnRequest,
};
use serde_json::{Value, json};

use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Fixture(PathBuf);

impl Fixture {
    fn create() -> std::io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "claude-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn windows_utf16_budget_includes_escape_sequences_and_nul() -> TestResult {
    let args = ["", "a b\\", "a\\\"b", "😄"].map(String::from);
    let expected = "\"a b\" \"\" \"a b\\\\\" \"a\\\\\\\"b\" 😄\0";
    assert_eq!(
        windows_command_line_utf16_units("a b", &args),
        expected.encode_utf16().count()
    );
    let dir = Fixture::create()?;
    let mut args = vec!["--system-prompt".to_string(), String::new()];
    let overhead = windows_command_line_utf16_units("claude", &args) - 2;
    args[1] = "a".repeat(MAX_WIN32_CMDLINE_UTF16_UNITS - overhead);
    let at_limit = prepare_windows_args("claude", args.clone(), &dir.0)?;
    assert!(at_limit.files.is_empty());
    args[1].push('a');
    let spilled = prepare_windows_args("claude", args.clone(), &dir.0)?;
    assert_eq!(spilled.args[0], "--system-prompt-file");
    assert_eq!(fs::read_to_string(&spilled.args[1])?, args[1]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&spilled.args[1])?.permissions().mode() & 0o777,
            0o600
        );
    }
    drop(spilled);
    assert!(fs::read_dir(&dir.0)?.next().is_none());
    args.extend(["--model".into(), "m".repeat(32_000)]);
    assert!(prepare_windows_args("claude", args, &dir.0).is_err());
    assert!(fs::read_dir(&dir.0)?.next().is_none());
    Ok(())
}

#[test]
fn secrets_and_user_commands_stay_on_stdin() -> TestResult {
    let req: ProviderTurnRequest = serde_json::from_value(json!({
        "threadId":"t","turnId":"u","model":"opus","prompt":"/goal a\nb",
        "runtimeMode":"full-access","interactionMode":"default","readOnly":true,
        "mcpEndpoint":"http://localhost/mcp","mcpAuthToken":"token-secret",
        "options":{"thinking":true,"fastMode":false,"ultracode":true,
        "settings":{"custom":"x".repeat(32000)},"appendSystemPrompt":"界😄".repeat(16000)}
    }))?;
    let dir = Fixture::create()?;
    let prepared = launch_args("claude", &req, &dir.0)?;
    assert_eq!(prepared.files.len(), 2);
    let value = |flag: &str| prepared.args.windows(2)
        .find(|pair| pair[0] == flag).map(|pair| pair[1].as_str());
    let tools = value("--tools").ok_or("missing read-only tool list")?;
    assert!(tools.split(',').any(|tool| tool == "Skill"));
    assert!(!tools.split(',').any(|tool| matches!(tool, "Bash" | "Write" | "Edit")));
    let appended = value("--append-system-prompt-file").ok_or("missing append file")?;
    assert_eq!(Some(fs::read_to_string(appended)?.as_str()), req.options["appendSystemPrompt"].as_str());
    assert!(
        prepared
            .args
            .contains(&"--append-system-prompt-file".into())
    );
    assert!(!prepared.args.iter().any(|s| s.contains("token-secret")
        || s.contains("/goal")
        || s.contains("localhost")
        || s == "bypassPermissions"));
    let model = model::compile_claude_model_selection(&req.model, &req.options);
    assert_eq!(model.settings["alwaysThinkingEnabled"], true);
    assert_eq!(model.settings["fastMode"], false);
    assert_eq!(model.settings["ultracode"], true);
    let user = user_frame(req.prompt.as_str(), Some("uuid"));
    let encoded = stream_json::encode_frame(&user)?;
    assert_eq!(encoded.iter().filter(|b| **b == b'\n').count(), 1);
    assert_eq!(
        stream_json::decode_frame(&encoded)?["message"]["content"],
        req.prompt
    );
    for tool in [
        "Read",
        "Skill",
        "Glob",
        "Grep",
        "WebSearch",
        "WebFetch",
        "Bash",
        "ReadExtra",
    ] {
        let request = json!({"type":"control_request","request_id":"r","request":{"subtype":"can_use_tool","tool_name":tool,"input":{}}});
        let response = can_use_tool_response(&request, true, true)?;
        let allowed = !matches!(tool, "Bash" | "ReadExtra");
        assert_eq!(
            response["response"]["response"]["behavior"] == "allow",
            allowed
        );
    }
    Ok(())
}

#[test]
fn session_grant_requires_one_explicit_current_tool_rule() -> TestResult {
    let mut frame = json!({"type":"control_request","request_id":"id","request":{
        "subtype":"can_use_tool","tool_name":"Bash","input":{"command":"pwd"},
        "permission_suggestions":[{"type":"addRules","behavior":"allow","destination":"session",
            "rules":[{"toolName":"Bash","ruleContent":"pwd"}]}]
    }});
    let response = control::session_response(&frame)?;
    assert_eq!(
        response["response"]["response"]["updatedPermissions"],
        frame["request"]["permission_suggestions"]
    );
    frame["request"]["permission_suggestions"][0]["destination"] = json!("projectSettings");
    assert!(control::session_response(&frame).is_err());
    frame["request"]["permission_suggestions"][0]["destination"] = json!("session");
    frame["request"]["tool_name"] = json!("Read");
    assert!(control::session_response(&frame).is_err());
    Ok(())
}

#[test]
fn read_only_question_requires_explicit_answers_and_keeps_input() -> TestResult {
    let mut frame = json!({"type":"control_request","request_id":"r","request":{
        "subtype":"can_use_tool","tool_name":"AskUserQuestion",
        "input":{"questions":[{"question":"Pick?"}],"metadata":{"source":"tool"}}
    }});
    let answers = json!({"Pick?":"A, B"});
    assert_eq!(
        can_use_tool_response(&frame, true, true)?["response"]["response"]["behavior"],
        "deny"
    );
    let result = control::question_response(&frame, answers.clone())?;
    assert_eq!(result["response"]["request_id"], "r");
    let input = &result["response"]["response"]["updatedInput"];
    assert_eq!(input["answers"], answers);
    assert_eq!(input["metadata"]["source"], "tool");
    assert!(control::question_response(&frame, json!({"Wrong":"A"})).is_err());
    frame["request"]["tool_name"] = json!("Bash");
    assert!(control::question_response(&frame, answers).is_err());
    Ok(())
}

#[test]
fn duplicate_questions_have_distinct_answers_even_when_suffixes_are_taken() -> TestResult {
    let frame = json!({"type":"control_request","request_id":"r","request":{
        "subtype":"can_use_tool","tool_name":"AskUserQuestion",
        "input":{"questions":[{"question":"Pick?"},{"question":"Pick?","header":"Next"},
            {"question":"Pick? (2)"},{"question":"Pick?"}],"metadata":{"source":"tool"}}
    }});
    let answers = json!({"Pick?":"A, blue","Pick? (3)":"B","Pick? (2)":"C","Pick? (4)":"D"});
    let result = control::question_response(&frame, answers.clone())?;
    let input = &result["response"]["response"]["updatedInput"];
    assert_eq!(input["answers"], answers);
    assert_eq!(input["metadata"], frame["request"]["input"]["metadata"]);
    assert_eq!(input["questions"][1]["header"], "Next");
    for (i, label) in ["Pick?", "Pick? (3)", "Pick? (2)", "Pick? (4)"]
        .iter()
        .enumerate()
    {
        assert_eq!(input["questions"][i]["question"], *label);
    }
    assert!(control::question_response(&frame, json!({"Pick?":"last"})).is_err());
    Ok(())
}

#[test]
fn retry_replay_and_empty_tool_input_preserve_live_block_identity() -> TestResult {
    let driver = ClaudeDriver::new();
    let retry = json!({"type":"system","subtype":"api_retry","attempt":1});
    assert!(matches!(&driver.normalize_raw_frame(&retry)?[..],
        [Event::ProviderSessionUpdated {provider_session,..}] if provider_session["type"] == "api_retry"));
    let mut child = retry;
    child["parent_tool_use_id"] = json!("nested");
    assert!(driver.normalize_raw_frame(&child)?.is_empty());
    let start = json!({"type":"stream_event","event":{"type":"content_block_start","index":0,
        "content_block":{"type":"tool_use","id":"live","name":"List","input":{}}}});
    driver.normalize_raw_frame(&start)?;
    let replay = json!({"type":"assistant","isReplay":true,"message":{"id":"old",
        "content":[{"type":"text","text":"stale"}],"usage":{"output_tokens":400}}});
    assert!(driver.normalize_raw_frame(&replay)?.is_empty());
    let stop = json!({"type":"stream_event","event":{"type":"content_block_stop","index":0}});
    assert!(matches!(&driver.normalize_raw_frame(&stop)?[..],
        [Event::TurnItemUpdated {turn_item,..}] if turn_item["type"] == "tool_input"
            && turn_item["id"] == "live" && turn_item["input"] == json!({})));
    assert!(driver.normalize_raw_frame(&stop)?.is_empty());
    Ok(())
}

#[test]
fn streaming_keeps_parent_and_child_deltas_separate() -> TestResult {
    let driver = ClaudeDriver::new();
    for (parent, text) in [(Value::Null, "root"), (json!("call"), "child")] {
        driver.normalize_raw_frame(&json!({"type":"stream_event","parent_tool_use_id":parent,
            "event":{"type":"message_start","message":{"id":"m"}}}))?;
        let events=driver.normalize_raw_frame(&json!({"type":"stream_event","parent_tool_use_id":parent,
            "event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}}))?;
        assert!(
            matches!(&events[..],[Event::MessageUpdated {message,..}] if message["text"]==text)
        );
    }
    let full =
        json!({"type":"assistant","message":{"id":"m","content":[{"type":"text","text":"root!"}]}});
    let events = driver.normalize_raw_frame(&full)?;
    assert!(matches!(&events[..],[Event::MessageUpdated {message,..}] if message["text"]=="!"));
    assert!(driver.normalize_raw_frame(&full)?.is_empty());
    let tool = json!({"type":"tool_use","id":"id","name":"Read","input":{}});
    for event in [
        json!({"type":"content_block_delta","index":1,"delta":{"type":"thinking_delta","thinking":"thought"}}),
        json!({"type":"content_block_start","index":2,"content_block":tool}),
        json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"x\":1}"}}),
    ] {
        let events = driver.normalize_raw_frame(&json!({"type":"stream_event","event":event}))?;
        assert_eq!(events.len(), 1);
    }
    let all = json!({"type":"assistant","message":{"id":"m","content":[{"type":"text","text":"root!"},
        {"type":"thinking","thinking":"thought"},{"type":"tool_use","id":"id","name":"Read","input":{"x":1}}]}});
    assert!(driver.normalize_raw_frame(&all)?.is_empty());
    Ok(())
}

#[test]
fn native_roster_is_authoritative_and_isolated_by_session() -> TestResult {
    let driver = ClaudeDriver::new();
    driver.normalize_raw_frame(&json!({"type":"system","subtype":"init","session_id":"a"}))?;
    let mut boundary=json!({"type":"system","subtype":"compact_boundary","session_id":"other","compact_metadata":{"pre_tokens":42000}});
    assert!(driver.normalize_raw_frame(&boundary)?.is_empty());
    boundary["session_id"]=json!("a");
    assert!(matches!(&driver.normalize_raw_frame(&boundary)?[..], [Event::TurnItemUpdated{turn_item,..}] if turn_item["type"]=="compaction" && turn_item["metadata"]["pre_tokens"]==42000));
    let summary=json!({"type":"user","isSynthetic":true,"session_id":"a","message":{"role":"user","content":"The summary follows."}});
    assert!(matches!(&driver.normalize_raw_frame(&summary)?[..], [Event::TurnItemUpdated{turn_item,..}] if turn_item["type"]=="compaction_summary" && turn_item["text"]==summary["message"]["content"]));
    assert!(driver.normalize_raw_frame(&summary)?.is_empty());
    let events = driver.normalize_raw_frame(&json!({"type":"system","subtype":"background_tasks_changed",
        "tasks":[{"task_id":"shell","task_type":"local_bash"},{"task_id":"worker","task_type":"local_agent"}]}))?;
    assert_eq!(
        events[0].extra().get("pendingBackgroundTasks"),
        Some(&json!([{"taskId":"shell","kind":"command"}]))
    );
    {
        let mut state = driver.state.lock();
        assert!(state.mark("other", vec!["shell".into()], true).is_none());
        let (matched, marked) = state
            .mark(
                "a",
                vec!["shell".into(), "worker".into(), "shell".into()],
                true,
            )
            .ok_or("missing mark")?;
        assert_eq!(matched, ["shell"]);
        assert_eq!(marked.extra()["pendingBackgroundTasks"][0]["awaited"], true);
        let (_, cleared) = state
            .mark("a", vec!["shell".into()], false)
            .ok_or("missing clear")?;
        assert!(
            cleared.extra()["pendingBackgroundTasks"][0]
                .get("awaited")
                .is_none()
        );
    }
    driver.normalize_raw_frame(&json!({"type":"system","subtype":"task_started","task_type":"local_workflow","task_id":"wf"}))?;
    assert!(driver.state.lock().running_workflow("a", "wf"));
    assert!(!driver.state.lock().running_workflow("other", "wf"));
    assert!(!driver.state.lock().running_workflow("a", "shell"));
    driver.normalize_raw_frame(&json!({"type":"assistant","message":{"id":"m","content":[
        {"type":"tool_use","name":"Monitor","id":"monitor-call","input":{}}]}}))?;
    let foreground=driver.normalize_raw_frame(&json!({"type":"system","subtype":"task_started",
        "task_type":"local_bash","task_id":"build","tool_use_id":"monitor-call","is_backgrounded":false}))?;
    assert!(foreground.is_empty());
    let roster = driver.normalize_raw_frame(
        &json!({"type":"system","subtype":"background_tasks_changed",
        "tasks":[{"task_id":"build","task_type":"local_bash"}]}),
    )?;
    assert_eq!(
        roster[0].extra()["pendingBackgroundTasks"],
        json!([
        {"taskId":"build","nativeItemId":"monitor-call","kind":"monitor","awaited":true}])
    );
    driver.normalize_raw_frame(&json!({"type":"system","subtype":"init","session_id":"b"}))?;
    assert!(!driver.state.lock().running_workflow("b", "wf"));
    let events = driver.normalize_raw_frame(
        &json!({"type":"system","subtype":"task_notification","task_id":"worker"}),
    )?;
    assert!(matches!(
        events.last(),
        Some(Event::BackgroundWorkUpdated { pending: false, .. })
    ));
    Ok(())
}

#[test]
fn failed_success_and_late_task_notification() -> TestResult {
    let driver = ClaudeDriver::new();
    driver.normalize_raw_frame(&json!({"type":"system","subtype":"init","session_id":"s"}))?;
    driver.normalize_raw_frame(&json!({"type":"system","subtype":"task_started","task_id":"a"}))?;
    let events = driver.normalize_raw_frame(
        &json!({"type":"result","subtype":"success","api_error_status":429,"is_error":false}),
    )?;
    assert!(
        matches!(&events[..],[Event::TurnTerminalFailed {failure, child_turns_continue:Some(true),..}] if failure.class==ProviderFailureClass::UsageLimit)
    );
    let late = driver.normalize_raw_frame(
        &json!({"type":"system","subtype":"task_notification","task_id":"a","status":"completed"}),
    )?;
    assert!(matches!(
        late.last(),
        Some(Event::BackgroundWorkUpdated { pending: false, .. })
    ));
    let failure = driver.normalize_raw_frame(
        &json!({"type":"result","subtype":"success","is_error":true,"result":"request failed"}),
    )?;
    assert!(
        matches!(&failure[..],[Event::TurnTerminalFailed{failure,..}] if failure.message=="request failed")
    );
    Ok(())
}

#[test]
fn branch_boundary_precedes_interruption_filter_and_publication_never_clobbers() -> TestResult {
    let dir = Fixture::create()?;
    let project = dir.0.join("projects").join("sample");
    fs::create_dir_all(project.join("s/subagents"))?;
    let rows = [
        json!({"type":"user","uuid":"q","message":{"content":"question"}}),
        json!({"type":"assistant","uuid":"a","parentUuid":"q","message":{"content":[]}}),
        json!({"type":"user","uuid":"e","parentUuid":"a","message":{"content":[
            {"type":"tool_result","is_error":true,"content":"The user doesn't want to proceed with this tool use. reason"}]}}),
        json!({"type":"user","uuid":"i","parentUuid":"e","message":{"content":"[Request interrupted by user for tool use]"}}),
        json!({"type":"assistant","uuid":"later","parentUuid":"q","message":{"content":[]}}),
    ];
    let path = project.join("s.jsonl");
    let original = rows
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(&path, &original)?;
    fs::write(
        project.join("s/subagents/agent-a.jsonl"),
        rows[0].to_string(),
    )?;
    let history = ClaudeHistory::new(&dir.0);
    assert_eq!(history.read_agent("s", "a")?.len(), 1);
    assert_eq!(history.rollback("s", Some("i"))?, "a");
    assert_eq!(history.rollback("s", Some("e"))?, "e");
    assert_eq!(history.rollback("s", None)?, "later");
    assert!(history.rollback("s", Some("missing")).is_err());
    assert!(history.fork_session("s", "../escape", None).is_err());
    assert_eq!(history.fork_session("s", "fork", Some("a"))?, "a");
    assert!(history.fork_session("s", "fork", None).is_err());
    assert_eq!(history.read_session("fork")?[1]["sessionId"], "fork");
    assert_eq!(fs::read_to_string(path)?, original);
    Ok(())
}

#[test]
fn multimodal_content_32mib_guard_steer_frame_and_history_store() -> TestResult {
    use coop_provider_core::ResolvedAttachment;
    let dir = Fixture::create()?;
    let img_path = dir.0.join("ui.png");
    let pdf_path = dir.0.join("spec.pdf");
    let pasted_pdf = dir.0.join("pasted.pdf");
    fs::write(&img_path, b"PNG!")?;
    fs::write(&pdf_path, b"%PDF")?;
    fs::write(&pasted_pdf, b"%PDF")?;

    let mut req = ProviderTurnRequest {
        thread_id: coop_primitives::ThreadId::new("thr-mm")?,
        turn_id: coop_primitives::TurnId::new("turn-mm")?,
        model: "sonnet".into(),
        prompt: "inspect attachments".into(),
        cwd: Some(dir.0.clone()),
        runtime_mode: coop_primitives::RuntimeMode::ApprovalRequired,
        interaction_mode: coop_primitives::InteractionMode::Default,
        read_only: false,
        mcp_endpoint: None,
        mcp_auth_token: None,
        options: serde_json::Map::new(),
    };
    let atts = vec![
        ResolvedAttachment {
            id: "i1".into(), kind: "image".into(), name: "ui.png".into(),
            mime_type: "image/png".into(), path: img_path, extracted_text_path: None, source: None,
        },
        ResolvedAttachment {
            id: "d1".into(), kind: "file".into(), name: "spec.pdf".into(),
            mime_type: "application/pdf".into(), path: pdf_path, extracted_text_path: None, source: None,
        },
        ResolvedAttachment {
            id: "d2".into(), kind: "file".into(), name: "pasted.pdf".into(),
            mime_type: "application/pdf".into(), path: pasted_pdf, extracted_text_path: None,
            source: Some("pasted-text".into()),
        },
    ];
    req.set_resolved_attachments(&atts);

    let frame = crate::user_frame_for_request(&req, Some("u-multi"))?;
    assert_eq!(frame["uuid"], json!("u-multi"));
    let blocks = frame["message"]["content"].as_array().ok_or("expected array content")?;
    assert_eq!(blocks.len(), 3);
    assert_eq!(blocks[0], json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "UE5HIQ=="}}));
    assert_eq!(blocks[1], json!({"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": "JVBERg=="}}));
    assert_eq!(blocks[2], json!({"type": "text", "text": req.prompt}));

    // Tight byte cap exercises the 32 MiB payload safety guard: oversized blocks are dropped, text survives.
    assert_eq!(crate::CLAUDE_MAX_REQUEST_BYTES, 32 * 1024 * 1024);
    let capped = crate::build_user_content_with_limit("hi", &atts, 100)?;
    assert_eq!(capped, json!("hi"));

    // Live steering frame sets `priority: "next"`.
    let steer = crate::steer_user_frame_with_attachments("pivot now", &atts[..1], Some("u-steer"))?;
    assert_eq!(steer["priority"], json!("next"));
    assert_eq!(steer["uuid"], json!("u-steer"));
    assert_eq!(steer["message"]["content"].as_array().map(Vec::len), Some(2));

    // Verify L3-callable `ClaudeHistoryStore` + `from_config_or_env` + `rollback`.
    let project = dir.0.join("projects").join("p1");
    fs::create_dir_all(&project)?;
    fs::write(
        project.join("sess1.jsonl"),
        format!("{}\n{}", json!({"type":"user","uuid":"u1","message":{"content":"hi"}}), json!({"type":"assistant","uuid":"a1","parentUuid":"u1","message":{"content":[]}})),
    )?;
    let store = crate::ClaudeHistoryStore::from_config_or_env(Some(&dir.0), &dir.0)?;
    assert_eq!(store.rollback("sess1", Some("u1"))?, "u1");

    let driver = ClaudeDriver::new();
    assert!(driver.metadata().capabilities.planning.emits_proposed_plan);
    assert!(driver.metadata().capabilities.turns.supports_active_steering);
    assert!(driver.metadata().capabilities.threads.can_rollback_thread);
    Ok(())
}
