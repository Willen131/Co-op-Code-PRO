use super::*;

#[path = "build_lock_tests.rs"]
mod build_lock_tests;
#[path = "delegation_path_tests.rs"]
mod delegation_path_tests;
#[path = "delegation_preset_tests.rs"]
mod delegation_preset_tests;
#[path = "delegation_target_tests.rs"]
mod delegation_target_tests;

#[tokio::test]
async fn local_request_on_shared_root_does_not_cancel_the_root() -> TestResult {
    let (_home, services, scope) = fixture()?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    let child = spawn(shell, "parent", "shared")?;
    let projection = shell.thread_projection(&child)?;
    let root = required(&projection["runs"][0], "rootNodeId")?.to_owned();
    let thread = child.clone();
    let node = root.clone();
    shell.sqlite().submit_write(move |tx| {
        let request = json!({"id":"local","threadId":thread,"nodeId":node,
            "kind":"permission","status":"pending","createdAt":"t",
            "responseCapability":{"type":"local_approval"}});
        tx.execute(
            "INSERT INTO orchestration_v2_projection_runtime_requests
            (runtime_request_id,thread_id,node_id,kind,status,created_at,payload_json)
            VALUES('local',?1,?2,'permission','pending','t',?3)",
            (thread, node, request.to_string()),
        )?;
        Ok(())
    })?;
    let args = json!({"taskId":"node:delegated-task:shared"});
    let status = execute(&services, &scope, "task_status", &args).await?;
    assert_eq!(status["pendingApproval"]["requestId"], "local");
    assert!(required(&status, "next")?.contains("user"));
    shell.force_stop(&json!({"threadId":child}))?;
    let stopped = shell.thread_projection(&child)?;
    assert_eq!(stopped["runtimeRequests"][0]["status"], "expired");
    let shared = stopped["nodes"]
        .as_array()
        .ok_or("nodes")?
        .iter()
        .find(|n| n["id"] == root)
        .ok_or("root")?;
    assert_ne!(shared["status"], "cancelled");
    Ok(())
}

fn spawn(shell: &ShellStore, parent: &str, key: &str) -> TestResult<String> {
    let run = &shell.thread_projection(parent)?["runs"][0];
    let cmd = json!({"type":"delegated_task.request","commandId":key,"parentThreadId":parent,
        "parentRunId":run["id"],"parentNodeId":run["rootNodeId"],"task":"check",
        "modelSelection":{"instanceId":"codex","model":"test"},"runtimeMode":"approval-required",
        "interactionMode":"default","createdBy":"agent","creationSource":"mcp",
        "presetBudget":{"maxToolCalls":12,"maxContextTokens":4096,"maxTurnsFallback":5}});
    if key == "one" {
        assert!(shell.dispatch_command(&cmd).is_err());
    }
    shell.dispatch_delegation(&cmd)?;
    Ok(format!("thread:delegated-task:{key}"))
}

#[tokio::test]
async fn sibling_questions_keep_their_own_choices_and_live_sessions() -> TestResult {
    let (_home, services, scope) = fixture()?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    let questions = json!([
        {"id":"color","question":"Color?","allowCustomAnswer":false,"initialAnswer":"r",
         "options":[{"label":"Red","value":"r"}]},
        {"id":"sizes","question":"Sizes?","multiSelect":true,"allowCustomAnswer":false,
         "initialAnswers":["s","l"],"options":[{"label":"Small","value":"s"},{"label":"Large","value":"l"}]}
    ]);
    let first = spawn(shell, "parent", "first")?;
    let second = spawn(shell, "parent", "second")?;
    for (tid, id) in [(first.clone(), "q1"), (second.clone(), "q2")] {
        let run = shell.thread_projection(&tid)?["runs"][0].clone();
        let node = required(&run, "rootNodeId")?.to_owned();
        let rid = required(&run, "id")?.to_owned();
        let sid = format!("live:{id}");
        let req = json!({"id":id,"nodeId":node,"kind":"user_input","status":"pending","createdAt":"t",
            "responseCapability":{"type":"live","providerSessionId":sid}});
        let item = json!({"id":format!("item:{id}"),"threadId":tid,"runId":rid,"nodeId":node,
            "type":"user_input_request","status":"waiting","requestId":id,"questions":questions,"ordinal":10});
        shell.sqlite().submit_write(move |tx| {
            tx.execute("INSERT INTO orchestration_v2_projection_provider_sessions
                (provider_session_id,thread_id,provider,status,updated_at,payload_json)
                VALUES (?1,?2,'codex','running','t','{}')", (&sid,&tid))?;
            tx.execute("INSERT INTO orchestration_v2_projection_runtime_requests
                (runtime_request_id,thread_id,node_id,kind,status,created_at,payload_json)
                VALUES (?1,?2,?3,'user_input','pending','t',?4)", (id,&tid,&node,req.to_string()))?;
            tx.execute("INSERT INTO orchestration_v2_projection_turn_items
                (turn_item_id,thread_id,run_id,node_id,ordinal,type,status,updated_at,payload_json)
                VALUES (?1,?2,?3,?4,10,'user_input_request','waiting','t',?5)",
                (format!("item:{id}"),&tid,&rid,&node,item.to_string()))?;
            Ok(())
        })?;
    }
    let tool = "coop_pending_request";
    let read = json!({"action":"read","threadId":first,"requestId":"q1"});
    assert_eq!(execute(&services, &scope, tool, &read).await?["questions"], questions);
    let cancel = json!({"action":"cancel","threadId":first,"requestId":"q1"});
    let mut other = scope.clone();
    other.thread.as_mut().ok_or("scope")?.thread_id = "child".into();
    assert!(execute(&services, &other, tool, &read).await.is_err());
    assert!(execute(&services, &other, tool, &cancel).await.is_err());
    let mut read_only = scope.clone();
    read_only.thread.as_mut().ok_or("scope")?.read_only = true;
    assert!(execute(&services, &read_only, tool, &cancel).await.is_err());
    let mut wrong = cancel.clone();
    wrong["threadId"] = json!(second);
    assert!(execute(&services, &scope, tool, &wrong).await.is_err());
    wrong = cancel.clone();
    wrong["answers"] = json!({"color":"r"});
    assert!(execute(&services, &scope, tool, &wrong).await.is_err());
    let mut answer = json!({"action":"respond","threadId":second,"requestId":"q2",
        "answers":{"color":"Red","sizes":["s","l"]}});
    assert!(execute(&services, &scope, tool, &answer).await.is_err());
    let mut invalid = answer.clone();
    invalid["answers"]["color"] = json!(["r", "extra"]);
    let result = execute(&services, &scope, tool, &invalid).await;
    assert!(matches!(result, Err(McpError::InvalidRequest { ref reason })
        if reason == "multiple answers to single question"), "{result:?}");
    let still_open = execute(&services, &scope, tool,
        &json!({"action":"read","threadId":second,"requestId":"q2"})).await?;
    assert_eq!(still_open["questions"], questions);
    let outbox_count: i64 = shell.sqlite().read(|db| Ok(db.query_row(
        "SELECT count(*) FROM orchestration_v2_effect_outbox WHERE effect_type='runtime-request.respond'",
        [], |row| row.get(0))?))?;
    assert_eq!(outbox_count, 0);
    answer["answers"]["color"] = json!("r");
    tokio::try_join!(
        execute(&services, &scope, tool, &cancel),
        execute(&services, &scope, tool, &answer)
    )?;
    assert!(execute(&services, &scope, tool, &cancel).await.is_err());
    assert!(execute(&services, &scope, tool, &answer).await.is_err());
    let responses = shell.sqlite().read(|db| {
        let mut stmt = db.prepare(
            "SELECT thread_id,payload_json FROM orchestration_v2_effect_outbox
             WHERE effect_type='runtime-request.respond' ORDER BY thread_id"
        )?;
        Ok(stmt.query_map([], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    assert_eq!(responses.len(), 2);
    let dismissed: Value = serde_json::from_str(&responses[0].1)?;
    assert_eq!(responses[0].0, first);
    assert_eq!(dismissed["providerSessionId"], "live:q1");
    assert_eq!(dismissed["requestId"], "q1");
    assert_eq!(dismissed["decision"], "cancel");
    assert!(dismissed.get("answers").is_none());
    let answered: Value = serde_json::from_str(&responses[1].1)?;
    assert_eq!(responses[1].0, second);
    assert_eq!(answered["providerSessionId"], "live:q2");
    assert_eq!(answered["requestId"], "q2");
    assert_eq!(answered["answers"], answer["answers"]);
    Ok(())
}

#[tokio::test]
async fn limit_counts_active_siblings_and_budget_reaches_run() -> TestResult {
    let (_home, services, scope) = fixture()?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    let child = spawn(shell, "parent", "one")?;
    let projection = shell.thread_projection(&child)?;
    assert_eq!(
        projection["runs"][0]["presetBudget"],
        json!({"maxToolCalls":12,"maxContextTokens":4096,"maxTurnsFallback":5})
    );
    for i in 2..=*coop_server_runtime::MAX_ACTIVE_DELEGATED_TASKS_PER_THREAD {
        spawn(shell, "parent", &format!("slot{i}"))?;
    }
    assert_eq!(spawn(shell, "parent", "one")?, child);
    assert!(spawn(shell, "parent", "over-limit").is_err());
    spawn(shell, "child", "other")?;
    execute(
        &services,
        &scope,
        "task_cancel",
        &json!({"taskId":"node:delegated-task:one"}),
    )
    .await?;
    spawn(shell, "parent", "replacement")?;
    Ok(())
}

#[tokio::test]
async fn cascade_preflights_every_node_before_stopping_leaves_first() -> TestResult {
    let (home, services, scope) = fixture()?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    let top = spawn(shell, "parent", "top")?;
    let middle = spawn(shell, &top, "middle")?;
    let leaf = spawn(shell, &middle, "leaf")?;
    let args = json!({"taskId":"node:delegated-task:top"});
    let set_project = |project: &str| {
        let thread = leaf.clone();
        let project = project.to_string();
        shell.sqlite().submit_write(move |tx| {
            tx.execute(
                "UPDATE orchestration_v2_projection_threads SET project_id=?1,payload_json =
                json_set(payload_json,'$.projectId',?1,'$.tags',json_array('coop:read-only')) WHERE thread_id=?2",
                (project, thread),
            )?;
            Ok(())
        })
    };
    std::fs::create_dir(home.0.join("outside"))?;
    shell.mutate_project(
        &json!({"type":"project.create","projectId":"outside","title":"Outside",
        "workspaceRoot":home.0.join("outside"),"commandId":"create-outside"}),
    )?;
    set_project("outside")?;
    assert!(
        execute(&services, &scope, "task_cancel", &args)
            .await
            .is_err()
    );
    for thread in [&top, &middle, &leaf] {
        assert_eq!(
            shell.thread_projection(thread)?["runs"][0]["status"],
            "starting"
        );
    }
    set_project("p")?;
    let result = execute(&services, &scope, "task_cancel", &args).await?;
    assert_eq!(
        result["cancelledDescendantTaskIds"],
        json!(["node:delegated-task:leaf", "node:delegated-task:middle"])
    );
    for thread in [&top, &middle, &leaf] {
        assert_eq!(
            shell.thread_projection(thread)?["runs"][0]["status"],
            "interrupted"
        );
    }
    Ok(())
}

#[tokio::test]
async fn explicit_context_limit_is_required_for_turn_fallback() -> TestResult {
    let (home, _services, _scope) = fixture_in("target/tmp-mcp-tests")?;
    let settings = crate::ws_rpc_settings::SettingsStore::open(&home.0);
    settings.apply_patch(&json!({"agentPresets":[
        {"id":"default","maxTurnsFallback":15,"maxContextTokens":null},
        {"id":"tools","maxTurnsFallback":2,"maxToolCalls":9},
        {"id":"limited","maxContextTokens":64_000}
    ]}))?;
    let snapshot = settings.snapshot();
    let load = |id| crate::agent_presets::resolve_preset(&snapshot, id).map(|preset| preset.budget);
    assert_eq!(load("default")?, Some(json!({"maxToolCalls":100})));
    assert_eq!(load("tools")?, Some(json!({"maxToolCalls":9})));
    assert_eq!(
        load("limited")?,
        Some(json!({
            "maxToolCalls":100, "maxContextTokens":64_000, "maxTurnsFallback":15
        }))
    );
    Ok(())
}

#[tokio::test]
async fn delegated_progress_wait_and_read_only_cancellation_are_scoped() -> TestResult {
    let (_home, services, scope) = fixture_in("target/tmp-mcp-tests")?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    let child = spawn(shell, "parent", "meter")?;
    let thread = child.clone();
    shell.sqlite().submit_write(move |tx| {
        tx.execute(
            "UPDATE orchestration_v2_projection_threads
             SET payload_json=json_set(payload_json,'$.tags',json_array('read-only'))
             WHERE thread_id=?1", [&thread],
        )?;
        for (id, status, ordinal) in [("done","completed",2), ("live","running",3)] {
            tx.execute(
                "INSERT INTO orchestration_v2_projection_turn_items
                 (thread_id,turn_item_id,run_id,node_id,type,ordinal,status,updated_at,payload_json)
                 SELECT thread_id,?2,run_id,json_extract(payload_json,'$.rootNodeId'),
                   'dynamic_tool',?4,?3,?5,
                   json_object('id',?2,'runId',run_id,'threadId',thread_id,'ordinal',?4,'type','dynamic_tool',
                     'status',?3,'updatedAt',?5,'toolName',?2,'input','not for the summary')
                 FROM orchestration_v2_projection_runs WHERE thread_id=?1",
                (&thread,id,status,ordinal,"2026-01-01T01:00:00Z"),
            )?;
        }
        Ok(())
    })?;
    let args = json!({"taskId":"node:delegated-task:meter","timeoutMs":1});
    for operation in ["task_status", "task_wait"] {
        let state = execute(&services, &scope, operation, &args).await?;
        assert_eq!(state["waitTimedOut"], operation == "task_wait");
        let progress = &state["progress"];
        assert_eq!(progress["completedToolCalls"], 1);
        assert_eq!(progress["activeToolCalls"], 1);
        assert_eq!(progress["lastActivity"], "live (running)");
        assert_eq!(progress["lastActivityAt"], "2026-01-01T01:00:00Z");
        assert!(progress["elapsedMs"].is_u64());
        assert!(!progress.to_string().contains("not for the summary"));
        assert!(required(&state, "next")?.contains("no file"));
    }
    let mut wrong = scope.clone();
    wrong.thread.as_mut().ok_or("missing caller")?.thread_id = "child".into();
    for name in ["task_status", "task_wait", "task_cancel"] {
        assert!(execute(&services, &wrong, name, &args).await.is_err());
    }
    let mut cancel = json!({"taskId":args["taskId"],"reason":"X".repeat(2001)});
    assert!(
        execute(&services, &scope, "task_cancel", &cancel)
            .await
            .is_err()
    );
    cancel["reason"] = json!("No further analysis needed");
    let waiting = json!({"taskId":args["taskId"],"timeoutMs":30_000});
    let wait = execute(&services, &scope, "task_wait", &waiting);
    tokio::pin!(wait);
    tokio::select! {
        biased;
        _ = &mut wait => return Err("active task did not wait".into()),
        () = tokio::task::yield_now() => {}
    }
    execute(&services, &scope, "task_cancel", &cancel).await?;
    let stopped = tokio::time::timeout(std::time::Duration::from_secs(5), wait).await??;
    assert_eq!(stopped["status"], "interrupted");
    assert_eq!(stopped["waitTimedOut"], false);
    let count: i64 = shell.sqlite().read(|db| Ok(db.query_row(
        "SELECT count(*) FROM orchestration_events WHERE stream_id=?1
         AND command_id GLOB 'task-cancel:*' AND actor_kind='agent'
         AND ((event_type='run.updated' AND json_extract(payload_json,'$.reason')=?2)
           OR (event_type='turn-item.updated' AND json_extract(payload_json,'$.type')='run_interrupt_result'
             AND json_extract(payload_json,'$.message')=?2))",
        (&child,"No further analysis needed"), |row| row.get(0),
    )?))?;
    assert_eq!(count, 2);
    Ok(())
}

#[tokio::test]
async fn briefing_fails_closed_on_invalid_missing_and_sibling_paths() -> TestResult {
    use delegation::briefing::build_briefing_pack;
    use std::fs;
    let (home, _services, _scope) = fixture()?;
    for dir in ["src", "src2"] {
        fs::create_dir(home.0.join(dir))?;
        fs::write(home.0.join(dir).join("item.rs"), "pub fn test() {}")?;
    }
    let focus = vec!["src/item.rs".to_owned()];
    let build = |rule: &str| build_briefing_pack(&home.0, &focus, &[rule.to_owned()]);
    for invalid in [
        "src2",
        "missing",
        "src/../src",
        "/src",
        "C:src",
        "C:/src",
        r"\\server\share",
        ".",
    ] {
        assert!(build(invalid).is_err(), "{invalid}");
    }
    assert!(
        build_briefing_pack(&home.0, &["src2/item.rs".to_owned()], &["src".to_owned()]).is_err()
    );
    assert!(build(r".\src//.")?.is_some_and(|v| v.contains("pub fn test()")));
    Ok(())
}

#[tokio::test]
async fn task_wait_contract_max_differs_from_delegate_wait_max() -> TestResult {
    let (_home, services, scope) = fixture_in("target/tmp-mcp-tests")?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    let schemas = std::cell::RefCell::new(std::collections::HashMap::new());
    register(&services, &|name, props, _| {
        schemas.borrow_mut().insert(name.to_owned(), props);
    });
    let schemas = schemas.into_inner();
    assert_eq!(
        schemas["task_wait"]["timeoutMs"]["maximum"],
        tasks::MAX_TASK_WAIT_MS
    );
    assert_eq!(tasks::MAX_TASK_WAIT_MS, 3_600_000);
    assert_eq!(
        schemas["delegate_task"]["timeoutMs"]["maximum"],
        tasks::MAX_DELEGATE_WAIT_MS
    );
    assert_eq!(tasks::MAX_DELEGATE_WAIT_MS, 45_000);
    assert_eq!(schemas["task_cancel"]["clientRequestId"]["maxLength"], 256);

    let child = spawn(shell, "parent", "waitcap")?;
    shell.force_stop(&json!({"threadId": child}))?;
    let task_id = "node:delegated-task:waitcap";
    let ok = execute(
        &services,
        &scope,
        "task_wait",
        &json!({"taskId": task_id, "timeoutMs": 3_600_000}),
    )
    .await?;
    assert_eq!(ok["status"], "interrupted");
    assert_eq!(ok["waitTimedOut"], false);
    for invalid_ms in [0u64, 3_600_001] {
        assert!(
            execute(
                &services,
                &scope,
                "task_wait",
                &json!({"taskId": task_id, "timeoutMs": invalid_ms}),
            )
            .await
            .is_err()
        );
    }
    assert!(
        execute(
            &services,
            &scope,
            "delegate_task",
            &json!({"task": "work", "mode": "wait", "timeoutMs": 45_001}),
        )
        .await
        .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn task_cancel_client_request_id_is_idempotent_and_disposes_wakes() -> TestResult {
    let (_home, services, scope) = fixture_in("target/tmp-mcp-tests")?;
    let shell = services.shell.as_ref().ok_or("shell")?;

    let first = execute(&services, &scope, "delegate_task", &json!({"task": "work1"})).await?;
    let task1 = required(&first, "taskId")?.to_owned();
    let child1 = required(&first, "childThreadId")?.to_owned();
    let second = execute(&services, &scope, "delegate_task", &json!({"task": "work2"})).await?;
    let task2 = required(&second, "taskId")?.to_owned();
    let child2 = required(&second, "childThreadId")?.to_owned();

    let cancel_args = json!({
        "taskId": task1,
        "clientRequestId": "cancel-req-1",
        "reason": "Superseded"
    });
    let cancelled = execute(&services, &scope, "task_cancel", &cancel_args).await?;
    assert_eq!(cancelled["status"], "cancel_requested");
    let parent_after = shell.thread_projection("parent")?;
    assert_eq!(parent_after["runs"].as_array().ok_or("runs")?.len(), 1);
    assert!(parent_after["runs"][0]["delegatedCompletion"]["delivery"].is_null());
    let sub1 = parent_after["subagents"]
        .as_array()
        .ok_or("subagents")?
        .iter()
        .find(|s| s["id"] == task1)
        .ok_or("missing sub1")?;
    assert_eq!(sub1["completionDelivery"]["state"], "disposed");

    let count_events = || -> TestResult<i64> {
        Ok(shell.sqlite().read(|db| {
            Ok(db.query_row("SELECT count(*) FROM orchestration_events", [], |r| r.get(0))?)
        })?)
    };
    let events_before = count_events()?;
    assert_eq!(
        execute(&services, &scope, "task_cancel", &cancel_args).await?,
        cancelled
    );
    assert_eq!(count_events()?, events_before);
    assert!(
        execute(
            &services,
            &scope,
            "task_cancel",
            &json!({"taskId": task2, "clientRequestId": "cancel-req-1"}),
        )
        .await
        .is_err()
    );
    assert_eq!(
        shell.thread_projection(&child2)?["runs"][0]["status"],
        "starting"
    );

    // Completed task with a queued wake on parent: task_cancel withdraws the wake idempotently.
    shell.force_stop(&json!({"threadId": child2}))?;
    let parent_queued = shell.thread_projection("parent")?;
    let wake_id = required(
        &parent_queued["runs"][0]["delegatedCompletion"]["delivery"],
        "messageId",
    )?
    .to_owned();
    shell.start_reserved_wake("parent", &wake_id);
    assert_eq!(
        shell.thread_projection("parent")?["runs"][1]["status"],
        "queued"
    );
    let dispose_args = json!({"taskId": task2, "clientRequestId": "dispose-wake"});
    let disposed = execute(&services, &scope, "task_cancel", &dispose_args).await?;
    assert_eq!(disposed["status"], "interrupted");
    let parent_cleaned = shell.thread_projection("parent")?;
    assert_eq!(parent_cleaned["runs"][1]["status"], "cancelled");
    assert!(parent_cleaned["runs"][0]["delegatedCompletion"]["delivery"].is_null());
    let events_disposed = count_events()?;
    assert_eq!(
        execute(&services, &scope, "task_cancel", &dispose_args).await?,
        disposed
    );
    assert_eq!(count_events()?, events_disposed);
    assert_eq!(
        shell.thread_projection(&child1)?["runs"][0]["status"],
        "interrupted"
    );
    Ok(())
}

#[tokio::test]
async fn task_cancel_blocks_escalation_allows_read_only_child_and_skips_new_run_on_replay() -> TestResult {
    let (_home, services, scope) = fixture_in("target/tmp-mcp-tests")?;
    let shell = services.shell.as_ref().ok_or("shell")?;

    let delegated = execute(&services, &scope, "delegate_task", &json!({"task": "work"})).await?;
    let task_id = required(&delegated, "taskId")?.to_owned();
    let child = required(&delegated, "childThreadId")?.to_owned();
    let set_modes = |tid: &str, rm: &str, im: &str, tags: Option<&str>| -> TestResult {
        let tid = tid.to_owned();
        let rm = rm.to_owned();
        let im = im.to_owned();
        let tags = tags.map(str::to_owned);
        shell.sqlite().submit_write(move |tx| {
            tx.execute(
                "UPDATE orchestration_v2_projection_threads
                 SET runtime_mode=?1, interaction_mode=?2,
                     payload_json=json_set(payload_json,'$.runtimeMode',?1,'$.interactionMode',?2)
                 WHERE thread_id=?3",
                (&rm, &im, &tid),
            )?;
            if let Some(tag) = tags {
                tx.execute(
                    "UPDATE orchestration_v2_projection_threads
                     SET payload_json=json_set(payload_json,'$.tags',json_array(?1))
                     WHERE thread_id=?2",
                    (&tag, &tid),
                )?;
            }
            Ok(())
        })?;
        Ok(())
    };

    // Child raised above parent's runtimeMode -> refused without stopping child.
    set_modes("parent", "approval-required", "default", None)?;
    set_modes(&child, "full-access", "default", None)?;
    assert!(
        execute(&services, &scope, "task_cancel", &json!({"taskId": task_id}))
            .await
            .is_err()
    );
    assert_eq!(
        shell.thread_projection(&child)?["runs"][0]["status"],
        "starting"
    );

    // Child in default mode while parent is in plan mode -> refused.
    set_modes("parent", "approval-required", "plan", None)?;
    set_modes(&child, "approval-required", "default", None)?;
    assert!(
        execute(&services, &scope, "task_cancel", &json!({"taskId": task_id}))
            .await
            .is_err()
    );

    // Read-only leaf session caller -> refused.
    let mut ro_scope = scope.clone();
    ro_scope.thread.as_mut().ok_or("thread")?.read_only = true;
    assert!(
        execute(&services, &ro_scope, "task_cancel", &json!({"taskId": task_id}))
            .await
            .is_err()
    );

    // Read-only child within parent's plan mode -> legally cancelled and delivery disposed.
    set_modes(&child, "approval-required", "plan", Some("coop:read-only"))?;
    let cancel = json!({"taskId": task_id, "clientRequestId": "cancel-ro"});
    let result = execute(&services, &scope, "task_cancel", &cancel).await?;
    assert_eq!(result["status"], "cancel_requested");
    assert_eq!(
        shell.thread_projection(&child)?["runs"][0]["status"],
        "interrupted"
    );

    // Replaying the same clientRequestId must not cancel a newer run on the child.
    let child_copy = child.clone();
    let task_copy = task_id.clone();
    shell.sqlite().submit_write(move |tx| {
        let run_json = json!({
            "id": "run:followup",
            "threadId": child_copy,
            "ordinal": 2,
            "status": "running",
            "providerInstanceId": "codex",
            "delegatedTaskId": task_copy
        })
        .to_string();
        tx.execute(
            "INSERT INTO orchestration_v2_projection_runs
             (run_id,thread_id,ordinal,provider,status,requested_at,payload_json,provider_instance_id)
             VALUES ('run:followup',?1,2,'codex','running','2026-01-01T00:00:00Z',?2,'codex')",
            (&child_copy, &run_json),
        )?;
        Ok(())
    })?;
    assert_eq!(
        execute(&services, &scope, "task_cancel", &cancel).await?,
        result
    );
    let followup_status: String = shell.sqlite().read(|db| {
        Ok(db.query_row(
            "SELECT status FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id='run:followup'",
            [&child],
            |r| r.get(0),
        )?)
    })?;
    assert_eq!(followup_status, "running");
    Ok(())
}
