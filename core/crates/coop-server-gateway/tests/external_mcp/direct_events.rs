//! Capture the actual event stream for the Effect contract suite.
use super::*;

#[tokio::test]
async fn direct_event_contract() -> TestResult {
    let home = TempDir::new("direct-contract")?;
    let workspace = home.0.join("project");
    std::fs::create_dir_all(&workspace)?;
    let git = |args: &[&str]| -> TestResult {
        let status = std::process::Command::new("git")
            .current_dir(&workspace)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "core.hooksPath=",
            ])
            .args(args)
            .status()?;
        assert!(status.success());
        Ok(())
    };
    git(&["init", "--quiet"])?;
    git(&["commit", "--quiet", "--allow-empty", "-m", "initial"])?;
    let token = random_hex(24);
    let srv = spawn_external_mcp(
        &home.0,
        ExternalMcpConfig {
            static_bearer_token: Some(token.clone()),
            allowed_roots: vec![workspace.clone()],
            default_runtime_mode: "auto".into(),
            ..Default::default()
        },
        None,
    )
    .await?;
    let client = no_redirect_client()?;
    let mut stream = srv.shell.event_sink().subscribe_all();
    let mut shell_events = srv.shell.subscribe();
    let call = |name: &'static str, args: Value| {
        let (client, token) = (&client, &token);
        let addr = srv.addr;
        async move {
            let response = mcp_tool_call(client, addr, token, &[], 1, name, args).await?;
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(
                structured_content(&response, name)?.clone(),
            )
        }
    };
    let session = "coop_direct_session";
    let before = srv.shell.current_sequence();
    for (key, value) in [
        ("presetId", json!("review")),
        ("presetReadOnly", json!(false)),
        ("presetBudget", json!({})),
        ("presetPrewarmToolGroups", json!(["browser"])),
    ] {
        let mut args = json!({"action":"start","workspacePath":workspace,"title":"Invalid preset","prompt":"Run"});
        args[key] = value;
        let rejected = mcp_tool_call(&client, srv.addr, &token, &[], 99, session, args).await?;
        assert_tool_rejected(&rejected, key);
        assert_eq!(srv.shell.current_sequence(), before);
    }
    let start = call(
        session,
        json!({"action":"start","workspacePath":workspace,"prompt":"Run checks",
        "title":"Schema test","runtimeMode":"approval-required",
        "plan":[{"step":"Check","status":"in_progress","subtitle":"Inspect files"}]}),
    )
    .await?;
    let id = &start["threadId"];
    let before = srv.shell.current_sequence();
    let forged = mcp_tool_call(
        &client,
        srv.addr,
        &token,
        &[],
        100,
        "coop_send_followup",
        json!({"threadId":id,"prompt":"Check","presetId":"review"}),
    )
    .await?;
    assert_tool_rejected(&forged, "direct followup with preset");
    assert_eq!(srv.shell.current_sequence(), before);
    let mut initial = None;
    while !shell_events.is_empty() {
        let event = shell_events.try_recv()?;
        if event["kind"] == "thread.updated" && event["thread"]["id"] == *id {
            initial = Some(event);
        }
    }
    let initial = initial.ok_or("no desktop thread update")?;
    assert_eq!(initial["thread"]["title"], "[Gemini Direct] Schema test");
    assert_eq!(initial["thread"]["activeRunId"], start["runId"]);
    assert!(start["runId"].is_string());
    srv.shell
        .dispatch_command(&json!({"type":"message.dispatch","threadId":id,
        "commandId":random_hex(16),"messageId":random_hex(16),"text":"Desktop follow-up",
        "attachments":[],"dispatchMode":{"type":"queue_after_active"}}))?;
    let projection = srv.shell.thread_projection(id.as_str().ok_or("thread")?)?;
    assert_eq!(projection["runs"].as_array().ok_or("runs")?.len(), 1);
    assert!(
        projection["messages"]
            .as_array()
            .ok_or("messages")?
            .iter()
            .any(|v| v["text"] == "Desktop follow-up")
    );
    let update = call(
        session,
        json!({"action":"progress","threadId":id,"message":"Checking",
            "plan":[{"step":"Check","status":"completed","subtitle":"Checked files"}]}),
    )
    .await?;
    assert_eq!(update["userMessages"][0]["text"], "Desktop follow-up");
    let edit = json!({"threadId":id,"operations":[{"op":"write","path":"demo.txt","content":"hello"}],"waitMs":0});
    let pending = call("coop_direct_edit", edit.clone()).await?;
    assert_eq!(pending["status"], "approval_pending");
    let request = &pending["requestId"];
    let changed_kind = json!({"type":"runtime-request.respond","threadId":id,
        "commandId":random_hex(16),"requestId":request,"decision":"accept",
        "maxRuntimeModeCeiling":"auto","expectedRequestKind":"user_input"});
    assert!(srv.shell.dispatch_command(&changed_kind).is_err());
    srv.shell
        .dispatch_command(&json!({"type":"runtime-request.respond","threadId":id,
        "commandId":random_hex(16),"requestId":request,"decision":"accept"}))?;
    let mut retry = edit;
    retry["requestId"] = request.clone();
    let mut altered = retry.clone();
    altered["operations"][0]["content"] = json!("not authorized");
    let response = mcp_post(
        &client,
        srv.addr,
        Some(&token),
        &[],
        json!({
            "jsonrpc":"2.0","id":2,"method":"tools/call",
            "params":{"name":"coop_direct_edit","arguments":altered}
        }),
    )
    .await?;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(!workspace.join("demo.txt").exists());
    call("coop_direct_edit", retry).await?;
    assert_eq!(
        std::fs::read_to_string(workspace.join("demo.txt"))?,
        "hello"
    );
    let mut exec = json!({"mode":"run","threadId":id,"command":"echo approved","waitMs":0});
    let pending = call("coop_direct_exec", exec.clone()).await?;
    assert_eq!(pending["status"], "approval_pending");
    let approval = json!({"threadId":id,"requestId":pending["requestId"],"decision":"accept"});
    for limit in [
        "approval-required/default",
        "auto-accept-edits/default",
        "auto/default",
    ] {
        let response = mcp_post(
            &client,
            srv.addr,
            Some(&token),
            &[("Coop-Mode-Limit", limit)],
            json!({
                "jsonrpc":"2.0","id":3,"method":"tools/call",
                "params":{"name":"coop_resolve_prompt","arguments":approval}
            }),
        )
        .await?;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    srv.shell
        .dispatch_command(&json!({"type":"runtime-request.respond","threadId":id,
        "commandId":random_hex(16),"requestId":pending["requestId"],"decision":"accept"}))?;
    exec["requestId"] = pending["requestId"].clone();
    exec["waitMs"] = json!(15000);
    let done = call("coop_direct_exec", exec).await?;
    assert_eq!(done["exitCode"], 0);
    assert!(
        done["stdout"]
            .as_str()
            .is_some_and(|out| out.contains("approved"))
    );
    call(session, json!({"action":"checkpoint","threadId":id})).await?;
    std::fs::write(workspace.join(".env.local"), "PRIVATE_DIFF_FIXTURE")?;
    call(
        session,
        json!({"action":"complete","threadId":id,"summary":"**Done**"}),
    )
    .await?;
    let diff = call("coop_thread_diff", json!({"threadId":id})).await?;
    assert!(!diff.to_string().contains("PRIVATE_DIFF_FIXTURE"));
    assert!(!diff.to_string().contains(".env.local"));
    // Finish the protected-diff scenario before capturing a separate rollback baseline.
    // Git would otherwise include the untracked protected file in the restore pathspec.
    assert_eq!(
        std::fs::read_to_string(workspace.join(".env.local"))?,
        "PRIVATE_DIFF_FIXTURE"
    );
    std::fs::remove_file(workspace.join(".env.local"))?;
    let mut last = None;
    while !shell_events.is_empty() {
        let event = shell_events.try_recv()?;
        if event["kind"] == "thread.updated" && event["thread"]["id"] == *id {
            last = Some(event);
        }
    }
    assert!(last.ok_or("no desktop completion")?["thread"]["activeRunId"].is_null());
    assert!(
        diff["diff"].as_str().is_some_and(|v| v.contains("hello")),
        "{diff}"
    );
    let other = call(
        session,
        json!({"action":"start","workspacePath":workspace,"title":"Failure",
        "prompt":"Check errors","runtimeMode":"auto"}),
    )
    .await?;
    let baseline = &other["checkpointId"];
    let other = &other["threadId"];
    std::fs::write(workspace.join("demo.txt"), "temporary")?;
    call(
        session,
        json!({"action":"rollback","threadId":other,"checkpointId":baseline}),
    )
    .await?;
    assert_eq!(
        std::fs::read_to_string(workspace.join("demo.txt"))?,
        "hello"
    );
    std::fs::write(workspace.join("demo.txt"), "failed edit")?;
    call(
        "coop_direct_exec",
        json!({"mode":"run","threadId":other,"command":"echo direct"}),
    )
    .await?;
    call(
        session,
        json!({"action":"fail","threadId":other,"summary":"Test error"}),
    )
    .await?;
    let mut events = Vec::new();
    let diff = call("coop_thread_diff", json!({"threadId":other})).await?;
    assert!(
        diff["diff"]
            .as_str()
            .is_some_and(|d| d.contains("failed edit"))
    );
    while !stream.is_empty() {
        let ev = stream.try_recv()?;
        if id == &ev.event.base.thread_id || other == &ev.event.base.thread_id {
            events.push(serde_json::to_value(&ev.event)?);
        }
    }
    assert!(
        events
            .iter()
            .any(|v| v["payload"]["type"] == "command_execution")
    );
    assert!(events.iter().any(|v| v["payload"]["type"] == "file_change"));
    assert!(events.iter().any(|v| v["type"] == "checkpoint.captured"));
    if let Some(path) = std::env::var_os("COOP_DIRECT_TEST_EVENTS") {
        let target = std::path::PathBuf::from(path);
        assert_eq!(target.parent(), Some(std::env::temp_dir().as_path()));
        std::fs::write(target, serde_json::to_vec_pretty(&events)?)?;
    }
    // A user can explicitly switch models on the first send after completion.
    srv.shell.dispatch_command(&json!({
        "type":"message.dispatch","threadId":id,"commandId":random_hex(16),
        "messageId":"local-send","text":"Continue locally","attachments":[],
        "modelSelection":{"instanceId":"codex","model":"gpt-5.4"},
        "dispatchMode":{"type":"start_immediately"}
    }))?;
    let local = srv.shell.thread_projection(id.as_str().ok_or("thread")?)?;
    let run = local["runs"]
        .as_array()
        .and_then(|runs| runs.iter().find(|r| r["userMessageId"] == "local-send"))
        .ok_or("missing explicit local dispatch")?;
    assert_eq!(run["providerInstanceId"], "codex");
    assert_eq!(run["modelSelection"]["model"], "gpt-5.4");
    Ok(())
}

#[tokio::test]
async fn direct_checkout_skips_repo_setup_and_stays_isolated() -> TestResult {
    let home = TempDir::new("direct-checkout")?;
    let root = home.0.join("repo");
    std::fs::create_dir_all(&root)?;
    std::fs::write(
        root.join("coop-code.json"),
        json!({"scripts":[{
            "name":"Setup", "command":"echo setup > setup.txt", "icon":"configure",
            "runOnWorktreeCreate":true
        }]})
        .to_string(),
    )?;
    for args in [
        vec!["init", "--quiet"],
        vec!["add", "coop-code.json"],
        vec!["commit", "--quiet", "-m", "initial"],
    ] {
        assert!(
            std::process::Command::new("git")
                .current_dir(&root)
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.invalid",
                    "-c",
                    "core.hooksPath="
                ])
                .args(args)
                .status()?
                .success()
        );
    }
    let token = random_hex(24);
    let srv = spawn_external_mcp(
        &home.0,
        ExternalMcpConfig {
            static_bearer_token: Some(token.clone()),
            allowed_roots: vec![root.clone()],
            default_runtime_mode: "auto-accept-edits".into(),
            ..Default::default()
        },
        None,
    )
    .await?;
    let client = no_redirect_client()?;
    let start=mcp_tool_call(&client,srv.addr,&token,&[],1,"coop_direct_session",
        json!({"action":"start","workspacePath":root,"isolation":"worktree","runtimeMode":"full-access",
            "title":"[Gemini Direct] Isolated","prompt":"Check worktree"})).await?;
    let data = structured_content(&start, "start")?;
    let tid = data["threadId"].as_str().ok_or("missing thread")?;
    let projection = srv.shell.thread_projection(tid)?;
    let thread = &projection["thread"];
    assert_eq!(thread["runtimeMode"], "auto-accept-edits");
    assert_eq!(thread["title"], "[Gemini Direct] Isolated");
    let wt = Path::new(thread["worktreePath"].as_str().ok_or("missing checkout")?);
    assert!(wt.join("coop-code.json").is_file());
    assert!(!wt.join("setup.txt").exists());
    let edit = mcp_tool_call(
        &client,
        srv.addr,
        &token,
        &[],
        2,
        "coop_direct_edit",
        json!({"threadId":tid,"operations":[{"op":"write","path":"one.txt","content":"isolated"}]}),
    )
    .await?;
    structured_content(&edit, "edit")?;
    assert_eq!(std::fs::read_to_string(wt.join("one.txt"))?, "isolated");
    assert!(!root.join("one.txt").exists());
    let stop = mcp_tool_call(
        &client,
        srv.addr,
        &token,
        &[],
        3,
        "coop_stop_thread",
        json!({"threadId":tid}),
    )
    .await?;
    structured_content(&stop, "stop")?;
    assert_eq!(
        srv.shell.thread_projection(tid)?["runs"][0]["status"],
        "interrupted"
    );
    let report = mcp_tool_call(
        &client,
        srv.addr,
        &token,
        &[],
        4,
        "coop_direct_session",
        json!({"threadId":tid,"action":"progress","message":"still running?"}),
    )
    .await?;
    assert_eq!(
        structured_content(&report, "stopped progress")?["stopped"],
        true
    );
    let session = |n, args| {
        mcp_tool_call(
            &client,
            srv.addr,
            &token,
            &[],
            n,
            "coop_direct_session",
            args,
        )
    };
    let resumed = session(
        5,
        json!({"threadId":tid,"action":"resume","prompt":"Continue in checkout"}),
    )
    .await?;
    let resumed = structured_content(&resumed, "resume worktree")?;
    assert_eq!(resumed["worktreePath"], data["worktreePath"]);
    assert_eq!(resumed["branch"], data["branch"]);
    assert_ne!(resumed["runId"], data["runId"]);
    assert_eq!(resumed["runtimeMode"], "auto-accept-edits");
    let follow = mcp_tool_call(
        &client,
        srv.addr,
        &token,
        &[],
        6,
        "coop_send_followup",
        json!({"threadId":tid,"prompt":"Resumed follow-up"}),
    )
    .await?;
    assert_eq!(
        structured_content(&follow, "resumed follow-up")?["runId"],
        resumed["runId"]
    );
    let progress = session(
        7,
        json!({"threadId":tid,"action":"progress","afterSequence":0,"message":"Check"}),
    )
    .await?;
    let messages = &structured_content(&progress, "progress")?["userMessages"];
    assert_eq!(messages.as_array().ok_or("messages")?.len(), 1);
    assert_eq!(messages[0]["text"], "Resumed follow-up");
    let stop = mcp_tool_call(
        &client,
        srv.addr,
        &token,
        &[],
        8,
        "coop_stop_thread",
        json!({"threadId":tid}),
    )
    .await?;
    structured_content(&stop, "stop resumed")?;
    let report = session(
        9,
        json!({"threadId":tid,"action":"progress","message":"Stopped?"}),
    )
    .await?;
    assert_eq!(
        structured_content(&report, "resumed stop report")?["runId"],
        resumed["runId"]
    );
    let change = |kind| {
        srv.shell
            .dispatch_command(&json!({"type":kind,"threadId":tid,"commandId":random_hex(16)}))
    };
    for action in ["thread.archive", "thread.delete"] {
        change(action)?;
        let before = srv.shell.current_sequence();
        let rejected = session(10, json!({"threadId":tid,"action":"resume","prompt":"No"})).await?;
        assert_tool_rejected(&rejected, action);
        assert_eq!(srv.shell.current_sequence(), before);
        if action == "thread.archive" {
            change("thread.unarchive")?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn direct_resume_and_incremental_checkpoints() -> TestResult {
    let home = TempDir::new("direct-resume")?;
    let root = home.0.join("workspace");
    std::fs::create_dir_all(&root)?;
    std::fs::write(root.join("before.txt"), "before\n")?;
    std::fs::write(root.join("remove.txt"), "remove\n")?;
    for args in [
        vec!["init", "--quiet"],
        vec!["add", "."],
        vec!["commit", "--quiet", "-m", "initial"],
    ] {
        assert!(
            std::process::Command::new("git")
                .current_dir(&root)
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.invalid",
                    "-c",
                    "core.hooksPath="
                ])
                .args(args)
                .status()?
                .success()
        );
    }
    let token = random_hex(24);
    let srv = spawn_external_mcp(
        &home.0,
        ExternalMcpConfig {
            static_bearer_token: Some(token.clone()),
            allowed_roots: vec![root.clone()],
            default_runtime_mode: "auto".into(),
            ..Default::default()
        },
        None,
    )
    .await?;
    let client = no_redirect_client()?;
    assert_tools_list_exact_and_compact(&client, srv.addr, &token).await?;
    let call = |args| {
        mcp_tool_call(
            &client,
            srv.addr,
            &token,
            &[],
            1,
            "coop_direct_session",
            args,
        )
    };
    let start=call(json!({"action":"start","workspacePath":root,"title":"Resume","prompt":"One","runtimeMode":"auto"})).await?;
    let start = structured_content(&start, "start")?;
    let tid = start["threadId"].as_str().ok_or("thread")?;
    let continue_with_title = || {
        srv.shell.dispatch_command(&json!({
            "type":"thread.metadata.update","threadId":tid,"commandId":random_hex(16),
            "title":"Local continuation",
            "continuation":{"messageId":"local-next","text":"Continue locally"}
        }))
    };
    let before = srv.shell.current_sequence();
    assert!(continue_with_title().is_err_and(|e| e.to_string().contains("Direct session")));
    assert_eq!(srv.shell.current_sequence(), before);
    let active = srv.shell.thread_projection(tid)?;
    assert_eq!(active["runs"].as_array().ok_or("active runs")?.len(), 1);
    assert_eq!(active["runs"][0]["id"], start["runId"]);
    std::fs::rename(root.join("before.txt"), root.join("after.txt"))?;
    std::fs::remove_file(root.join("remove.txt"))?;
    std::fs::write(root.join("new.txt"), "new\n")?;
    let manual = call(json!({"action":"checkpoint","threadId":tid})).await?;
    let manual = structured_content(&manual, "manual")?;
    let terminal = call(json!({"action":"complete","threadId":tid,"summary":"Done"})).await?;
    let terminal = structured_content(&terminal, "terminal")?;
    let first = srv.shell.thread_projection(tid)?;
    let checkpoints = first["checkpoints"].as_array().ok_or("checkpoints")?;
    let before = checkpoints
        .iter()
        .find(|c| c["id"] == manual["checkpointId"])
        .ok_or("manual")?;
    let files = before["files"].as_array().ok_or("files")?;
    assert!(
        files
            .iter()
            .any(|f| f["kind"] == "added" && f["path"] == "new.txt"),
        "{files:?}"
    );
    assert!(
        files
            .iter()
            .any(|f| f["kind"] == "deleted" && f["path"] == "remove.txt")
    );
    assert!(files.iter().any(|f| f["kind"] == "renamed"
        && f["oldPath"] == "before.txt"
        && f["path"] == "after.txt"));
    let end = checkpoints
        .iter()
        .find(|c| c["id"] == terminal["checkpointId"])
        .ok_or("terminal")?;
    assert_eq!(end["files"], json!([]));
    assert_eq!(end["parentCheckpointId"], before["id"]);
    let before_seq = srv.shell.current_sequence();
    assert!(continue_with_title().is_err_and(|e| e.to_string().contains("resume")));
    assert_eq!(srv.shell.current_sequence(), before_seq);
    assert_eq!(
        srv.shell.thread_projection(tid)?["thread"]["title"],
        active["thread"]["title"]
    );
    let follow = mcp_tool_call(
        &client,
        srv.addr,
        &token,
        &[],
        2,
        "coop_send_followup",
        json!({"threadId":tid,"prompt":"wrong route"}),
    )
    .await?;
    assert_tool_rejected(&follow, "ended follow-up");
    assert!(follow.to_string().contains("resume"), "{follow}");
    let dispatch = srv
        .shell
        .dispatch_command(&json!({"type":"message.dispatch","threadId":tid,
        "commandId":random_hex(16),"messageId":random_hex(16),"text":"ordinary",
        "attachments":[],"dispatchMode":{"type":"start_immediately"}}));
    assert!(dispatch.is_err_and(|e| e.to_string().contains("resume")));
    let resume = json!({"action":"resume","threadId":tid,"prompt":"Two"});
    let narrowed=mcp_post(&client,srv.addr,Some(&token),&[("Coop-Mode-Limit","approval-required/default")],
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"coop_direct_session","arguments":resume}})).await?;
    assert_eq!(narrowed.status(), StatusCode::FORBIDDEN);
    assert_eq!(before_seq, srv.shell.current_sequence());
    let request = |id| {
        mcp_post(
            &client,
            srv.addr,
            Some(&token),
            &[],
            json!({"jsonrpc":"2.0","id":id,
        "method":"tools/call","params":{"name":"coop_direct_session","arguments":resume}}),
        )
    };
    let (a, b) = tokio::try_join!(request(4), request(5))?;
    let (ok, other) = if a.status() == StatusCode::OK {
        (a, b)
    } else {
        (b, a)
    };
    assert_eq!(other.status(), StatusCode::FORBIDDEN);
    let body = ok.json::<Value>().await?;
    let second = structured_content(&body, "resume")?;
    assert_eq!(second["threadId"], tid);
    assert_ne!(second["runId"], start["runId"]);
    let next = srv.shell.thread_projection(tid)?;
    let runs = next["runs"].as_array().ok_or("runs")?;
    assert_eq!(runs.len(), 2);
    let run = runs
        .iter()
        .find(|r| r["ordinal"] == 2)
        .ok_or("second run")?;
    assert_eq!(run["id"], second["runId"]);
    for field in ["rootNodeId", "userMessageId"] {
        assert_ne!(run[field], first["runs"][0][field]);
    }
    for n in 0..201 {
        std::fs::write(root.join(format!("file-{n}.txt")), "insert\n")?;
    }
    let checkpoint = call(json!({"action":"checkpoint","threadId":tid})).await?;
    let checkpoint = structured_content(&checkpoint, "second manual")?;
    std::fs::write(root.join("last.txt"), "last\n")?;
    let done = call(json!({"action":"fail","threadId":tid,"summary":"Done"})).await?;
    let done = structured_content(&done, "fail")?;
    let projection = srv.shell.thread_projection(tid)?;
    let checkpoints = projection["checkpoints"].as_array().ok_or("checkpoints")?;
    let cp = checkpoints
        .iter()
        .find(|c| c["id"] == checkpoint["checkpointId"])
        .ok_or("second manual")?;
    assert_eq!(cp["files"].as_array().ok_or("files")?.len(), 200);
    assert_eq!(
        cp["filesTotal"],
        json!({"count":201,"additions":201,"deletions":0})
    );
    let last = checkpoints
        .iter()
        .find(|c| c["id"] == done["checkpointId"])
        .ok_or("last")?;
    assert_eq!(last["appRunOrdinal"], 2);
    assert_eq!(
        last["files"],
        json!([{"path":"last.txt","kind":"added","additions":1,"deletions":0}])
    );
    let diff = mcp_tool_call(
        &client,
        srv.addr,
        &token,
        &[],
        6,
        "coop_thread_diff",
        json!({"threadId":tid}),
    )
    .await?;
    assert_eq!(structured_content(&diff, "diff")?["toTurnCount"], 2);
    srv.shell.dispatch_command(&json!({
        "type":"thread.model-selection.set","threadId":tid,"commandId":random_hex(16),
        "modelSelection":{"instanceId":"codex","model":"gpt-5.4"}
    }))?;
    continue_with_title()?;
    let local = srv.shell.thread_projection(tid)?;
    assert_eq!(local["thread"]["title"], "Local continuation");
    let runs = local["runs"].as_array().ok_or("local runs")?;
    assert_eq!(runs.len(), 3);
    let run = runs
        .iter()
        .find(|r| r["userMessageId"] == "local-next")
        .ok_or("missing local continuation")?;
    assert_eq!(run["modelSelection"]["instanceId"], "codex");
    assert_eq!(run["modelSelection"]["model"], "gpt-5.4");
    assert_ne!(run["status"], "queued");
    Ok(())
}
