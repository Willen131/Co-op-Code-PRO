use super::*;
use std::fs;

fn save_settings(home: &Home, settings: &Value) -> TestResult {
    fs::create_dir_all(home.0.join("userdata"))?;
    fs::write(
        home.0.join("userdata/settings.json"),
        serde_json::to_vec(settings)?,
    )?;
    Ok(())
}

fn configure(home: &Home, instances: &[&str]) -> TestResult<Value> {
    let mut settings = json!({"providerInstances":{}});
    let inventory = json!({
        "installed":true,
        "auth":{"status":"authenticated"},
        "models":[
            {"slug":"gemini-4-neon","name":"Gemini 4 Neon","isDefault":true,"isCustom":false,
             "capabilities":{"optionDescriptors":[{"id":"thought_level","type":"select",
                 "options":[{"id":"low"},{"id":"high"}]}]}},
            {"slug":"gemini-4-carbon","name":"Gemini 4 Carbon","isCustom":false}
        ]
    });
    fs::create_dir_all(home.0.join("caches"))?;
    for &instance in instances {
        // A model inventory cannot establish that a driver is installed or signed in.
        let profile = home.0.join("profiles").join(instance);
        fs::create_dir_all(&profile)?;
        crate::provider_hydration::record_antigravity_auth(&home.0, instance, &profile, true)?;
        settings["providerInstances"][instance] = json!({
            "driver":"antigravity","enabled":true,
            "config":{"binaryPath":std::env::current_exe()?,"homePath":profile}
        });
        fs::write(
            home.0.join(format!("caches/{instance}.json")),
            serde_json::to_vec(&inventory)?,
        )?;
    }
    save_settings(home, &settings)?;
    Ok(settings)
}

async fn dispatch(services: &Services, scope: &McpInvocationScope, target: Value) -> ResultValue {
    execute(
        services,
        scope,
        "delegate_task",
        &json!({"task":"check", "target":target}),
    )
    .await
}

fn invalid_reason(result: ResultValue) -> TestResult<String> {
    match result {
        Err(McpError::InvalidRequest { reason }) => Ok(reason),
        other => Err(format!("Expected invalid target, got {other:?}").into()),
    }
}

fn selection(services: &Services, result: &Value) -> TestResult<Value> {
    let shell = services.shell.as_ref().ok_or("shell")?;
    let child = shell.thread_projection(required(result, "childThreadId")?)?;
    let saved = &child["runs"][0]["modelSelection"];
    assert_eq!(&child["thread"]["modelSelection"], saved);
    Ok(saved.clone())
}

#[tokio::test]
async fn unknown_explicit_model_returns_choices_before_creating_any_child() -> TestResult {
    let (home, services, scope) = fixture_in(".tmp/paths")?;
    let mut settings = configure(&home, &["ag-work"])?;
    settings["agentPresets"] = json!([{"id":"unknown","modelSelection":{
        "instanceId":"ag-work","model":"gemini 5 neon"}}]);
    save_settings(&home, &settings)?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    let before = shell.current_sequence();
    let from_preset = json!({"task":"audit","presetId":"unknown"});
    let reason = invalid_reason(execute(&services, &scope, "delegate_task", &from_preset).await)?;
    assert!(reason.contains("gemini-4-neon"), "{reason}");
    for options in [None, Some(json!({"thought_level":"high"}))] {
        let mut target = json!({"providerInstanceId":"ag-work","model":"gemini 5 neon"});
        if let Some(value) = options {
            target["options"] = value;
        }
        let reason = invalid_reason(dispatch(&services, &scope, target).await)?;
        assert!(reason.contains("gemini-4-neon"), "{reason}");
        assert!(reason.contains("thought_level"), "{reason}");
    }
    assert_eq!(shell.current_sequence(), before);
    let count = shell.sqlite().read(|db| {
        Ok(db.query_row(
            "SELECT count(*) FROM orchestration_v2_projection_subagents",
            [],
            |r| r.get::<_, i64>(0),
        )?)
    })?;
    assert_eq!(count, 0);
    Ok(())
}

#[tokio::test]
async fn model_aliases_persist_canonical_slugs_with_and_without_options() -> TestResult {
    let (home, services, scope) = fixture_in(".tmp/paths")?;
    configure(&home, &["ag-work"])?;
    for explicit in [false, true] {
        let mut target = json!({"driverKind":"antigravity","model":"gemini4Neon"});
        if explicit {
            target["options"] = json!({"thought_level":"high"});
        }
        let result = dispatch(&services, &scope, target).await?;
        let saved = selection(&services, &result)?;
        assert_eq!(saved["instanceId"], "ag-work");
        assert_eq!(saved["model"], "gemini-4-neon");
        if explicit {
            assert_eq!(
                saved["options"],
                json!([{"id":"thought_level","value":"high"}])
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn inline_reasoning_model_ids_and_options_persist_the_same_delegation() -> TestResult {
    let (home, services, scope) = fixture_in(".tmp/paths")?;
    let mut settings = configure(&home, &["ag-work"])?;
    settings["defaultModelSelection"] = json!({"instanceId":"ag-work","model":"gemini-4-neon-low"});
    save_settings(&home, &settings)?;
    let models: Vec<Value> = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../scripts/approval-journey/agy-models.json"
    )))?;
    assert_eq!(models.len(), 23);
    let inventory = json!({"installed":true,"auth":{"status":"authenticated"},"models":models});
    let file = home.0.join("caches/ag-work.json");
    let original = serde_json::to_vec(&inventory)?;
    fs::write(&file, &original)?;
    let catalog = crate::provider_option_sanitizer::instance_catalog(&home.0, &settings, "ag-work");
    let rows = catalog["models"].as_array().ok_or("missing models")?;
    assert_eq!(rows.len(), 8);
    assert_eq!(rows[0]["slug"], "gemini-4-neon");
    let public = crate::provider_option_sanitizer::public::model("antigravity", &rows[0])
        .ok_or("missing public model")?;
    assert_eq!(public["options"][0]["id"], "thought_level");
    assert_eq!(public["options"][0]["default"], "high");
    assert_eq!(
        public["options"][0]["values"],
        json!(["low", "medium", "high", "xhigh"])
    );

    for (mut target, slug, level) in [
        (
            json!({"model":"gemini-4-neon","options":{"thought_level":"high"}}),
            "gemini-4-neon",
            Some("high"),
        ),
        (
            json!({"model":"gemini-4-neon","options":{"effort":"high"}}),
            "gemini-4-neon",
            Some("high"),
        ),
        (
            json!({"model":"gemini-4-neon-high"}),
            "gemini-4-neon",
            Some("high"),
        ),
        (
            json!({"model":"gemini-4-carbon","options":{"thought_level":"xhigh"}}),
            "gemini-4-carbon",
            Some("high"),
        ),
        (json!({"model":"claude-opus-5-5"}), "claude-opus-5-5", None),
        (
            json!({"model":"gemini-pro-orchestrator-neon"}),
            "gemini-pro-orchestrator-neon",
            None,
        ),
        (json!({}), "gemini-4-neon", Some("low")),
    ] {
        target["driverKind"] = json!("antigravity");
        let result = dispatch(&services, &scope, target).await?;
        let saved = selection(&services, &result)?;
        assert_eq!(saved["instanceId"], "ag-work");
        assert_eq!(saved["model"], slug);
        let expected = level.map_or_else(
            || json!([]),
            |level| json!([{"id":"thought_level","value":level}]),
        );
        assert_eq!(saved["options"], expected);
    }
    assert_eq!(fs::read(&file)?, original);
    Ok(())
}

#[tokio::test]
async fn driver_only_filters_instances_before_disclosing_candidates() -> TestResult {
    let (home, services, scope) = fixture_in(".tmp/paths")?;
    let mut settings = configure(&home, &["ag-work", "ag-test", "ag-secret"])?;
    settings["projectSettingsOverrides"]["p"]["providerInstances"]["ag-secret"]["enabled"] =
        json!(false);
    save_settings(&home, &settings)?;
    let target = json!({"driverKind":"antigravity"});
    let ambiguous = invalid_reason(dispatch(&services, &scope, target.clone()).await)?;
    for field in ["providerInstanceId", "ag-work", "ag-test"] {
        assert!(ambiguous.contains(field), "{ambiguous}");
    }
    assert!(!ambiguous.contains("ag-secret"));
    invalid_reason(dispatch(&services, &scope, json!({"providerInstanceId":"ag-secret"})).await)?;
    settings["managedPolicy"]["limits"]["providers"]["allowedDrivers"] = json!(["codex"]);
    save_settings(&home, &settings)?;
    let hidden = invalid_reason(dispatch(&services, &scope, target).await)?;
    assert!(hidden.contains("providerInstanceId"));
    assert!(!hidden.contains("ag-") && !hidden.contains("managedPolicy"));
    invalid_reason(dispatch(&services, &scope, json!({"providerInstanceId":"ag-work"})).await)?;
    Ok(())
}

#[tokio::test]
async fn same_name_online_instance_wins_and_cross_instance_uses_visible_default() -> TestResult {
    let (home, services, scope) = fixture_in(".tmp/paths")?;
    let mut settings = configure(&home, &["ag-work", "antigravity"])?;
    settings["providerModelPreferences"]["ag-work"]["hiddenModels"] = json!(["gemini-4-neon"]);
    save_settings(&home, &settings)?;
    let direct = dispatch(&services, &scope, json!({"driverKind":"antigravity"})).await?;
    let saved = selection(&services, &direct)?;
    assert_eq!(saved["instanceId"], "antigravity");
    assert_eq!(saved["model"], "gemini-4-neon");
    let other = dispatch(&services, &scope, json!({"providerInstanceId":"ag-work"})).await?;
    assert_eq!(selection(&services, &other)?["model"], "gemini-4-carbon");
    settings["projectSettingsOverrides"]["p"]["defaultModelSelection"] =
        json!({"instanceId":"antigravity","model":"gemini4Carbon"});
    save_settings(&home, &settings)?;
    let preferred = dispatch(&services, &scope, json!({"driverKind":"antigravity"})).await?;
    assert_eq!(
        selection(&services, &preferred)?["model"],
        "gemini-4-carbon"
    );
    Ok(())
}

#[tokio::test]
async fn changed_inventory_does_not_block_an_inherited_parent_model() -> TestResult {
    let (home, services, scope) = fixture_in(".tmp/paths")?;
    configure(&home, &["ag-work"])?;
    let parent = dispatch(&services, &scope, json!({"providerInstanceId":"ag-work"})).await?;
    let prior = selection(&services, &parent)?;
    let mut child_scope = scope.clone();
    let caller = child_scope.thread.as_mut().ok_or("scope")?;
    caller.provider_instance_id = "ag-work".into();
    caller.thread_id = required(&parent, "childThreadId")?.into();
    caller.subagent = true;
    fs::write(
        home.0.join("caches/ag-work.json"),
        serde_json::to_vec(&json!({"models":[{"slug":"other","isCustom":false}]}))?,
    )?;
    let child = dispatch(&services, &child_scope, json!({})).await?;
    let saved = selection(&services, &child)?;
    assert_eq!(saved["model"], prior["model"]);
    assert_eq!(saved["instanceId"], prior["instanceId"]);
    Ok(())
}
