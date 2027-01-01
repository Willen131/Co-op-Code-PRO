use super::tests::{TestResult, dispatch, fixture};
use super::*;
use coop_contracts::OrchestrationCommand;
use coop_orchestrator::{ClaimPlanOptions, CommandEnvelope};
use serde_json::json;

mod live_events;
mod request_delivery;

fn cmd(id: &str, tid: &str, ty: &str, fields: Value) -> TestResult<CommandEnvelope> {
    Ok(CommandEnvelope {
        command_id: id.into(),
        thread_id: tid.into(),
        command: OrchestrationCommand {
            command_type: ty.into(),
            fields: serde_json::from_value(fields)?,
        },
        occurred_at: "2026-12-01T01:02:04.000Z".into(),
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    })
}

fn claim(service: &ProviderExecution) -> TestResult<(Arc<Job>, EffectExecutionContext)> {
    let store = service.pool.store();
    let row = store
        .claim_next(
            "worker",
            ClaimPlanOptions {
                now_ms: 1_900_000_000_000,
                ..Default::default()
            },
        )?
        .ok_or("no claim")?;
    let job = service
        .jobs
        .lock()
        .get(&row.effect_id)
        .cloned()
        .ok_or("missing job")?;
    Ok((
        job,
        EffectExecutionContext::for_claim(store.clone(), row, "worker".into()),
    ))
}

#[tokio::test]
async fn native_answers_round_trip_and_live_registration_is_released() -> TestResult {
    let (dir, sink) = fixture()?;
    let exec = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    exec.submit(&dispatch(&sink, "t", "codex")?, &dir.0)?;
    let (job, ctx) = claim(&exec)?;
    let mut state = events::Turn::new(&sink, &ctx, &job);
    state.turn_id = Some("native".into());
    state.publish("running", None).await?;
    let mut rx = sink.subscribe_thread("t");
    let ask = async {
        let a = native::questions::ask(&job, &mut state, &json!([{"question":"Pick","id":"q"}]))
            .await?
            .ok_or("cancelled")?;
        assert_eq!(a.fields["q"], "chosen");
        TestResult::Ok(())
    };
    let reply = async {
        loop {
            let e = rx.recv().await?;
            if e.event.event_type == "runtime-request.updated" {
                sink.decide_and_commit(cmd(
                    "answer",
                    "t",
                    "runtime-request.respond",
                    json!({"requestId":e.event.payload["id"],"answers":{"q":"chosen"}}),
                )?)?;
                break;
            }
        }
        TestResult::Ok(())
    };
    tokio::try_join!(ask, reply)?;
    assert_eq!(
        sink.kernel().read(|db| {
            Ok(db.query_row(
        "SELECT count(*) FROM orchestration_v2_projection_provider_sessions WHERE thread_id='t'",
        [],|r|r.get::<_,i64>(0))?)
        })?,
        0
    );
    Ok(())
}

#[tokio::test]
async fn budget_steers_then_interrupts_and_loop_detection_is_independent() -> TestResult {
    for (max, repeat, limit) in [(5, false, 17), (100, true, 3)] {
        let (dir, sink) = fixture()?;
        let exec = ProviderExecution::new(sink.clone(), PathBuf::new())?;
        let mut commit = dispatch(&sink, "b", "codex")?;
        for e in &mut commit.events {
            if e.event.event_type == "run.created" {
                e.event.payload["presetBudget"] = json!({"maxToolCalls":max});
            }
        }
        exec.submit(&commit, &dir.0)?;
        let (job, ctx) = claim(&exec)?;
        let mut state = events::Turn::new(&sink, &ctx, &job);
        state.publish("running", None).await?;
        for n in 1..=limit {
            let item = json!({"id":format!("tool-{n}"),"type":"dynamic_tool","toolName":"read","input":if repeat {0}else{n},"status":"completed"});
            let result = state.evaluate_budget(Some(&item));
            assert_eq!(result.is_err(), n == limit);
            if n == 4 {
                let steer = job.steering.claim()?.ok_or("missing steer")?;
                assert!(steer.prompt.contains("WRAP-UP"));
                job.steering.ack(steer.effect_id, true)?;
            }
        }
        assert!(*job.cancel.borrow());
        let status: String = sink.kernel().read(|db| {
            Ok(db.query_row(
                "SELECT status FROM orchestration_v2_projection_runs WHERE thread_id='b'",
                [],
                |r| r.get(0),
            )?)
        })?;
        assert_eq!(status, "interrupted");
    }
    Ok(())
}

#[tokio::test]
async fn parent_notification_is_idempotent_and_never_contains_the_prompt() -> TestResult {
    for idle in [false,true] {
        verify_parent_wake(idle).await?;
    }
    Ok(())
}

async fn verify_parent_wake(idle: bool) -> TestResult {
    let (dir, sink) = super::tests::review_fixture()?;
    let exec = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    let root = dir.0.to_string_lossy().into_owned();
    sink.kernel().submit_write(move|tx| {
        tx.execute("INSERT INTO projection_projects(project_id,title,workspace_root,scripts_json,created_at,updated_at)
            VALUES('project','p',?1,'[]','now','now')",[root])?;
        Ok(())
    })?;
    let model = json!({"instanceId":"codex","model":"gpt-5.4","options":[]});
    sink.decide_and_commit(cmd(
        "init",
        "p",
        "thread.create",
        json!({
        "projectId":"project","title":"parent","providerInstanceId":"codex",
        "runtimeMode":"full-access","interactionMode":"default","modelSelection":model}),
    )?)?;
    sink.decide_and_commit(cmd(
        "parent",
        "p",
        "message.dispatch",
        json!({
        "messageId":"hello","text":"delegate","attachments":[],"modelSelection":model,
        "dispatchMode":{"type":"start_immediately"}}),
    )?)?;
    let launch=sink.decide_and_commit(cmd("child","p","delegated_task.request",json!({
        "parentRunId":"run:parent","parentNodeId":"node:parent","task":"check","modelSelection":model,
        "runtimeMode":"approval-required","interactionMode":"default","approvalDelegation":"parent"}))?)?;
    if idle {
        sink.kernel().submit_write(|tx| {
            tx.execute("UPDATE orchestration_v2_projection_runs SET status='completed',
                payload_json=json_set(payload_json,'$.status','completed') WHERE thread_id='p'", [])?;
            tx.execute("UPDATE orchestration_v2_effect_outbox SET status='succeeded'
                WHERE thread_id='p' AND effect_type='provider-turn.start'", [])?;
            Ok(())
        })?;
    }
    exec.submit(&launch, &dir.0)?;
    let (job, ctx) = claim(&exec)?;
    let mut state = events::Turn::new(&sink, &ctx, &job);
    state.turn_id = Some("turn".into());
    state.publish("running", None).await?;
    let mut rx = sink.subscribe_thread(&job.thread);
    let ask = async {
        let accepted = native::permission::ask(&job, &mut state, "codex", "pwd").await?;
        assert!(accepted);
        TestResult::Ok(())
    };
    let respond = async {
        let req = loop {
            let e = rx.recv().await?;
            if e.event.event_type == "runtime-request.updated" {
                break e.event.payload.clone();
            }
        };
        let id = req["id"].as_str().ok_or("missing id")?;
        assert_eq!(req["parentReview"]["parentThreadId"], "p");
        parent_wake::notify(&sink, &job, id)?;
        parent_wake::notify(&sink, &job, id)?;
        let (count, text, child): (i64, String, String) = sink.kernel().read(|db| {
            Ok(db.query_row(
                "SELECT count(*),max(search_text),json_extract(payload_json,'$.notification.source.childThreadId')
             FROM orchestration_v2_projection_messages
             WHERE thread_id='p' AND message_id='request-wake:'||?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?)
        })?;
        assert_eq!(child, job.thread);
        assert_eq!(count, 1);
        let admitted = exec.jobs.lock().values().filter(|j| j.thread=="p").count();
        assert_eq!(admitted,usize::from(idle));
        assert!(text.contains("coop_child_approval") && !text.contains("pwd"));
        let response = sink.decide_and_commit(cmd(
            "accept",
            &job.thread,
            "runtime-request.parent-respond",
            json!({"requestId":id,"parentThreadId":"p","action":"approve"}),
        )?)?;
        assert!(
            response
                .events
                .iter()
                .any(|e| e.event.event_type == "runtime-request.updated"
                    && e.event.payload["resolvedBy"] == "parent_agent")
        );
        TestResult::Ok(())
    };
    tokio::try_join!(ask, respond)?;
    Ok(())
}

#[tokio::test]
async fn checkpoint_baseline_precedes_writes_and_terminal_capture_follows_them() -> TestResult {
    let (dir, sink) = fixture()?;
    let root = dir.0.join("git-fixture");
    std::fs::create_dir(&root)?;
    let ok = std::process::Command::new("git")
        .current_dir(&root)
        .args(["init", "--quiet"])
        .status()?;
    assert!(ok.success());
    let exec = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    exec.submit(&dispatch(&sink, "cp", "codex")?, &root)?;
    let (job, ctx) = claim(&exec)?;
    checkpoint::prepare(&sink, &job).await?;
    let mut state = events::Turn::new(&sink, &ctx, &job);
    state.thread_id = Some("native".into());
    state.turn_id = Some("turn".into());
    state.publish("running", None).await?;
    std::fs::write(root.join("new.txt"), "new")?;
    state.publish("completed", None).await?;
    let store = exec.pool.store();
    store.succeed(&ctx.effect.effect_id, "worker", 1_900_000_000_000)?;
    exec.pool.start();
    exec.drain().await?;
    exec.shutdown().await;
    let count: i64 = sink.kernel().read(|db| {
        Ok(db.query_row(
            "SELECT count(*) FROM orchestration_v2_projection_checkpoints
         WHERE thread_id='cp' AND status='ready' AND ordinal_within_scope IN (0,1)",
            [],
            |r| r.get(0),
        )?)
    })?;
    assert_eq!(count, 2);
    let scope = job.scope.get().ok_or("missing scope")?;
    let diff = coop_vcs::VcsEngine::new()
        .diff_checkpoints(
            &root,
            &coop_vcs::checkpoint_ref_for_scope(scope, 0),
            &coop_vcs::checkpoint_ref_for_scope(scope, 1),
        )
        .await?;
    assert!(diff.files.iter().any(|f| f.path == "new.txt"));
    Ok(())
}

#[test]
fn handoff_only_excludes_selected_user_items_and_long_first_message_keeps_tail() -> TestResult {
    let (_dir, sink) = fixture()?;
    sink.kernel().submit_write(|tx|{
        for (ordinal,text) in [(1,"covered".into()),(2,format!("head{}tail","中".repeat(10_000))),(3,"short".into()),(4,"now".into())] {
            let rid=format!("r{ordinal}");
            let mid=format!("m{ordinal}");
            tx.execute("INSERT INTO orchestration_v2_projection_runs
              (thread_id,run_id,provider,provider_thread_id,ordinal,status,requested_at,payload_json)
              VALUES ('t',?1,'codex','pt',?2,'failed','now',?3)",
              (&rid,ordinal,json!({"id":rid,"userMessageId":mid}).to_string()))?;
            tx.execute("INSERT INTO orchestration_v2_projection_messages
              (thread_id,message_id,run_id,role,streaming,created_at,updated_at,payload_json)
              VALUES ('t',?1,?2,'user',0,'now','now',?3)",
              (&mid,&rid,json!({"text":text}).to_string()))?;
        }
        tx.execute("INSERT INTO orchestration_v2_projection_context_handoffs
            VALUES('h','t','r4','pt','delta_since_target_last_seen','ready','now',?1)",
            [json!({"history":{"messages":[{"threadId":"t","kind":"user_message","runId":"r1","itemId":"m1"}]}}).to_string()])?;
        Ok(())
    })?;
    let missed = session::missed_unsent_turns(&sink, "t", "pt", "r4", Some("h"))?;
    assert_eq!(missed.len(), 2);
    assert!(
        missed[0].starts_with("head") && missed[0].ends_with("tail") && missed[0].contains("#2")
    );
    assert_eq!(missed[1], "short");
    assert!(missed.iter().map(String::len).sum::<usize>() <= 16384);
    Ok(())
}

#[tokio::test]
async fn lagged_request_recovers_from_sqlite_and_cancellation_needs_no_broadcast() -> TestResult {
    let (dir, sink) = fixture()?;
    let exec = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    let commit = dispatch(&sink, "lag", "codex")?;
    exec.submit(&commit, &dir.0)?;
    let (job, ctx) = claim(&exec)?;
    let mut state = events::Turn::new(&sink, &ctx, &job);
    state.publish("running", None).await?;
    let node = job.node["id"].as_str().ok_or("missing node")?.to_owned();
    sink.kernel().submit_write(move |tx| {
        tx.execute(
            "INSERT INTO orchestration_v2_projection_runtime_requests
          (thread_id,runtime_request_id,node_id,kind,status,created_at,payload_json)
          VALUES ('lag','test',?1,'permission','pending','now',?2)",
            (
                &node,
                json!({"id":"test","nodeId":node,"status":"pending"}).to_string(),
            ),
        )?;
        Ok(())
    })?;
    let (tx, rx) = tokio::sync::broadcast::channel(1);
    let wait = parent_wake::wait(&sink, &job, "test", rx);
    tokio::pin!(wait);
    tokio::select! {
        biased;
        _ = &mut wait => return Err("request resolved early".into()),
        _ = std::future::ready(()) => {}
    }
    sink.kernel().submit_write(|tx| {
        tx.execute(
            "UPDATE orchestration_v2_projection_runtime_requests
           SET status='resolved',payload_json=json_set(payload_json,'$.status','resolved')
           WHERE runtime_request_id='test'",
            [],
        )?;
        Ok(())
    })?;
    let event = Arc::new(commit.events.first().ok_or("missing event")?.clone());
    tx.send(event.clone())?;
    tx.send(event)?;
    assert_eq!(wait.await?["status"], "resolved");
    job.cancel.send_replace(true);
    let result = parent_wake::wait(&sink, &job, "test", sink.subscribe_thread("lag")).await;
    assert!(matches!(
        result,
        Err(exec_error::ProviderExecError::Interrupted)
    ));
    Ok(())
}

#[test]
fn options_are_named_and_unambiguous() {
    assert!(codex::supported_options(
        &json!([{"id":"cyberAccessProgram","value":"standard"}])
    ));
    let tier = json!({"id":"serviceTier","value":"priority"});
    let effort = json!({"id":"reasoningEffort","value":"max"});
    assert!(codex::supported_options(&json!([tier, effort])));
    assert!(codex::supported_options(&json!([effort, tier])));
    assert!(!codex::supported_options(&json!([tier, tier])));
    assert!(native::supports_options(
        "antigravity",
        &json!([{"id":"thought_level","value":"high"}])
    ));
}

#[test]
fn admission_reports_the_failed_check_without_exposing_option_values() -> TestResult {
    let (dir, sink) = fixture()?;
    let exec = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    let original = dispatch(&sink, "diagnostics", "codex")?;
    for (event, path, replacement, reason) in [
        ("run.created", "/modelSelection/model", json!(" "), "missing model"),
        ("run.created", "/modelSelection/instanceId", json!("other"), "instanceId"),
        ("run.created", "/modelSelection/options", json!([
            {"id":"cyberAccessProgram","value":{"token":"private-value"}}
        ]), "cyberAccessProgram"),
        ("run.created", "/modelSelection/options", json!([
            {"id":"unknownOption","value":"private-value"}
        ]), "unknownOption"),
        ("run-attempt.created", "/providerThreadId", json!("wrong"), "attempt providerThreadId"),
        ("node.updated", "/id", json!("wrong"), "rootNodeId"),
        ("message.updated", "/role", json!("assistant"), "user message"),
        ("message.updated", "/attachments", json!([{"type":"image"}]), "resolved attachments"),
    ] {
        let mut commit = original.clone();
        let payload = &mut commit.events.iter_mut()
            .find(|row| row.event.event_type == event)
            .ok_or("missing dispatch event")?.event.payload;
        *payload.pointer_mut(path).ok_or("missing dispatch field")? = replacement;
        let err = exec.submit(&commit, &dir.0).err().ok_or("accepted invalid dispatch")?.to_string();
        assert!(err.contains(reason), "{err}");
        assert!(!err.contains("private-value"));
    }
    for (path, reason) in [
        (PathBuf::from("relative"), "not absolute"),
        (dir.0.join("missing"), "not a directory"),
    ] {
        let err = exec.submit(&original, &path).err().ok_or("accepted invalid workspace")?.to_string();
        assert!(err.contains(reason), "{err}");
    }
    assert!(exec.jobs.lock().is_empty());
    exec.submit(&original, &dir.0)?;
    let (_job, _ctx) = claim(&exec)?;
    let err = exec.submit(&original, &dir.0).err().ok_or("accepted claimed effect")?.to_string();
    assert!(err.contains("no longer pending"), "{err}");
    Ok(())
}

fn disabled_providers() -> Value {
    let mut settings = json!({"providerInstances":{}});
    for driver in crate::built_in_provider_drivers() {
        settings["providerInstances"][driver.metadata().driver_kind] = json!({"enabled":false});
    }
    settings
}

#[test]
fn builtins_follow_install_disable_and_reenable_before_execution() -> TestResult {
    let (dir, sink) = fixture()?;
    let exec = ProviderExecution::configured(
        sink.clone(), None, None, Default::default(), None, Default::default(),
    )?;
    let handler = Handler {
        programs: exec.programs.clone(), meta: exec.meta.clone(),
        cleanup_hook: exec.cleanup_hook.clone(), codex_home: None, claude: None,
        tasks: Default::default(), rollbacks: exec.rollbacks.clone(),
        jobs: exec.jobs.clone(), sink, executable: None,
    };
    let bin = std::env::current_exe()?;
    let mut settings = disabled_providers();
    for driver in ["codex", "claudeAgent"] {
        assert!(!exec.supports_delegation(driver, &Value::Null));
        settings["providerInstances"][driver] = json!({"driver":driver,"enabled":true,"config":{"binaryPath":bin}});
        exec.refresh_from_settings(&settings, None, Some(&dir.0));
        assert_eq!(exec.validate_delegation(driver, &Value::Null)?, driver);
        let (program, _) = handler.program_snapshot(driver, driver)?;
        assert_eq!(program.ok_or("missing installed program")?.path, bin);
        settings["providerInstances"][driver]["enabled"] = json!(false);
        exec.refresh_from_settings(&settings, None, Some(&dir.0));
        assert!(!exec.supports_delegation(driver, &Value::Null));
        assert!(handler.program_snapshot(driver, driver).is_err());
        settings["providerInstances"][driver]["enabled"] = json!(true);
        exec.refresh_from_settings(&settings, None, Some(&dir.0));
        assert!(exec.supports_delegation(driver, &Value::Null));
    }
    assert!(exec.has_codex());
    let managed = (dir.0.join("managed"), dir.0.join("managed-profile"));
    exec.refresh_with_managed_codex(&settings, None, Some(&dir.0), Some(managed.clone()));
    let (program, profile) = handler.program_snapshot("codex", "codex")?;
    assert_eq!(program.ok_or("missing managed binary")?.path, managed.0);
    assert_eq!(profile.and_then(|m| m.home_path), Some(managed.1));
    exec.refresh_from_settings(&settings, None, Some(&dir.0));
    let (program, profile) = handler.program_snapshot("codex", "codex")?;
    assert_eq!(program.ok_or("missing local binary")?.path, bin);
    assert!(profile.and_then(|m| m.home_path).is_none());
    Ok(())
}

#[test]
fn explicit_binaries_override_only_enabled_builtin_instances() -> TestResult {
    let (dir, sink) = fixture()?;
    let pinned = dir.0.join("host");
    let exec = ProviderExecution::configured(
        sink, Some(pinned.clone()), Some(pinned.clone()), Default::default(), None, Default::default(),
    )?;
    let mut settings = disabled_providers();
    let alternate = std::env::current_exe()?;
    settings["providerInstances"]["custom"] = json!({"driver":"codex","config":{"binaryPath":alternate}});
    exec.refresh_from_settings(&settings, None, Some(&dir.0));
    assert!(!exec.has_codex());
    assert!(!exec.supports_delegation("claudeAgent", &Value::Null));
    for driver in ["codex", "claudeAgent"] {
        settings["providerInstances"][driver] = json!({"driver":driver,"enabled":true,"config":{"binaryPath":alternate}});
    }
    exec.refresh_with_managed_codex(&settings, None, Some(&dir.0), Some((dir.0.join("managed"), dir.0.join("home"))));
    let active = exec.programs.read();
    assert_eq!(active.get("codex").ok_or("missing codex")?.path, pinned);
    assert_eq!(active.get("claudeAgent").ok_or("missing claude")?.path, pinned);
    assert_eq!(active.get("custom").ok_or("missing custom")?.path, alternate);
    Ok(())
}

#[test]
fn queued_provider_uses_a_consistent_program_and_profile_after_refresh() -> TestResult {
    let (dir, sink) = fixture()?;
    let exec = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    let handler = Handler {
        programs: exec.programs.clone(),
        meta: exec.meta.clone(),
        cleanup_hook: exec.cleanup_hook.clone(),
        codex_home: None,
        claude: None,
        tasks: Default::default(),
        rollbacks: exec.rollbacks.clone(),
        jobs: exec.jobs.clone(),
        sink,
        executable: Some(dir.0.join("codex")),
    };
    let refresh = |driver: &'static str, generation: usize| {
        let path = dir.0.join(generation.to_string());
        let program = programs::Program {
            driver, path: path.clone(), args: Vec::new(), auth_method: None, environment: Vec::new(),
        };
        let meta = programs::ProgramMeta {
            home_path: Some(path),
            ..Default::default()
        };
        exec.refresh_programs_with_meta([("custom".into(), program)].into(), [("custom".into(), meta)].into());
    };
    refresh("codex", 0);
    let driver = exec.validate_delegation("custom", &json!([{"id":"cyberAccessProgram","value":"standard"}]))?;
    std::thread::scope(|scope| -> TestResult {
        let writer = scope.spawn(|| {
            for generation in 1..=512 {
                refresh("codex", generation);
            }
        });
        for _ in 0..512 {
            let (program, meta) = handler.program_snapshot("custom", driver)?;
            assert_eq!(Some(program.ok_or("missing program")?.path), meta.and_then(|m| m.home_path));
        }
        writer.join().map_err(|_| "refresh thread failed")?;
        Ok(())
    })?;
    refresh("claudeAgent", 513);
    assert!(handler.program_snapshot("custom", driver).is_err());
    exec.refresh_programs(Default::default());
    assert!(handler.program_snapshot("custom", driver).is_err());
    assert!(handler.program_snapshot("codex", "codex")?.0.is_some());
    assert!(handler.program_snapshot("claudeAgent", "claudeAgent").is_err());
    Ok(())
}
