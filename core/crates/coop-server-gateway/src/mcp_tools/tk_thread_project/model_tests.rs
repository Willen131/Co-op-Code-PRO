use super::*;

fn catalog(dir: &Fixture) -> TestResult {
    std::fs::create_dir_all(dir.0.join("userdata"))?;
    std::fs::create_dir_all(dir.0.join("caches"))?;
    std::fs::write(
        dir.0.join("userdata/settings.json"),
        json!({"providerInstances":{"work":{"driver":"antigravity","enabled":true}}}).to_string(),
    )?;
    std::fs::write(
        dir.0.join("caches/work.json"),
        serde_json::to_vec(&json!({"models":[{
            "slug":"gemini-4-neon","name":"Gemini 4 Neon","isCustom":false,
            "capabilitiesProbed":true,"capabilities":{"optionDescriptors":[{
                "id":"thought_level","type":"select","options":[{"id":"low"},{"id":"high"}]
            }]}
        }]}))?,
    )?;
    Ok(())
}

fn caller_scope(scope: &mut McpInvocationScope, id: &str) {
    scope.client = None;
    scope.thread = Some(McpThreadScope {
        thread_id: id.into(),
        provider_instance_id: "work".into(),
        provider_session_id: "session".into(),
        subagent: false,
        profile_tier: McpProfileTier::SmartTiered,
        prewarmed_groups: vec![],
        read_only: false,
    });
}

#[tokio::test]
async fn explicit_models_are_resolved_before_launch_configure_and_batch() -> TestResult {
    let (dir, services, mut scope) = fixture()?;
    catalog(&dir)?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    let launch = |model: &str| {
        json!({
            "title":"Parent","message":"start","projectId":"p",
            "modelSelection":{"instanceId":"work","model":model}
        })
    };
    let before = shell.current_sequence();
    let error = invoke(
        &services,
        &scope,
        "coop_thread_launch",
        launch("gemini 5 neon"),
    )
    .await
    .err()
    .ok_or("unknown model launched")?;
    assert!(error.to_string().contains("gemini-4-neon"));
    assert_eq!(shell.current_sequence(), before);
    let parent = invoke(
        &services,
        &scope,
        "coop_thread_launch",
        launch("gemini4Neon"),
    )
    .await?;
    let id = field(&parent, "threadId")?;
    assert_eq!(parent["modelSelection"]["model"], "gemini-4-neon");
    let projection = shell.thread_projection(id)?;
    assert_eq!(
        projection["thread"]["modelSelection"],
        parent["modelSelection"]
    );
    assert_eq!(
        projection["runs"][0]["modelSelection"]["model"],
        "gemini-4-neon"
    );
    let configure = |model: &str| {
        json!({
            "threadId":id,"modelSelection":{"instanceId":"work","model":model,
                "options":[{"id":"thought_level","value":"high"}]}
        })
    };
    let before = shell.current_sequence();
    assert!(
        invoke(
            &services,
            &scope,
            "coop_thread_configure",
            configure("gemini 5 neon")
        )
        .await
        .is_err()
    );
    assert_eq!(shell.current_sequence(), before);
    let receipt = invoke(
        &services,
        &scope,
        "coop_thread_configure",
        configure("Gemini 4 Neon"),
    )
    .await?;
    assert_eq!(receipt["sequence"], shell.current_sequence());
    let expected = configure("gemini-4-neon");
    assert_eq!(receipt["modelSelection"], expected["modelSelection"]);
    assert_eq!(
        thread(shell, id)?["modelSelection"],
        expected["modelSelection"]
    );
    caller_scope(&mut scope, id);
    let before = shell.current_sequence();
    let invalid_batch = json!({"threads":[
        {"title":"First","target":{"model":"gemini-4-neon"}},
        {"title":"Second","target":{"model":"gemini 5 neon"}}
    ]});
    assert!(
        invoke(&services, &scope, "create_threads", invalid_batch)
            .await
            .is_err()
    );
    assert_eq!(shell.current_sequence(), before);
    let batch = json!({"threads":[
        {"title":"Child","target":{"model":"gemini4Neon"}},
        {"title":"Override","target":{"model":"Gemini 4 Neon","options":{"thought_level":"low"}}}
    ]});
    let result = invoke(&services, &scope, "create_threads", batch).await?;
    let row = &result["threads"][0];
    assert_eq!(row["model"], "gemini-4-neon");
    let child = thread(shell, field(row, "threadId")?)?;
    assert_eq!(child["modelSelection"], expected["modelSelection"]);
    let second = thread(shell, field(&result["threads"][1], "threadId")?)?;
    assert_eq!(second["modelSelection"]["model"], "gemini-4-neon");
    assert_eq!(
        second["modelSelection"]["options"],
        json!([{"id":"thought_level","value":"low"}])
    );
    Ok(())
}

#[tokio::test]
async fn inherited_models_remain_usable_after_catalog_changes() -> TestResult {
    let (dir, services, mut scope) = fixture()?;
    catalog(&dir)?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    shell.launch_thread_internal(&json!({
        "threadId":"old","commandId":"create-old","projectId":"p","title":"Existing",
        "modelSelection":{"instanceId":"work","model":"retired-slug","options":[]}
    }))?;
    let send = invoke(
        &services,
        &scope,
        "coop_thread_send",
        json!({"threadId":"old","message":"resume","freshContext":true}),
    )
    .await?;
    assert!(send["runId"].is_string());
    caller_scope(&mut scope, "old");
    let launched = invoke(
        &services,
        &scope,
        "coop_thread_launch",
        json!({"title":"Child"}),
    )
    .await?;
    assert_eq!(launched["modelSelection"]["model"], "retired-slug");
    let batch = invoke(&services, &scope, "create_threads", json!({"threads":[{}]})).await?;
    assert_eq!(batch["threads"][0]["model"], "retired-slug");
    Ok(())
}
