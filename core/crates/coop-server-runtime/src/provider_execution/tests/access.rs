//! Verify admission from SQLite through the effective model and MCP discovery.
use super::*;
use crate::provider_registry::BUILT_IN_USAGE_DRIVER_KINDS;
use coop_mcp::{McpExtensionGroup, McpServerRouter, McpSessionRegistry};

#[test]
fn one_off_models_cannot_supply_cli_flags() -> TestResult {
    let (dir, sink) = fixture()?;
    let service = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    let mut commit = dispatch(&sink, "flags", "codex")?;
    for model in ["--permission-mode", " --force", "normal\n--force"] {
        let run = commit
            .events
            .iter_mut()
            .find(|r| r.event.event_type == "run.created")
            .ok_or("missing run")?;
        run.event.payload["oneOffModelSelection"] = json!({"instanceId":"codex","model":model});
        let err = service
            .submit(&commit, &dir.0)
            .err()
            .ok_or("accepted unsafe model")?;
        assert!(err.to_string().contains("invalid model"));
        assert!(service.jobs.lock().is_empty());
    }
    Ok(())
}

#[test]
fn persisted_read_only_preset_rejects_tag_removal_or_a_changed_mode() -> TestResult {
    let (_dir, sink) = fixture()?;
    let commit = dispatch(&sink, "guard", "codex")?;
    let run = commit
        .events
        .iter()
        .find(|r| r.event.event_type == "run.created")
        .and_then(|r| r.event.payload["id"].as_str())
        .ok_or("missing run")?;
    let changed = sink.kernel().submit_write(|db| {
        Ok(db.execute(
            "UPDATE orchestration_v2_projection_runs SET
             payload_json=json_set(payload_json,'$.presetReadOnly',json('true'))
             WHERE thread_id='guard'",
            [],
        )?)
    })?;
    assert_eq!(changed, 1);
    for (mode, interaction, tag, allow) in [
        ("approval-required", "plan", Some("read-only"), true),
        ("approval-required", "plan", Some("coop:read-only"), true),
        ("approval-required", "plan", None, false),
        (
            "approval-required",
            "default",
            Some("coop:read-only"),
            false,
        ),
        ("full-access", "plan", Some("read-only"), false),
        ("full-access", "default", None, false),
    ] {
        let changed = sink.kernel().submit_write(move |db| {
            Ok(db.execute(
                "UPDATE orchestration_v2_projection_threads SET runtime_mode=?1, interaction_mode=?2,
                 payload_json=json_set(payload_json,'$.runtimeMode',?1,'$.interactionMode',?2,'$.tags',json(?3))
                 WHERE thread_id='guard'",
                (mode, interaction, json!(tag.into_iter().collect::<Vec<_>>()).to_string()),
            )?)
        })?;
        assert_eq!(changed, 1);
        let access = tools::TurnAccess::load(&sink, "guard", run, "codex");
        if allow {
            let granted = access?;
            assert!(granted.read_only && granted.tagged_read_only);
        } else {
            assert!(access.is_err(), "{mode} {interaction} {tag:?}");
        }
    }
    Ok(())
}

#[test]
fn queued_preset_cannot_gain_later_runtime_or_interaction_privileges() -> TestResult {
    let (_dir, sink) = fixture()?;
    let commit = dispatch(&sink, "queued-preset", "codex")?;
    let run = commit
        .events
        .iter()
        .find(|r| r.event.event_type == "run.created")
        .and_then(|r| r.event.payload["id"].as_str())
        .ok_or("missing run")?;
    for (mode, interaction, limit, plan, expected) in [
        (
            "full-access",
            "default",
            json!("approval-required"),
            json!("plan"),
            Some(("approval-required", "plan")),
        ),
        (
            "auto",
            "default",
            json!("auto-accept-edits"),
            json!("default"),
            Some(("auto-accept-edits", "default")),
        ),
        (
            "approval-required",
            "plan",
            json!("auto"),
            json!("default"),
            Some(("approval-required", "plan")),
        ),
        ("full-access", "default", json!(null), json!("plan"), None),
        (
            "full-access",
            "default",
            json!("invalid"),
            json!("default"),
            None,
        ),
        ("full-access", "default", json!("auto"), json!(null), None),
        (
            "full-access",
            "default",
            json!("auto"),
            json!("invalid"),
            None,
        ),
    ] {
        sink.kernel().submit_write(move |db| {
            db.execute("UPDATE orchestration_v2_projection_threads SET runtime_mode=?1, interaction_mode=?2
                        WHERE thread_id='queued-preset'", (mode, interaction))?;
            db.execute("UPDATE orchestration_v2_projection_runs SET payload_json=json_set(payload_json,
                        '$.presetRuntimeModeCeiling',json(?1),'$.presetInteractionModeCeiling',json(?2))
                        WHERE thread_id='queued-preset'", (limit.to_string(), plan.to_string()))?;
            Ok(())
        })?;
        let access = tools::TurnAccess::load(&sink, "queued-preset", run, "codex");
        if let Some((mode, interaction)) = expected {
            let access = access?;
            assert_eq!(access.mode.as_str(), mode);
            assert_eq!(access.interaction.as_str(), interaction);
            assert_eq!(access.read_only, interaction == "plan");
        } else {
            assert!(access.is_err());
        }
    }
    Ok(())
}

#[tokio::test]
async fn read_only_and_preset_discovery_follow_the_persisted_thread_for_all_drivers() -> TestResult
{
    let (dir, sink) = fixture()?;
    let router = Arc::new(McpServerRouter::new(McpSessionRegistry::new(
        "test",
        "http://127.0.0.1/mcp",
    )));
    router.enable_tool_discovery();
    for name in [
        "task_plan",
        "preview_open",
        "html_preview",
        "device_open",
        "delegate_task",
        "coop_smart_exec",
    ] {
        router.register_tool(Arc::new(PlanTool(sink.kernel().clone(), name)));
    }
    let service = ProviderExecution::new(sink.clone(), PathBuf::new())?.with_mcp(&router);
    service.refresh_programs(
        BUILT_IN_USAGE_DRIVER_KINDS
            .into_iter()
            .map(|driver| {
                (
                    format!("isolated-{driver}"),
                    programs::Program {
                        driver,
                        path: dir.0.join("unused"),
                        args: vec![],
                        environment: vec![],
                        auth_method: None,
                    },
                )
            })
            .collect(),
    );
    for driver in BUILT_IN_USAGE_DRIVER_KINDS {
        let instance = format!("isolated-{driver}");
        for (label, interaction, tag, preset) in [
            ("ordinary", "default", None, false),
            ("preset", "default", None, true),
            ("plan", "plan", None, true),
            ("tag", "default", Some("read-only"), true),
            ("both", "plan", Some("coop:read-only"), true),
        ] {
            let tid = format!("{driver}-{label}");
            let mut commit = dispatch(&sink, &tid, &instance)?;
            let run = commit
                .events
                .iter_mut()
                .find(|r| r.event.event_type == "run.created")
                .ok_or("missing run")?;
            run.event.payload["oneOffModelSelection"] =
                json!({"instanceId":instance,"model":"alternate"});
            if preset {
                run.event.payload["presetPrewarmToolGroups"] = json!(["preview", "devices"]);
            }
            let thread = tid.clone();
            let count = sink.kernel().submit_write(move |db| {
                Ok(db.execute(
                    "UPDATE orchestration_v2_projection_threads SET interaction_mode=?2,
                       payload_json=json_set(payload_json,'$.interactionMode',?2,'$.tags',json(?3))
                     WHERE thread_id=?1 AND runtime_mode='approval-required'",
                    (
                        thread,
                        interaction,
                        json!(tag.into_iter().collect::<Vec<_>>()).to_string(),
                    ),
                )?)
            })?;
            assert_eq!(count, 1);
            service.submit(&commit, &dir.0)?;
            let job = service
                .jobs
                .lock()
                .values()
                .find(|job| job.thread == tid)
                .cloned()
                .ok_or("missing job")?;
            assert_eq!(job.driver, driver);
            assert_eq!(job.effective_selection()["model"], "alternate");
            let readonly = interaction == "plan" || tag.is_some();
            assert_eq!(job.access.read_only, readonly, "{tid}");
            assert_eq!(job.access.tagged_read_only, tag.is_some(), "{tid}");
            let tools = tools::TurnTools::open(&job).await?.ok_or("no tools")?;
            let scope = &tools.session.scope;
            assert_eq!(scope.is_read_only_leaf(), readonly, "{tid}");
            let groups = &scope.thread.as_ref().ok_or("no scope")?.prewarmed_groups;
            let includes = |name: &str| tools.definitions().iter().any(|item| item["name"] == name);
            let warm = preset && !readonly;
            assert_eq!(groups.contains(&McpExtensionGroup::Devices), warm);
            assert_eq!(includes("preview_open"), warm);
            assert_eq!(includes("html_preview"), warm);
            // A preset does not itself grant access to devices.
            assert!(!includes("device_open"));
            assert!(includes("task_plan"));
            assert!(!includes("coop_smart_exec"));
            assert_eq!(includes("delegate_task"), !readonly);
            if readonly {
                assert!(groups.is_empty());
                assert!(scope.authorize_tool_call("delegate_task").is_err());
                assert!(scope.authorize_tool_call("coop_tool_call").is_err());
                let denied = tools
                    .invoke(&json!({"tool":"delegate_task","arguments":{"task":"write"}}))
                    .await;
                assert_eq!(denied["success"], false);
            }
        }
    }
    assert_eq!(router.sessions().record_count(), 0);
    Ok(())
}
