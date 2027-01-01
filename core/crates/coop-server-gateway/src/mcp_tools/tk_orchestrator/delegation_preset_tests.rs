use super::*;
use coop_server_runtime::{
    READ_ONLY_SUBAGENT_BRIEFING_GUARD, format_readonly_full_access_rejection,
};

fn with_presets() -> TestResult<(Home, Arc<Services>, McpInvocationScope)> {
    let (home, services, scope) = fixture_in(".tmp/matrix")?;
    crate::ws_rpc_settings::SettingsStore::open(&home.0).apply_patch(&json!({
        "agentPresets":[
            {"id":"audit-1","name":"Local Audit","readOnly":true,
             "modelSelection":{"instanceId":"codex","model":"private-model"},
             "instructions":"Private instructions.","skills":["private-skill"],
             "maxContextTokens":64000,"maxTurnsFallback":7,"maxToolCalls":13},
            {"id":"writer","name":"Editor","readOnly":false,"maxToolCalls":4,"preloadToolGroups":["browser"]},
            {"id":"duplicate-1","name":"Same","readOnly":false,"instructions":"Sensitive."},
            {"id":"duplicate-2","name":"Same","readOnly":true,"skills":["sensitive-skill"]}
        ]
    }))?;
    Ok((home, services, scope))
}

fn set_parent(shell: &ShellStore, mode: &'static str, tags: Value) -> TestResult {
    shell.sqlite().submit_write(move |tx| {
        tx.execute(
            "UPDATE orchestration_v2_projection_threads
             SET interaction_mode=?1, payload_json=json_set(payload_json,'$.interactionMode',?1,'$.tags',json(?2))
             WHERE thread_id='parent'",
            (mode,tags.to_string()),
        )?;
        Ok(())
    })?;
    Ok(())
}

fn assert_restricted(child: &Value) -> TestResult {
    let thread = &child["thread"];
    assert_eq!(thread["runtimeMode"], "approval-required");
    assert_eq!(thread["interactionMode"], "plan");
    assert!(thread["worktreePath"].is_null());
    assert_eq!(child["runs"][0]["presetReadOnly"], true);
    assert!(child["runs"][0].get("presetPrewarmToolGroups").is_none());
    let tags = thread["tags"].as_array().ok_or("tags")?;
    assert!(tags.iter().any(|v| v == "coop:read-only"));
    let prompt = required(&child["messages"][0], "text")?;
    assert!(prompt.starts_with(READ_ONLY_SUBAGENT_BRIEFING_GUARD));
    assert_eq!(prompt.matches(READ_ONLY_SUBAGENT_BRIEFING_GUARD).count(), 1);
    Ok(())
}

#[tokio::test]
async fn canonical_preset_controls_prompt_tags_and_only_its_own_budget() -> TestResult {
    let (_home, services, scope) = with_presets()?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    let inherited = json!([
        "coop:preset:parent",
        "coop:max-tokens:512",
        "coop:relay-index:3",
        "keep"
    ]);
    set_parent(shell, "default", inherited.clone())?;
    let args = json!({"task":"Review modules","presetId":"Local Audit","runtimeMode":"inherit",
        "interactionMode":"inherit","skills":["private-skill","another"],"clientRequestId":"review"});
    let reply = execute(&services, &scope, "delegate_task", &args).await?;
    let replay = execute(&services, &scope, "delegate_task", &args).await?;
    assert_eq!(reply["taskId"], replay["taskId"]);
    let child = shell.thread_projection(required(&reply, "childThreadId")?)?;
    assert_restricted(&child)?;
    assert_eq!(child["thread"]["title"], "Review modules");
    assert_eq!(
        child["thread"]["tags"],
        json!(["keep", "coop:preset:audit-1", "coop:read-only"])
    );
    let run = &child["runs"][0];
    assert_eq!(run["presetId"], "audit-1");
    assert_eq!(run["modelSelection"]["model"], "private-model");
    assert_eq!(
        run["presetBudget"],
        json!({"maxContextTokens":64000,"maxTurnsFallback":7,"maxToolCalls":13})
    );
    let prompt = required(&child["messages"][0], "text")?;
    assert!(prompt.contains("[Skills: private-skill, another]"));
    assert!(prompt.ends_with("Private instructions.\n\nReview modules"));
    let parent = shell.thread_projection("parent")?;
    assert_eq!(parent["thread"]["tags"], inherited);
    assert_eq!(parent["subagents"][0]["approvalDelegation"], "user");
    assert_eq!(parent["subagents"][0]["prompt"], prompt);
    let sibling = execute(
        &services,
        &scope,
        "delegate_task",
        &json!({"task":"Independent"}),
    )
    .await?;
    let sibling = shell.thread_projection(required(&sibling, "childThreadId")?)?;
    assert_eq!(sibling["thread"]["tags"], json!(["keep"]));
    assert_eq!(sibling["messages"][0]["text"], "Independent");
    for key in ["presetId", "presetReadOnly", "presetBudget"] {
        assert!(sibling["runs"][0].get(key).is_none());
    }
    Ok(())
}

#[tokio::test]
async fn conflicts_and_ambiguous_names_are_rejected_without_writes_or_private_details() -> TestResult
{
    let (home, services, scope) = with_presets()?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    let before = shell.current_sequence();
    for (key, value) in [
        ("runtimeMode", "full-access"),
        ("runtimeMode", "auto"),
        ("interactionMode", "default"),
        ("approvalDelegation", "parent"),
        ("isolation", "worktree"),
        ("presetId", "Same"),
        ("presetId", "not-found"),
    ] {
        let mut args = json!({"task":"Review","presetId":"Local Audit"});
        args[key] = json!(value);
        let Err(McpError::InvalidRequest { reason }) =
            execute(&services, &scope, "delegate_task", &args).await
        else {
            return Err(format!("Expected invalid delegation for {key}={value}").into());
        };
        if value == "full-access" {
            assert_eq!(
                reason,
                format_readonly_full_access_rejection(Some("audit-1"))
            );
        } else if key != "presetId" {
            assert!(reason.contains(key), "{reason}");
        }
        for secret in [
            "private-model",
            "Private instructions.",
            "private-skill",
            "Sensitive.",
            "sensitive-skill",
        ] {
            assert!(!reason.contains(secret), "{reason}");
        }
        assert_eq!(shell.current_sequence(), before);
    }
    assert!(!home.0.join("worktrees").exists());
    assert_eq!(shell.thread_projection("parent")?["subagents"], json!([]));
    Ok(())
}

#[tokio::test]
async fn read_only_parent_constrains_a_writable_preset_and_plain_delegation() -> TestResult {
    let (_home, services, scope) = with_presets()?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    set_parent(
        shell,
        "default",
        json!(["coop:read-only", "coop:preset:old"]),
    )?;
    let before = shell.current_sequence();
    let args = json!({"task":"Attempt","runtimeMode":"full-access","presetId":"Editor"});
    assert!(
        execute(&services, &scope, "delegate_task", &args)
            .await
            .is_err()
    );
    assert_eq!(shell.current_sequence(), before);
    for args in [
        json!({"task":"Review","presetId":"Editor"}),
        json!({"task":"Research"}),
    ] {
        let result = execute(&services, &scope, "delegate_task", &args).await?;
        let child = shell.thread_projection(required(&result, "childThreadId")?)?;
        assert_restricted(&child)?;
        let tags = child["thread"]["tags"].as_array().ok_or("tags")?;
        assert!(!tags.iter().any(|tag| tag == "coop:preset:old"));
        if args.get("presetId").is_some() {
            assert_eq!(child["runs"][0]["presetId"], "writer");
            assert_eq!(child["runs"][0]["presetBudget"]["maxToolCalls"], 4);
        } else {
            assert!(child["runs"][0].get("presetId").is_none());
        }
    }
    Ok(())
}

#[tokio::test]
async fn plan_delegation_always_uses_user_approval() -> TestResult {
    let (_home, services, scope) = with_presets()?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    for mode in ["default", "plan"] {
        set_parent(shell, mode, json!([]))?;
        let args = json!({"task":"Plan","approvalDelegation":"parent",
                          "interactionMode":if mode=="plan" {"inherit"} else {"plan"}});
        let reply = execute(&services, &scope, "delegate_task", &args).await?;
        let child = shell.thread_projection(required(&reply, "childThreadId")?)?;
        assert_eq!(child["thread"]["interactionMode"], "plan");
        let parent = shell.thread_projection("parent")?;
        let tasks = parent["subagents"].as_array().ok_or("tasks")?;
        assert_eq!(tasks.len(), if mode == "plan" { 2 } else { 1 });
        for task in tasks {
            assert_eq!(task["approvalDelegation"], "user");
        }
    }
    let writable = json!({"task":"Escalate","interactionMode":"default"});
    assert!(
        execute(&services, &scope, "delegate_task", &writable)
            .await
            .is_err()
    );
    Ok(())
}
