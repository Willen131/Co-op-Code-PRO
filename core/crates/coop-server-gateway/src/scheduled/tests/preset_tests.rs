use super::*;

pub(super) fn save_presets(dir: &TestDir) -> TestResult {
    crate::ws_rpc_settings::SettingsStore::open(&dir.0).apply_patch(&json!({
        "agentPresets":[
            {"id":"review","name":"Code Reviewer","readOnly":true,
             "modelSelection":{"instanceId":"codex","model":"preset-model"},
             "instructions":"Review the diff.","skills":["lint","tests"],
             "maxToolCalls":7,"maxContextTokens":64000,"maxTurnsFallback":3},
            {"id":"writer","name":"Code Writer","readOnly":false,
             "modelSelection":{"instanceId":"codex","model":"writer-model"}}
        ]
    }))?;
    Ok(())
}

fn scheduled_review() -> Value {
    json!({
        "commandId":"test","title":"Review","prompt":"Check changes.","enabled":false,
        "projectId":"project","threadMode":"continue","presetId":"code_reviewer",
        "schedule":{"type":"interval","everyMs":120000}
    })
}

#[tokio::test]
async fn scheduled_preset_resolves_on_save_and_each_dispatch() -> TestResult {
    let (dir, tasks) = fixture()?;
    let shell = shell_for_tasks(&dir, &tasks)?;
    let tasks = tasks.with_shell(Arc::clone(&shell));
    save_presets(&dir)?;
    let mut input = scheduled_review();
    input["presetBudget"] = json!({"maxToolCalls":999});
    input["presetReadOnly"] = json!(false);
    let saved = rpc(&tasks, "upsert", input).await?;
    let saved = &saved["task"];
    assert_eq!(saved["presetId"], "review");
    assert_eq!(saved["runtimeMode"], "approval-required");
    assert_eq!(saved["interactionMode"], "plan");
    assert_eq!(saved["workspaceStrategy"], json!({"type":"root"}));
    assert_eq!(saved["modelSelection"]["model"], "preset-model");
    let first = rpc(&tasks, "runNow", json!({"id":ID})).await?;
    assert_eq!(first["task"]["presetId"], "review");
    assert_eq!(first["task"]["lastRunStatus"], "succeeded", "{first}");
    let tid = required(&first, "threadId")?;
    let next = rpc(&tasks, "runNow", json!({"id":ID})).await?;
    assert_eq!(next["threadId"], tid, "{next}");
    let projection = shell.thread_projection(tid)?;
    let thread = &projection["thread"];
    assert_eq!(thread["runtimeMode"], "approval-required");
    assert_eq!(thread["interactionMode"], "plan");
    let tags = thread["tags"].as_array().ok_or("missing tags")?;
    assert!(tags.contains(&json!("coop:read-only")));
    assert!(tags.contains(&json!("coop:preset:review")));
    let prompt = required(&projection["messages"][0], "text")?;
    assert!(prompt.contains(coop_server_runtime::READ_ONLY_SUBAGENT_BRIEFING_GUARD));
    assert!(prompt.contains("Review the diff."));
    assert!(prompt.contains("[Skills: lint, tests]"));
    assert!(prompt.ends_with("Check changes."));
    let runs = projection["runs"].as_array().ok_or("runs")?;
    assert_eq!(runs.len(), 2);
    for run in runs {
        assert_eq!(run["modelSelection"]["model"], "preset-model");
        assert_eq!(
            run["presetBudget"],
            json!({"maxToolCalls":7,"maxContextTokens":64000,"maxTurnsFallback":3})
        );
    }
    let mut detach = saved.clone();
    detach["presetId"] = Value::Null;
    detach["threadId"] = json!(tid);
    assert!(rpc(&tasks, "upsert", detach.clone()).await.is_err());
    crate::ws_rpc_settings::SettingsStore::open(&dir.0).apply_patch(&json!({"agentPresets":[]}))?;
    let before = shell.current_sequence();
    let missing = rpc(&tasks, "runNow", json!({"id":ID})).await?;
    assert_eq!(missing["task"]["lastRunStatus"], "failed");
    assert_eq!(shell.current_sequence(), before);
    detach["threadMode"] = json!("new_thread");
    let unbound = rpc(&tasks, "upsert", detach).await?;
    assert!(unbound["task"]["threadId"].is_null());
    assert!(unbound["task"]["presetId"].is_null());
    Ok(())
}

#[tokio::test]
async fn read_only_schedule_rejects_conflicting_modes_and_writable_bindings() -> TestResult {
    let (dir, tasks) = fixture()?;
    let shell = shell_for_tasks(&dir, &tasks)?;
    let tasks = tasks.with_shell(Arc::clone(&shell));
    save_presets(&dir)?;
    let mut input = scheduled_review();
    input["runtimeMode"] = json!("inherit");
    input["interactionMode"] = json!("inherit");
    for (key, value) in [
        ("runtimeMode", json!("full-access")),
        ("runtimeMode", json!("auto")),
        ("runtimeMode", json!("auto-accept-edits")),
        ("interactionMode", json!("default")),
        ("approvalDelegation", json!("parent")),
        ("isolation", json!("worktree")),
        (
            "workspaceStrategy",
            json!({"type":"worktree","baseRef":"main"}),
        ),
        (
            "workspaceStrategy",
            json!({"type":"existing_worktree","worktreePath":"repo"}),
        ),
        ("presetId", json!("missing")),
    ] {
        let mut conflict = input.clone();
        conflict[key] = value;
        assert!(rpc(&tasks, "upsert", conflict).await.is_err(), "{key}");
    }
    let saved = rpc(&tasks, "upsert", input.clone()).await?;
    assert_eq!(saved["task"]["runtimeMode"], "approval-required");
    assert_eq!(saved["task"]["interactionMode"], "plan");
    let mut writable = task();
    writable["commandId"] = json!("writable");
    writable["schedule"] = json!({"type":"interval","everyMs":120000});
    writable["enabled"] = json!(false);
    writable["presetId"] = json!("writer");
    writable["silentOnPass"] = json!(true);
    assert!(rpc(&tasks, "upsert", writable.clone()).await.is_err());
    writable["silentOnPass"] = json!(false);
    rpc(&tasks, "upsert", writable).await?;
    let result = rpc(&tasks, "runNow", json!({"id":"scheduled-task:writable"})).await?;
    let tid = required(&result, "threadId")?.to_owned();
    input["threadId"] = json!(tid);
    assert!(rpc(&tasks, "upsert", input).await.is_err());
    tasks.sqlite.submit_write(move |tx| {
        tx.execute(
            "UPDATE scheduled_tasks SET thread_id=? WHERE task_id=?",
            params![tid, ID],
        )?;
        Ok(())
    })?;
    let before = shell.current_sequence();
    let blocked = rpc(&tasks, "runNow", json!({"id":ID})).await?;
    assert_eq!(blocked["task"]["lastRunStatus"], "failed");
    assert_eq!(shell.current_sequence(), before);
    Ok(())
}

#[tokio::test]
async fn saved_id_never_follows_another_presets_display_name() -> TestResult {
    let (dir, tasks) = fixture()?;
    let shell = shell_for_tasks(&dir, &tasks)?;
    let tasks = tasks.with_shell(Arc::clone(&shell));
    save_presets(&dir)?;
    let saved = rpc(&tasks, "upsert", scheduled_review()).await?;
    let mut edit = saved["task"].clone();
    edit.as_object_mut().ok_or("task")?.remove("presetId");
    crate::ws_rpc_settings::SettingsStore::open(&dir.0).apply_patch(&json!({
        "agentPresets":[{"id":"different","name":"review","readOnly":true,
            "modelSelection":{"instanceId":"codex","model":"other-model"}}]
    }))?;
    assert!(rpc(&tasks, "upsert", edit.clone()).await.is_err());
    let before = shell.current_sequence();
    let blocked = rpc(&tasks, "runNow", json!({"id":ID})).await?;
    assert_eq!(blocked["task"]["lastRunStatus"], "failed");
    assert_eq!(blocked["task"]["presetId"], "review");
    assert!(required(&blocked["task"], "lastRunError")?.contains("saved preset"));
    assert_eq!(shell.current_sequence(), before);
    edit["presetId"] = json!("different");
    let selected = rpc(&tasks, "upsert", edit).await?;
    assert_eq!(selected["task"]["presetId"], "different");
    Ok(())
}

#[tokio::test]
async fn project_revocation_blocks_the_preset_even_when_task_model_is_allowed() -> TestResult {
    let (dir, tasks) = fixture()?;
    let shell = shell_for_tasks(&dir, &tasks)?;
    let tasks = tasks.with_shell(Arc::clone(&shell));
    let settings = crate::ws_rpc_settings::SettingsStore::open(&dir.0);
    settings.apply_patch(&json!({
        "providerInstances":{"work":{"driver":"codex","enabled":true}},
        "agentPresets":[{"id":"review","name":"Code Reviewer","readOnly":true,
            "modelSelection":{"instanceId":"work","model":"private-model"}}]
    }))?;
    let mut input = scheduled_review();
    input["modelSelection"] = json!({"instanceId":"codex","model":"public-model"});
    rpc(&tasks, "upsert", input.clone()).await?;
    settings.apply_patch(&json!({
        "projectSettingsOverrides":{"project":{"providerInstances":{"work":{"enabled":false}}}}
    }))?;
    assert!(rpc(&tasks, "upsert", input).await.is_err());
    let before = shell.current_sequence();
    let blocked = rpc(&tasks, "runNow", json!({"id":ID})).await?;
    assert_eq!(blocked["task"]["lastRunStatus"], "failed");
    assert!(required(&blocked["task"], "lastRunError")?.contains("provider instance unavailable"));
    assert_eq!(shell.current_sequence(), before);
    Ok(())
}

#[tokio::test]
async fn bound_preset_rejects_an_external_direct_run_at_save_and_execution() -> TestResult {
    let (dir, tasks) = fixture()?;
    let shell = shell_for_tasks(&dir, &tasks)?;
    let tasks = tasks.with_shell(Arc::clone(&shell));
    save_presets(&dir)?;
    rpc(&tasks, "upsert", scheduled_review()).await?;
    let first = rpc(&tasks, "runNow", json!({"id":ID})).await?;
    let tid = required(&first, "threadId")?.to_owned();
    tasks.sqlite.submit_write(move |tx| {
        tx.execute(
            "INSERT INTO orchestration_v2_projection_runs
               (run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
             VALUES ('direct-run:external',?1,2,'external','running','1',
               '{\"id\":\"direct-run:external\",\"status\":\"running\"}')",
            [tid],
        )?;
        Ok(())
    })?;
    assert!(rpc(&tasks, "upsert", first["task"].clone()).await.is_err());
    let before = shell.current_sequence();
    let blocked = rpc(&tasks, "runNow", json!({"id":ID})).await?;
    assert_eq!(blocked["task"]["lastRunStatus"], "failed");
    assert!(required(&blocked["task"], "lastRunError")?.contains("direct runner"));
    assert_eq!(shell.current_sequence(), before);
    Ok(())
}
