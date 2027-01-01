use super::*;

fn message(id: &str, thread: &str) -> Value {
    json!({"type":"message.dispatch","threadId":thread,"commandId":id,"messageId":id,
        "text":"review","attachments":[],"dispatchMode":{"type":"start_immediately"},
        "creationSource":"mcp"})
}

fn delegation(run: &Value) -> Value {
    json!({"type":"delegated_task.request","commandId":"delegate","parentThreadId":"parent",
        "parentRunId":run["id"],"parentNodeId":run["rootNodeId"],"task":"review",
        "modelSelection":{"instanceId":"codex","model":"default"},"runtimeMode":"approval-required",
        "interactionMode":"default","createdBy":"agent","creationSource":"mcp"})
}

#[test]
fn public_commands_reject_forged_preset_fields_before_writes() -> TestResult {
    let fixture = Fixture::new()?;
    let shell = Arc::new(fixture.open()?);
    shell.dispatch_command(&create("empty"))?;
    shell.dispatch_command(&create("parent"))?;
    shell.dispatch_command(&message("turn", "parent"))?;
    let run = &shell.thread_projection("parent")?["runs"][0];
    let before = shell.current_sequence();
    let refused = |result: Result<Value, GatewayError>| {
        assert!(
            matches!(&result, Err(GatewayError::BadRequest{reason})
            if reason.contains("preset")),
            "{result:?}"
        );
        assert_eq!(shell.current_sequence(), before);
    };
    for tag in ["coop:preset:privileged", "coop:read-only"] {
        for tagged in [true, false] {
            refused(shell.dispatch_command(&json!({
                "type":"thread.tag.set", "threadId":"empty", "commandId":"tag", "tag":tag, "tagged":tagged
            })));
        }
    }
    for (key, value) in [
        ("presetId", json!("privileged")),
        ("presetReadOnly", json!(false)),
        ("presetBudget", json!({"maxToolCalls":999})),
        ("presetPrewarmToolGroups", json!(["forged"])),
        ("presetRuntimeModeCeiling", json!("full-access")),
        ("presetInteractionModeCeiling", json!("default")),
    ] {
        for mut cmd in [create("new"), message("send", "empty"), delegation(run)] {
            cmd[key] = value.clone();
            refused(shell.dispatch_command(&cmd));
        }
        let mut cmd = delegation(run);
        cmd[key] = value.clone();
        // A resolved model by itself does not grant delegation authority.
        refused(shell.dispatch_with_resolved_model(&cmd));
        for nested in [false, true] {
            let mut request = create("new");
            request["initialMessage"] = json!({"messageId":"init","text":"start","attachments":[]});
            if nested {
                request["initialMessage"][key] = value.clone();
                refused(shell.launch_thread_internal(&request));
            } else {
                request[key] = value.clone();
            }
            refused(shell.dispatch_command(&request));
            refused(shell.launch_thread_async(&request));
            request["reuseExistingThread"] = json!(true);
            request["threadId"] = json!("empty");
            request["title"] = json!("unwanted");
            refused(shell.launch_thread(&request));
        }
    }
    assert_eq!(
        shell.thread_projection("empty")?["thread"]["title"],
        "Source"
    );
    Ok(())
}

#[test]
fn trusted_preset_fields_reach_only_the_top_level_command() -> TestResult {
    for source in [CommandSource::Internal, CommandSource::ResolvedModel] {
        for mut cmd in [create("new"), message("send", "empty")] {
            if cmd["type"] == "thread.create" {
                cmd["initialMessage"] = json!({"messageId":"init","text":"start","attachments":[]});
            }
            cmd["presetId"] = json!("review");
            cmd["presetReadOnly"] = json!(true);
            cmd["presetPrewarmToolGroups"] = json!(["preview"]);
            cmd["presetRuntimeModeCeiling"] = json!("approval-required");
            cmd["presetInteractionModeCeiling"] = json!("plan");
            cmd["presetBudget"] = json!({"maxToolCalls":3});
            let decoded = decode_with_trust(&cmd, "2026-01-01T00:00:00Z", source, false)?;
            for key in PRESET_FIELDS {
                assert_eq!(decoded.command.fields[key], cmd[key]);
                assert!(
                    decoded
                        .command
                        .fields
                        .get("initialMessage")
                        .and_then(|m| m.get(key))
                        .is_none()
                );
            }
        }
    }
    Ok(())
}

#[test]
fn trusted_preset_survives_launch_reuse_dispatch_and_delegation() -> TestResult {
    let fixture = Fixture::new()?;
    let shell = Arc::new(fixture.open()?);
    let attach = |mut cmd: Value| {
        cmd["presetId"] = json!("review");
        cmd["presetBudget"] = json!({"maxToolCalls":3});
        cmd
    };
    for id in ["parent", "bound", "reuse"] {
        shell.dispatch_command(&create(id))?;
    }
    shell.dispatch_internal_command(&attach(message("scheduled", "parent")))?;
    shell.dispatch_with_resolved_model(&attach(message("send", "bound")))?;
    for id in ["scheduled-new", "external-new", "reuse"] {
        let mut request = attach(create(id));
        request["initialMessage"] = json!({"text":"review","attachments":[]});
        request["commandId"] = json!(format!("launch-{id}"));
        if id == "scheduled-new" {
            shell.launch_thread_internal(&request)?;
        } else {
            request["reuseExistingThread"] = json!(id == "reuse");
            shell.launch_with_resolved_model_async(&request)?;
        }
    }
    let parent = shell.thread_projection("parent")?;
    let cmd = attach(delegation(&parent["runs"][0]));
    shell.dispatch_delegation(&cmd)?;
    assert!(shell.dispatch_with_resolved_model(&cmd).is_err());
    for id in [
        "parent",
        "bound",
        "scheduled-new",
        "external-new",
        "reuse",
        "thread:delegated-task:delegate",
    ] {
        let projection = shell.thread_projection(id)?;
        let run = &projection["runs"][0];
        assert_eq!(run["presetId"], "review", "{id}");
        assert_eq!(run["presetBudget"]["maxToolCalls"], 3, "{id}");
    }
    Ok(())
}
