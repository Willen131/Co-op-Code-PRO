use super::*;
use crate::{EffectExecutionContext, provider_execution::events::Turn};
use crate::{
    EventSink,
    provider_execution::{
        programs::Program,
        tests::{TestResult, dispatch, fixture},
    },
};
use coop_contracts::OrchestrationCommand;
use coop_orchestrator::{ClaimPlanOptions, CommandEnvelope};
use serde_json::json;

#[test]
fn claude_skill_and_system_prompt_stay_out_of_the_persisted_message() -> TestResult {
    let (dir, sink) = fixture()?;
    let profile = dir.0.join("one");
    std::fs::create_dir_all(profile.join("skills/audit"))?;
    std::fs::write(profile.join("skills/audit/SKILL.md"), "audit instructions")?;
    let router = Arc::new(coop_mcp::McpServerRouter::new(
        coop_mcp::McpSessionRegistry::new("test", "http://127.0.0.1/mcp"),
    ));
    for (instance, expected) in [("one", "/audit hello"), ("two", "$audit hello")] {
        let program = Program {
            driver: "claudeAgent",
            path: std::env::current_exe()?,
            args: vec![],
            auth_method: None,
            environment: vec![(
                "CLAUDE_CONFIG_DIR".into(),
                dir.0.join(instance).to_string_lossy().into_owned(),
            )],
        };
        let service = ProviderExecution::configured(
            sink.clone(),
            None,
            None,
            Default::default(),
            None,
            [(instance.to_owned(), program)].into(),
        )?
        .with_mcp(&router);
        let send = |kind: &str, fields: Value| -> TestResult<CommitCommandResult> {
            Ok(sink.decide_and_commit(CommandEnvelope {
                command_id: format!("{kind}-{instance}"),
                thread_id: instance.into(),
                command: OrchestrationCommand {
                    command_type: kind.into(),
                    fields: serde_json::from_value(fields)?,
                },
                occurred_at: "2026-12-01T00:00:00Z".into(),
                existing_receipt: None,
                max_runtime_mode_ceiling: None,
                parent_read_only: false,
            })?)
        };
        send(
            "thread.create",
            json!({"projectId":"project", "title":"test",
            "providerInstanceId":instance,"runtimeMode":"approval-required","interactionMode":"default"}),
        )?;
        let commit = send(
            "message.dispatch",
            json!({
                "messageId":format!("message-{instance}"),"text":"$audit hello",
                "modelSelection":{"instanceId":instance,"model":"opus","options":[]},
                "dispatchMode":{"type":"start_immediately"}
            }),
        )?;
        service.submit(&commit, &dir.0)?;
        let job = service
            .jobs
            .lock()
            .values()
            .next()
            .cloned()
            .ok_or("missing job")?;
        let request = crate::provider_execution::claude::request(&job, None)?;
        assert_eq!(request.prompt, expected);
        assert_eq!(job.base_prompt, expected);
        assert_eq!(job.raw_text, "$audit hello");
        let retry = job.for_recovery(format!(
            "previous turn\n\nCurrent user message:\n{}",
            job.base_prompt
        ));
        let recovered = crate::provider_execution::claude::request(&retry, None)?;
        assert_eq!(
            recovered.prompt,
            format!("{expected}\n\n[Recovery context]\nprevious turn")
        );
        assert_eq!(
            request.options["appendSystemPrompt"],
            recovered.options["appendSystemPrompt"]
        );
        let launch = coop_provider_claude::launch_args("claude", &request, &dir.0)?;
        let append = launch
            .args
            .windows(2)
            .find(|pair| pair[0] == "--append-system-prompt")
            .ok_or("missing system instructions")?;
        assert_eq!(append[1].matches("## Co-op Code orchestration").count(), 1);
        assert!(!launch.args.iter().any(|arg| arg.contains("audit hello")));
        let saved: String = sink.kernel().read(|db| {
            Ok(db.query_row(
                "SELECT json_extract(payload_json,'$.text') FROM orchestration_v2_projection_messages
                 WHERE thread_id=?1 AND role='user'",
                [instance],
                |row| row.get(0),
            )?)
        })?;
        assert_eq!(saved, "$audit hello");
    }
    Ok(())
}

fn service(sink: &EventSink) -> TestResult<ProviderExecution> {
    let custom = Program {
        driver: "codex",
        path: PathBuf::new(),
        args: vec![],
        auth_method: None,
        environment: vec![],
    };
    Ok(ProviderExecution::configured(
        sink.clone(),
        Some(PathBuf::new()),
        Some(PathBuf::new()),
        Default::default(),
        None,
        [("custom".to_owned(), custom)].into(),
    )?)
}

#[test]
fn stale_one_off_cannot_cross_drivers_or_instances_with_valid_options() -> TestResult {
    let (dir, sink) = fixture()?;
    let service = service(&sink)?;
    for (instance, id) in [("claudeAgent", "effort"), ("custom", "reasoningEffort")] {
        let options = json!([{"id":id,"value":"high"}]);
        service.validate_delegation(instance, &options)?;
        let mut commit = dispatch(&sink, instance, "codex")?;
        // Replay a pre-validation message at the independent admission boundary.
        let message = commit
            .events
            .iter_mut()
            .find(|row| row.event.event_type == "message.updated")
            .ok_or("missing dispatch message")?;
        message.event.payload["context"] = json!({
            "version":1,"records":[],
            "oneOffModelSelection":{"instanceId":instance,"model":"alternate","options":options}
        });
        let reason = service
            .submit(&commit, &dir.0)
            .err()
            .ok_or("admitted a different instance")?
            .to_string();
        assert!(
            reason.contains("oneOffModelSelection.instanceId"),
            "{reason}"
        );
        assert!(service.jobs.lock().is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn queued_run_fallback_must_match_the_provider_and_preserve_saved_history() -> TestResult {
    for instance in ["codex", "custom"] {
        let (dir, sink) = fixture()?;
        let service = service(&sink)?;
        let send = |kind: &str, fields: Value| -> TestResult<CommitCommandResult> {
            Ok(sink.decide_and_commit(CommandEnvelope {
                command_id: kind.into(),
                thread_id: "queued".into(),
                command: OrchestrationCommand {
                    command_type: kind.into(),
                    fields: serde_json::from_value(fields)?,
                },
                occurred_at: "2026-12-01T00:00:00Z".into(),
                existing_receipt: None,
                max_runtime_mode_ceiling: None,
                parent_read_only: false,
            })?)
        };
        // queue_after_active starts immediately on an idle thread.
        service.submit(&dispatch(&sink, "queued", "codex")?, &dir.0)?;
        let store = service.pool.store();
        let claim = store
            .claim_next(
                "worker",
                ClaimPlanOptions {
                    now_ms: 1_800_000_000_000,
                    ..Default::default()
                },
            )?
            .ok_or("no initial claim")?;
        let active = service
            .jobs
            .lock()
            .remove(&claim.effect_id)
            .ok_or("missing active job")?;
        let ctx = EffectExecutionContext::for_claim(store.clone(), claim, "worker".into());
        let mut turn = Turn::new(&sink, &ctx, &active);
        turn.publish("running", None).await?;
        send(
            "message.dispatch",
            json!({"messageId":"msg","text":"queued request",
            "modelSelection":{"instanceId":"codex","model":"main"},
            "dispatchMode":{"type":"queue_after_active"}}),
        )?;
        let selection = json!({"instanceId":instance,"model":"alternate",
            "options":[{"id":"reasoningEffort","value":"high"}]});
        let saved = selection.to_string();
        let changed = sink.kernel().submit_write(move |db| {
            Ok(db.execute(
                "UPDATE orchestration_v2_projection_runs SET
                 payload_json=json_set(payload_json,'$.oneOffModelSelection',json(?1))
                 WHERE thread_id='queued' AND run_id='run:message.dispatch' AND status='queued'",
                [saved],
            )?)
        })?;
        assert_eq!(changed, 1);
        turn.publish("completed", None).await?;
        store.succeed(&ctx.effect.effect_id, "worker", 1_800_000_000_100)?;
        let released = send("queued-run.start", json!({"runId":"run:message.dispatch"}))?;
        let result = service.submit(&released, &dir.0);
        if instance == "codex" {
            result?;
            let job = service
                .jobs
                .lock()
                .values()
                .next()
                .cloned()
                .ok_or("missing released job")?;
            assert_eq!(job.effective_selection(), &selection);
            assert_eq!(job.run["modelSelection"]["model"], "main");
            assert!(job.resume.is_none());
            sink.kernel().submit_write(|db| {
                db.execute(
                    "UPDATE orchestration_v2_projection_threads SET provider_instance_id='custom'
                    WHERE thread_id='queued'",
                    [],
                )?;
                Ok(())
            })?;
            assert!(
                tools::TurnAccess::load(&sink, "queued", "run:message.dispatch", "codex").is_err()
            );
        } else {
            let reason = result
                .err()
                .ok_or("admitted cross-instance queued job")?
                .to_string();
            assert!(
                reason.contains("oneOffModelSelection.instanceId"),
                "{reason}"
            );
            assert!(service.jobs.lock().is_empty());
        }
        let stored: String = sink.kernel().read(|db| {
            Ok(db.query_row(
                "SELECT json_extract(payload_json,'$.oneOffModelSelection')
             FROM orchestration_v2_projection_runs WHERE thread_id='queued' AND run_id='run:message.dispatch'",
                [],
                |row| row.get(0),
            )?)
        })?;
        assert_eq!(serde_json::from_str::<Value>(&stored)?, selection);
    }
    Ok(())
}
