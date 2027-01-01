//! Exercise preset admission and persisted metadata through the external HTTP router.
use super::*;

#[path = "delegated.rs"]
mod delegated;

const DISPATCH: &str = "coop_dispatch_task";
const PRIVATE: &str = "Read the private project guide.";

async fn configured(home: &TempDir) -> TestResult<TestEnv> {
    let root = home.0.join("project");
    std::fs::create_dir_all(&root)?;
    write_json(
        &home.0.join("userdata/settings.json"),
        &json!({
            "providerInstances":{
                "codex":offline_codex_cfg(), "claudeAgent":offline_claude_cfg(&home.0,false),
                "work":online_antigravity(&home.0,"work")?,
                "alternate":online_antigravity(&home.0,"alternate")?
            },
            "providerModelPreferences":{"work":{"hiddenModels":["hidden-model"]}},
            "agentPresets":[
                {"id":"inspect-only","name":"Project Reviewer","readOnly":true,
                    "instructions":PRIVATE,"skills":["review","file-check"],
                    "maxContextTokens":64000,"maxTurnsFallback":7,"maxToolCalls":6,
                    "modelSelection":{"instanceId":"work","model":"Gemini 4.Neon"}},
                {"id":"hidden","name":"Disabled","readOnly":true,
                    "modelSelection":{"instanceId":"work","model":"Hidden Model"}},
                {"id":"builder","name":"Builder","readOnly":false,
                    "modelSelection":{"instanceId":"work","model":"other"}}
            ]
        }),
    )?;
    write_json(
        &home.0.join("caches/work.json"),
        &json!({
            "installed":true,"auth":{"status":"authenticated"},
            "models":[
                {"slug":"other","isDefault":true,"isCustom":false},
                {"slug":"gemini-4-neon","isCustom":false},
                {"slug":"hidden-model","isCustom":false}
            ]
        }),
    )?;
    write_json(
        &home.0.join("caches/alternate.json"),
        &json!({
            "installed":true,"auth":{"status":"authenticated"},
            "models":[{"slug":"alt-model","isCustom":false}]
        }),
    )?;
    let env = spawn_env(&home.0, &root).await?;
    create_project(&env, "p", &root, Value::Null)?;
    Ok(env)
}

fn review() -> Value {
    json!({"projectId":"p","title":"Review","prompt":"Check one change","presetId":"Project Reviewer"})
}

fn assert_review(env: &TestEnv, row: &Value, model: &str) -> TestResult {
    assert_eq!(row["presetId"], "inspect-only");
    assert_eq!(row["presetReadOnly"], true);
    assert_eq!(row["runtimeMode"], "approval-required");
    assert_eq!(row["interactionMode"], "plan");
    let projection = env
        .shell
        .thread_projection(row["threadId"].as_str().ok_or("thread id")?)?;
    let thread = &projection["thread"];
    assert_eq!(thread["modelSelection"]["model"], model);
    assert_eq!(thread["runtimeMode"], "approval-required");
    assert_eq!(thread["interactionMode"], "plan");
    let tags = thread["tags"].as_array().ok_or("missing tags")?;
    assert!(tags.iter().any(|tag| tag == "coop:preset:inspect-only"));
    assert!(tags.iter().any(|tag| tag == "coop:read-only"));
    let run = &projection["runs"][0];
    assert_eq!(run["presetId"], "inspect-only");
    assert_eq!(run["presetReadOnly"], true);
    assert_eq!(
        run["presetBudget"],
        json!({"maxContextTokens":64000,"maxTurnsFallback":7,"maxToolCalls":6})
    );
    let prompt = projection["messages"][0]["text"].as_str().ok_or("prompt")?;
    assert!(prompt.starts_with(coop_server_runtime::READ_ONLY_SUBAGENT_BRIEFING_GUARD));
    assert!(prompt.contains(PRIVATE));
    assert!(prompt.contains("[Skills: review, file-check]"));
    assert!(prompt.ends_with("Check one change"));
    Ok(())
}

#[tokio::test]
async fn presets_resolve_in_single_and_batch_dispatch_without_publishing_private_prompts()
-> TestResult {
    let home = TempDir::new("preset-dispatch")?;
    let env = configured(&home).await?;
    let client = http_client()?;
    let caps = call_tool(
        &client,
        &env,
        1,
        "coop_list_capabilities",
        json!({"projectId":"p"}),
    )
    .await?;
    let presets = &structured_content(&caps, "capabilities")?["presets"];
    assert_eq!(presets[0]["skills"], json!(["review", "file-check"]));
    assert_eq!(presets[0]["modelAvailable"], true);
    assert_eq!(presets[0]["modelSelection"]["model"], "gemini-4-neon");
    assert_eq!(presets[1]["modelAvailable"], false);
    assert!(presets[1]["modelSelection"].is_null());
    assert!(!caps.to_string().contains(PRIVATE));
    let single = call_tool(&client, &env, 2, DISPATCH, review()).await?;
    assert_review(
        &env,
        structured_content(&single, "review")?,
        "gemini-4-neon",
    )?;
    assert!(!single.to_string().contains(PRIVATE));
    let mut overridden = review();
    overridden["modelSelection"] = json!({"instanceId":"work","model":"other"});
    overridden["isolation"] = json!("root");
    let mut bad = review();
    bad["runtimeMode"] = json!("full-access");
    let mut builder = review();
    builder["presetId"] = json!("builder");
    builder["runtimeMode"] = json!("full-access");
    let batch = call_tool(
        &client,
        &env,
        3,
        DISPATCH,
        json!({"tasks":[overridden,bad,builder]}),
    )
    .await?;
    let output = structured_content(&batch, "batch")?;
    assert_eq!(output["succeeded"], 2, "{output}");
    assert_eq!(output["failed"], 1);
    assert_review(&env, &output["results"][0], "other")?;
    assert_eq!(output["results"][1]["ok"], false);
    assert_eq!(output["results"][2]["runtimeMode"], "approval-required");
    assert_eq!(output["results"][2]["interactionMode"], "default");
    assert!(!batch.to_string().contains(PRIVATE));
    env.shutdown().await
}

#[tokio::test]
async fn preset_denials_have_no_thread_side_effects() -> TestResult {
    let home = TempDir::new("preset-denied")?;
    let env = configured(&home).await?;
    let client = http_client()?;
    let before = env.shell.current_sequence();
    for (index, (key, value)) in [
        ("runtimeMode", json!("auto")),
        ("runtimeMode", json!("auto-accept-edits")),
        ("interactionMode", json!("default")),
        ("isolation", json!("worktree")),
        ("presetReadOnly", json!(false)),
        ("presetBudget", json!({"maxToolCalls":99})),
        ("presetPrewarmToolGroups", json!(["browser"])),
        ("presetId", json!("hidden")),
        ("presetId", json!("absent")),
        ("presetId", Value::Null),
    ]
    .into_iter()
    .enumerate()
    {
        let mut task = review();
        task[key] = value;
        let output = call_tool(&client, &env, index as u64 + 1, DISPATCH, task).await?;
        assert!(
            output.get("error").is_some() || output["result"]["isError"] == true,
            "{key}: {output}"
        );
        assert!(!output.to_string().contains(PRIVATE));
        assert_eq!(env.shell.current_sequence(), before);
    }
    env.shutdown().await
}

#[tokio::test]
async fn preset_followup_rechecks_the_effective_provider_after_project_revocation() -> TestResult {
    let home = TempDir::new("preset-followup")?;
    let env = configured(&home).await?;
    let client = http_client()?;
    let mut task = review();
    task["modelSelection"] = json!({"instanceId":"alternate","model":"alt-model"});
    let output = call_tool(&client, &env, 1, DISPATCH, task).await?;
    let launched = structured_content(&output, "launch alternate provider")?;
    assert_review(&env, launched, "alt-model")?;
    let followup = json!({
        "threadId":launched["threadId"],"prompt":"Check again","delivery":"queue_after_active"
    });
    let allowed = call_tool(&client, &env, 2, "coop_send_followup", followup.clone()).await?;
    let receipt = structured_content(&allowed, "followup before revocation")?;
    let projection = env
        .shell
        .thread_projection(launched["threadId"].as_str().ok_or("thread")?)?;
    let run = projection["runs"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| row["id"] == receipt["runId"])
        .ok_or("followup run")?;
    assert_eq!(run["presetId"], "inspect-only");
    assert_eq!(run["presetReadOnly"], true);
    assert_eq!(run["presetBudget"]["maxToolCalls"], 6);
    let before = env.shell.current_sequence();
    let path = home.0.join("userdata/settings.json");
    let mut settings: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
    settings["projectSettingsOverrides"] =
        json!({"p":{"providerInstances":{"alternate":{"enabled":false}}}});
    write_json(&path, &settings)?;
    let response = call_tool(&client, &env, 3, "coop_send_followup", followup).await?;
    assert!(
        response
            .to_string()
            .contains("Provider is unavailable for this project"),
        "{response}"
    );
    assert_eq!(env.shell.current_sequence(), before);
    env.shutdown().await
}
