use super::*;
use crate::provider_option_sanitizer::{instance_catalog, selection_settings};
use crate::ws_rpc_settings::SettingsStore;

#[test]
fn rollback_catalog_respects_custom_drivers_and_cache_revocation() -> TestResult {
    let fixture = Fixture::new()?;
    let settings = json!({"providerInstances":{
        "work":{"driver":"claudeAgent"}, "other":{"driver":"grok"}
    }});
    let home = &fixture.0;
    let catalog = |id| instance_catalog(home, &settings, id);
    assert_eq!(catalog("work")["supportsConversationRollback"], true);
    assert_eq!(catalog("work")["driver"], "claudeAgent");
    std::fs::create_dir_all(home.join("caches"))?;
    std::fs::write(
        home.join("caches/work.json"),
        r#"{"supportsConversationRollback":false}"#,
    )?;
    std::fs::write(
        home.join("caches/other.json"),
        r#"{"supportsConversationRollback":true}"#,
    )?;
    assert_eq!(catalog("work")["supportsConversationRollback"], false);
    assert_eq!(catalog("other")["supportsConversationRollback"], false);
    Ok(())
}

#[test]
fn invalid_options_fail_before_handoff_or_reuse_writes() -> TestResult {
    let fixture = Fixture::new()?;
    let shell = fixture.open()?;
    shell.dispatch_command(&create("source"))?;
    let before = shell.current_sequence();
    let invalid = json!({"instanceId":"claudeAgent","model":"test","options":[{"id":"thinking","value":"high"}]});
    let context = json!({"version":1,"records":[],"oneOffModelSelection":invalid});
    for command in [
        json!({"type":"provider.switch","modelSelection":invalid}),
        json!({"type":"thread.model-selection.set","modelSelection":invalid}),
        json!({"type":"message.dispatch","messageId":"msg","text":"run","attachments":[],
            "dispatchMode":{"type":"start_immediately"},"modelSelection":invalid}),
        json!({"type":"message.dispatch","messageId":"msg","text":"run","attachments":[],
            "dispatchMode":{"type":"queue_after_active"},"context":context}),
        json!({"type":"queued-run.edit","runId":"queued","text":"edit","context":context}),
        json!({"type":"delegated_task.request","parentThreadId":"source","parentRunId":"r","parentNodeId":"n",
            "task":"work","runtimeMode":"auto","interactionMode":"default","createdBy":"user",
            "creationSource":"web","modelSelection":invalid}),
        json!({"type":"thread.create","projectId":"p","initialMessage":{
            "messageId":"initial","text":"run","context":context,"attachments":[]}}),
    ] {
        let mut request = command.clone();
        request["threadId"] = json!("source");
        request["commandId"] = json!("bad");
        let result = shell.dispatch_command(&request);
        assert!(
            matches!(&result, Err(GatewayError::BadRequest{reason}) if reason.contains("thinking")),
            "{command}: {result:?}"
        );
        assert_eq!(shell.current_sequence(), before);
    }
    assert!(
        shell
            .launch_thread(
                &json!({"commandId":"reuse","threadId":"source","projectId":"p",
        "reuseExistingThread":true,"title":"Wrong title","initialMessage":{"text":"go",
        "attachments":[],"context":context}})
            )
            .is_err()
    );
    assert_eq!(shell.current_sequence(), before);
    assert_eq!(
        shell.thread_projection("source")?["thread"]["title"],
        "Source"
    );
    Ok(())
}

#[test]
fn custom_model_validation_is_atomic_for_replacement_and_upsert() -> TestResult {
    let fixture = Fixture::new()?;
    let store = SettingsStore::open(&fixture.0);
    let valid = json!({"driver":"claudeAgent","config":{"customModels":["legacy",{
    "slug":"custom","name":"Custom","maxContextTokens":5000,"autoCompactThreshold":4000,
    "capabilities":{"optionDescriptors":[
        {"type":"select","label":"Effort","id":"effort","options":[{"id":"xhigh","label":"Extra"}]},
        {"type":"boolean","label":"Ultracode","id":"ultracode"}
    ]}}]}});
    store.apply_patch(&json!({"providerInstances":{"work":valid}}))?;
    let path = fixture.0.join("userdata/settings.json");
    let bytes = std::fs::read(&path)?;
    for (key, value) in [
        ("/autoCompactThreshold", json!(5000)),
        ("/slug", json!("legacy")),
        (
            "/capabilities/optionDescriptors/0/options/0/id",
            json!("ultracode"),
        ),
        ("/capabilities/optionDescriptors/1/id", json!("effort")),
        ("/capabilities/optionDescriptors/1/type", json!("select")),
        ("/capabilities/optionDescriptors/1/id", json!("unknown")),
    ] {
        let mut invalid = valid.clone();
        *invalid["config"]["customModels"][1]
            .pointer_mut(key)
            .ok_or("test field missing")? = value;
        assert!(
            store
                .apply_patch(&json!({"providerInstances":{"work":invalid}}))
                .is_err()
        );
        assert!(
            store
                .apply_request(&json!({"patch":{},"providerInstanceMutation":{
            "operation":"upsert","instanceId":"work","instance":invalid}}))
                .is_err()
        );
        assert_eq!(std::fs::read(&path)?, bytes);
    }
    let shell = fixture.open()?;
    let mut request = create("custom");
    request["modelSelection"] =
        json!({"instanceId":"work","model":"custom","options":{"effort":"ultracode"}});
    shell.dispatch_command(&request)?;
    assert_eq!(
        shell.thread_projection("custom")?["thread"]["modelSelection"]["options"],
        json!([{"id":"effort","value":"xhigh"},{"id":"ultracode","value":true}])
    );
    Ok(())
}

#[test]
fn cache_refreshes_on_settings_and_catalog_edits_without_breaking_replay() -> TestResult {
    let fixture = Fixture::new()?;
    let shell = fixture.open()?;
    let home = shell.home_dir();
    let old = selection_settings(home);
    SettingsStore::open(home)
        .apply_patch(&json!({"providerInstances":{"work":{"driver":"codex"}}}))?;
    let settings = selection_settings(home);
    assert!(!Arc::ptr_eq(&old, &settings));
    assert!(Arc::ptr_eq(&settings, &selection_settings(home)));
    let file = home.join("caches/work.json");
    std::fs::create_dir_all(home.join("caches"))?;
    let write = |value: &str| {
        std::fs::write(
            &file,
            json!({"models":[{"slug":"test","capabilities":{
        "optionDescriptors":[{"id":"reasoningEffort","type":"select","options":[{"id":value}]}]}}]})
            .to_string(),
        )
    };
    write("high")?;
    let first = instance_catalog(home, &settings, "work");
    assert!(Arc::ptr_eq(
        &first,
        &instance_catalog(home, &settings, "work")
    ));
    let mut request = create("first");
    request["modelSelection"] =
        json!({"instanceId":"work","model":"test","options":{"reasoningEffort":"high"}});
    let receipt = shell.dispatch_command(&request)?;
    write("low")?;
    assert!(!Arc::ptr_eq(
        &first,
        &instance_catalog(home, &settings, "work")
    ));
    assert_eq!(shell.dispatch_command(&request)?, receipt);
    request["threadId"] = json!("second");
    request["commandId"] = json!("create-second");
    assert!(shell.dispatch_command(&request).is_err());
    let fork = json!({"type":"thread.fork","commandId":"fork","sourceThreadId":"first",
        "targetThreadId":"forked","createdBy":"user","creationSource":"web","sourcePoint":{"type":"latest_stable"}});
    assert!(
        matches!(shell.dispatch_command(&fork), Err(GatewayError::BadRequest{reason}) if reason.contains("reasoningEffort"))
    );
    Ok(())
}

fn antigravity_catalog(fixture: &Fixture) -> TestResult {
    SettingsStore::open(&fixture.0).apply_patch(&json!({"providerInstances":{
        "work":{"driver":"antigravity","enabled":true}
    }}))?;
    std::fs::create_dir_all(fixture.0.join("caches"))?;
    std::fs::write(
        fixture.0.join("caches/work.json"),
        json!({"models":[{
            "slug":"gemini-4-neon", "name":"Gemini 4 Neon", "isCustom":false,
            "capabilities":{"optionDescriptors":[{
                "id":"thought_level","type":"select","label":"Thinking",
                "options":[{"id":"high","label":"High"}]
            }]}
        }]})
        .to_string(),
    )?;
    Ok(())
}

#[test]
fn explicit_ws_models_are_checked_before_writes_and_saved_as_catalog_slugs() -> TestResult {
    let fixture = Fixture::new()?;
    antigravity_catalog(&fixture)?;
    let shell = fixture.open()?;
    shell.dispatch_command(&create("source"))?;
    for options in [false, true] {
        let mut selection = json!({"instanceId":"work","model":"gemini 5 neon"});
        if options {
            selection["options"] = json!({"thought_level":"high"});
        }
        let context = json!({"version":1,"records":[],"oneOffModelSelection":selection});
        let before = shell.current_sequence();
        for mut request in [
            json!({"type":"thread.create","projectId":"p","threadId":"bad-create","modelSelection":selection}),
            json!({"type":"thread.create","projectId":"p","threadId":"bad-one-off","initialMessage":{
                "messageId":"initial","attachments":[],"text":"run","context":context}}),
            json!({"type":"thread.model-selection.set","threadId":"source","modelSelection":selection}),
            json!({"type":"provider.switch","threadId":"source","modelSelection":selection}),
            json!({"type":"message.dispatch","threadId":"source","messageId":"send",
                "text":"hello","attachments":[],"dispatchMode":{"type":"start_immediately"},"modelSelection":selection}),
            json!({"type":"message.dispatch","threadId":"source","messageId":"msg","text":"run",
                "attachments":[],"dispatchMode":{"type":"queue_after_active"},"context":context}),
            json!({"type":"queued-run.edit","threadId":"source","runId":"queued","text":"edit","context":context}),
        ] {
            request["commandId"] = json!("invalid");
            let result = shell.dispatch_command(&request);
            assert!(
                matches!(&result, Err(GatewayError::BadRequest{reason}) if reason.contains("gemini-4-neon")),
                "{request}: {result:?}"
            );
            assert_eq!(shell.current_sequence(), before);
        }
        assert!(shell.launch_thread(&json!({
            "commandId":"bad-reuse","reuseExistingThread":true,"projectId":"p","threadId":"source",
            "title":"unwanted","modelSelection":selection
        })).is_err());
        assert_eq!(shell.current_sequence(), before);

        selection["model"] = json!("gemini4Neon");
        let tid = format!("chosen-{options}");
        let mut request = create(&tid);
        request["modelSelection"] = selection.clone();
        request["initialMessage"] = json!({
            "messageId":format!("initial-{options}"), "text":"run", "attachments":[],
            "context":{"version":1,"records":[],"oneOffModelSelection":selection}
        });
        shell.dispatch_command(&request)?;
        let projection = shell.thread_projection(&tid)?;
        for model in [
            &projection["thread"]["modelSelection"],
            &projection["runs"][0]["modelSelection"],
            &projection["messages"][0]["context"]["oneOffModelSelection"],
        ] {
            assert_eq!(model["model"], "gemini-4-neon");
            if options {
                assert_eq!(
                    model["options"],
                    json!([{"id":"thought_level","value":"high"}])
                );
            }
        }
    }
    for (id, ty) in [
        ("set", "thread.model-selection.set"),
        ("switch", "provider.switch"),
    ] {
        shell.dispatch_command(&create(id))?;
        shell.dispatch_command(&json!({"type":ty,"threadId":id,"commandId":id,
            "modelSelection":{"instanceId":"work","model":"gemini4Neon"}}))?;
        assert_eq!(
            shell.thread_projection(id)?["thread"]["modelSelection"]["model"],
            "gemini-4-neon"
        );
    }
    Ok(())
}

#[test]
fn implicit_tier_survives_ws_selection_without_an_options_field() -> TestResult {
    let fixture = Fixture::new()?;
    antigravity_catalog(&fixture)?;
    let shell = fixture.open()?;
    let selection = json!({"instanceId":"work","model":"gemini-4-neon-high"});
    let mut request = create("tier");
    request["modelSelection"] = selection.clone();
    request["initialMessage"] = json!({
        "messageId":"first", "text":"run", "attachments":[],
        "context":{"version":1,"records":[],"oneOffModelSelection":selection}
    });
    shell.dispatch_command(&request)?;
    let projection = shell.thread_projection("tier")?;
    for model in [
        &projection["thread"]["modelSelection"],
        &projection["runs"][0]["modelSelection"],
        &projection["messages"][0]["context"]["oneOffModelSelection"],
    ] {
        assert_eq!(model["model"], "gemini-4-neon");
        assert_eq!(
            model["options"],
            json!([{"id":"thought_level","value":"high"}])
        );
    }
    Ok(())
}

#[test]
fn saved_ws_model_remains_usable_after_catalog_refresh() -> TestResult {
    let fixture = Fixture::new()?;
    let shell = fixture.open()?;
    antigravity_catalog(&fixture)?;
    std::fs::write(
        fixture.0.join("caches/work.json"),
        r#"{"models":[{"slug":"retired","isCustom":false}]}"#,
    )?;
    let model = json!({"instanceId":"work","model":"retired"});
    let mut request = create("existing");
    request["modelSelection"] = model.clone();
    shell.dispatch_command(&request)?;
    antigravity_catalog(&fixture)?;
    shell.dispatch_command(
        &json!({"type":"thread.model-selection.set","commandId":"same",
        "threadId":"existing","modelSelection":model}),
    )?;
    for id in ["inherited", "resent"] {
        let mut send = json!({"type":"message.dispatch","threadId":"existing","messageId":id,
            "commandId":id,"text":"hello","attachments":[],"dispatchMode":{"type":"queue_after_active"}});
        if id == "resent" {
            send["modelSelection"] = model.clone();
        }
        shell.dispatch_command(&send)?;
    }
    let projection = shell.thread_projection("existing")?;
    for i in 0..2 {
        assert_eq!(projection["runs"][i]["modelSelection"]["model"], "retired");
    }
    let mut new_thread = create("new");
    new_thread["modelSelection"] = model;
    assert!(shell.dispatch_command(&new_thread).is_err());
    Ok(())
}

#[test]
fn one_off_model_cannot_change_provider_instance_before_commit() -> TestResult {
    let fixture = Fixture::new()?;
    SettingsStore::open(&fixture.0).apply_patch(&json!({"providerInstances":{
        "team":{"driver":"codex","enabled":true}
    }}))?;
    let shell = fixture.open()?;
    let team = json!({"instanceId":"team","model":"gpt-5.4"});
    let local = json!({"instanceId":"codex","model":"gpt-5.4"});
    let context = |model: &Value| json!({"version":1,"records":[],"oneOffModelSelection":model});
    let initial = |model: &Value| json!({"messageId":"initial","text":"start","attachments":[],"context":context(model)});
    shell.dispatch_command(&create("source"))?;
    shell.dispatch_command(&json!({"type":"message.dispatch","threadId":"source",
        "commandId":"active","messageId":"active","text":"run","attachments":[],
        "dispatchMode":{"type":"start_immediately"}}))?;
    shell.dispatch_command(&create("empty"))?;
    let mut send = json!({
        "type":"message.dispatch","commandId":"queue","messageId":"queued","threadId":"source",
        "text":"queue","attachments":[],"dispatchMode":{"type":"queue_after_active"},
        "modelSelection":team,"context":context(&team)
    });
    shell.dispatch_command(&send)?;
    assert_eq!(
        shell.thread_projection("source")?["runs"][1]["status"],
        "queued"
    );
    let mut edit = json!({"type":"queued-run.edit","threadId":"source","commandId":"edit",
        "runId":"run:queue","text":"edited","context":context(&local)});
    let mut new_thread = create("new");
    new_thread["initialMessage"] = initial(&team);
    new_thread["providerInstanceId"] = json!("team");
    new_thread["initialMessage"]["modelSelection"] = team.clone();
    let mut reuse = json!({"commandId":"reuse","projectId":"p","threadId":"empty",
        "title":"changed","reuseExistingThread":true,"initialMessage":initial(&team),
        "providerInstanceId":"team"});
    let before = shell.current_sequence();
    let refused = |result: Result<Value, GatewayError>| {
        assert!(
            matches!(&result, Err(GatewayError::BadRequest { reason })
            if reason.contains("oneOffModelSelection") && reason.contains("modelSelection")),
            "{result:?}"
        );
        assert_eq!(shell.current_sequence(), before);
    };
    refused(shell.dispatch_command(&new_thread));
    refused(shell.dispatch_command(&edit));
    refused(shell.launch_thread(&reuse));
    assert_eq!(
        shell.thread_projection("empty")?["thread"]["title"],
        "Source"
    );
    send["commandId"] = json!("different");
    send["messageId"] = json!("different");
    send["context"] = context(&local);
    refused(shell.dispatch_command(&send));
    send.as_object_mut()
        .ok_or("message")?
        .remove("modelSelection");
    send["providerInstanceId"] = json!("team");
    send["context"] = context(&team);
    refused(shell.dispatch_command(&send));

    edit["context"] = context(&team);
    shell.dispatch_command(&edit)?;
    send["context"] = context(&local);
    shell.dispatch_command(&send)?;
    new_thread["initialMessage"] = initial(&local);
    shell.dispatch_command(&new_thread)?;
    reuse["initialMessage"]["messageId"] = json!("reuse-msg");
    reuse["initialMessage"]["modelSelection"] = team;
    shell.launch_thread(&reuse)?;
    assert_eq!(
        shell.thread_projection("empty")?["runs"][0]["providerInstanceId"],
        "team"
    );
    Ok(())
}

#[test]
fn queued_one_off_rechecks_the_persisted_run_before_start_or_retry() -> TestResult {
    let fixture = Fixture::new()?;
    let shell = fixture.open()?;
    shell.dispatch_command(&create("source"))?;
    shell.dispatch_command(&json!({"type":"message.dispatch","threadId":"source",
        "commandId":"active","messageId":"active","text":"run","attachments":[],
        "dispatchMode":{"type":"start_immediately"}}))?;
    shell.dispatch_command(&json!({"type":"message.dispatch","threadId":"source",
        "commandId":"queue","messageId":"pending","text":"queued","attachments":[],
        "dispatchMode":{"type":"queue_after_active"}}))?;
    // A row persisted by an older server can predate instance validation.
    shell.sqlite.submit_write(|tx| {
        let changed = tx.execute(
            "UPDATE orchestration_v2_projection_messages
            SET payload_json=json_set(payload_json,'$.context',json_object('oneOffModelSelection',
               json_object('instanceId','claudeAgent','model','default')))
            WHERE thread_id='source' AND message_id='pending'
              AND run_id IN (SELECT run_id FROM orchestration_v2_projection_runs
                             WHERE thread_id='source' AND status='queued')",
            [],
        )?;
        assert_eq!(changed, 1);
        Ok(())
    })?;
    let before = shell.current_sequence();
    for ty in [
        "queued-run.start",
        "queue.resume",
        "prepared-run.release",
        "prepared-run.retry",
    ] {
        let result = shell.dispatch_command(&json!({"type":ty,"threadId":"source",
            "commandId":ty,"runId":"run:queue"}));
        assert!(
            matches!(&result, Err(GatewayError::BadRequest{reason})
            if reason.contains("oneOffModelSelection")),
            "{ty} {result:?}"
        );
        assert_eq!(shell.current_sequence(), before);
    }
    Ok(())
}
