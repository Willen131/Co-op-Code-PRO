use super::*;
use coop_contracts::OrchestrationCommand;
use coop_orchestrator::{ClaimPlanOptions, CommandEnvelope, OutboxStatus};
use coop_provider_codex::JsonRpcRouter;
use coop_sqlite::SqliteKernel;
use serde_json::json;

pub(super) type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

#[tokio::test]
async fn codex_reverse_question_waits_for_the_correlated_live_response() -> TestResult {
    let (dir, sink) = fixture()?;
    let service = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    let commit = dispatch(&sink, "question", "codex")?;
    service.submit(&commit, &dir.0)?;
    let store = service.pool.store();
    let row = store
        .claim_next(
            "worker",
            ClaimPlanOptions {
                now_ms: 1_800_000_000_000,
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
    let ctx = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
    let mut state = events::Turn::new(&sink, &ctx, &job);
    let frames = br#"{"id":1,"result":{}}
{"id":2,"result":{"thread":{"id":"t"}}}
{"id":3,"result":{"turn":{"id":"a"}}}
{"id":77,"method":"item/tool/requestUserInput","params":{"threadId":"t","turnId":"a","questions":[{"id":"q","header":"Pick","question":"Which?","options":[]}]}}
{"method":"turn/completed","params":{"threadId":"t","turn":{"id":"a","status":"completed"}}}
"#;
    let mut sent = Vec::new();
    let mut events = sink.subscribe_thread("question");
    let rpc = JsonRpcRouter::default();
    let session = async {
        codex::session(&rpc, &job, &mut state, &mut sent, &frames[..]).await?;
        TestResult::Ok(())
    };
    let respond = async {
        let req = loop {
            let event = events.recv().await?;
            if event.event.event_type == "runtime-request.updated" {
                break event.event.payload.clone();
            }
        };
        sink.decide_and_commit(CommandEnvelope {
            command_id: "answer".into(),
            thread_id: "question".into(),
            command: OrchestrationCommand {
                command_type: "runtime-request.respond".into(),
                fields: serde_json::from_value(
                    json!({"requestId":req["id"],"answers":{"q":"one"}}),
                )?,
            },
            occurred_at: "2026-12-01T02:02:03.000Z".into(),
            existing_receipt: None,
            max_runtime_mode_ceiling: None,
            parent_read_only: false,
        })?;
        TestResult::Ok(())
    };
    tokio::try_join!(session, respond)?;
    let reply: Value = serde_json::from_str(
        std::str::from_utf8(&sent)?
            .lines()
            .last()
            .ok_or("missing reply")?,
    )?;
    assert_eq!(reply["id"], 77);
    assert_eq!(reply["result"]["answers"]["q"]["answers"], json!(["one"]));
    assert!(
        store
            .list_rows()?
            .iter()
            .any(|r| r.effect_type == OutboxEffectType::RuntimeRequestRespond
                && r.status == OutboxStatus::Succeeded)
    );
    Ok(())
}

struct PlanTool(Arc<SqliteKernel>, &'static str);
impl coop_mcp::McpToolHandler for PlanTool {
    fn name(&self) -> &str {
        self.1
    }
    fn description(&self) -> &str {
        "Check the caller"
    }
    fn input_schema(&self) -> Value {
        json!({"type":"object"})
    }
    fn call<'a>(
        &'a self,
        ctx: &'a coop_mcp::McpToolContext,
        _: Value,
    ) -> coop_mcp::registry::BoxFuture<'a, Result<Value, coop_mcp::McpError>> {
        Box::pin(async move {
            assert!(ctx.scope.is_read_only_leaf());
            if self.1 != "task_plan" {
                return Ok(json!({"structuredContent":{"name":self.1}}));
            }
            let id = ctx.scope.thread.as_ref().map(|t| &t.thread_id);
            let owner = id.cloned();
            let projected = self.0.submit_write(move |tx| {
                tx.execute("INSERT INTO orchestration_v2_projection_turn_items
                    (turn_item_id,thread_id,run_id,ordinal,type,status,updated_at,payload_json)
                    SELECT 'plan',thread_id,run_id,ordinal+1,'todo_list','completed',updated_at,'{}'
                    FROM orchestration_v2_projection_turn_items WHERE thread_id=?1 AND type='user_message'",
                    [owner])?;
                Ok(())
            });
            assert!(projected.is_ok(), "{projected:?}");
            Ok(json!({"structuredContent":{"caller":id}}))
        })
    }
}

pub(super) struct Fixture(pub(super) PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(super) fn dispatch(
    sink: &EventSink,
    tid: &str,
    provider: &str,
) -> TestResult<CommitCommandResult> {
    dispatch_mode(sink, tid, provider, "approval-required")
}

fn dispatch_mode(sink: &EventSink, tid: &str, provider: &str, mode: &str) -> TestResult<CommitCommandResult> {
    dispatch_with_options(sink, tid, provider, mode, json!([{"id":"reasoningEffort","value":"high"}]))
}

pub(super) fn dispatch_with_options(
    sink: &EventSink,
    tid: &str,
    provider: &str,
    mode: &str,
    options: Value,
) -> TestResult<CommitCommandResult> {
    let commit = |kind: &str, fields: Value| {
        sink.decide_and_commit(CommandEnvelope {
            command_id: format!("{kind}-{tid}"),
            thread_id: tid.into(),
            command: OrchestrationCommand {
                command_type: kind.into(),
                fields: fields.as_object().cloned().unwrap_or_default(),
            },
            occurred_at: "2026-12-01T01:02:03.000Z".into(),
            existing_receipt: None,
            max_runtime_mode_ceiling: None,
            parent_read_only: false,
        })
    };
    commit(
        "thread.create",
        json!({"projectId":"project","title":"test","providerInstanceId":provider,"runtimeMode":mode,"interactionMode":"default"}),
    )?;
    Ok(commit(
        "message.dispatch",
        json!({"messageId":format!("msg-{tid}"),"text":"synthetic only",
        "modelSelection":{"instanceId":provider,"model":"test-model","options":options},
        "dispatchMode":{"type":"start_immediately"}}),
    )?)
}

pub(super) fn fixture() -> TestResult<(Fixture, EventSink)> {
    fixture_under(std::env::temp_dir())
}

// Windows TEMP is normally under AppData, a protected path that must trigger user review.
pub(super) fn review_fixture() -> TestResult<(Fixture, EventSink)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(3).ok_or("workspace")?;
    fixture_under(root.join("target").join("review-fixtures"))
}

fn fixture_under(root: PathBuf) -> TestResult<(Fixture, EventSink)> {
    std::fs::create_dir_all(&root)?;
    let path = root.join(format!("provider-{:032x}", rand::random::<u128>()));
    std::fs::create_dir(&path)?;
    let dir = Fixture(path);
    let sink = EventSink::new(Arc::new(SqliteKernel::open(
        &dir.0.join("isolated.sqlite"),
    )?));
    Ok((dir, sink))
}

#[test]
fn context_and_image_paths_reach_non_codex_prompt() -> TestResult {
    let (dir, sink)=fixture()?;
    let service=ProviderExecution::configured(sink.clone(),None,Some(PathBuf::new()),Default::default(),None,Default::default())?;
    let mut commit=dispatch(&sink,"references","claudeAgent")?;
    let image=dir.0.join("example.avif");
    std::fs::write(&image,b"fixture")?;
    for row in &mut commit.events {
        let p=&mut row.event.payload;
        if row.event.event_type=="run.created" {p["modelSelection"]["options"]=json!([]);}
        if row.event.event_type=="message.updated" {
            p["attachments"]=json!([{"id":"photo","type":"image"}]);
            p["context"]=json!({"version":1,"records":[{"kind":"terminal","text":"build failed"},{"kind":"mention","path":"src/main.rs"},{"kind":"image","attachmentId":"photo"}]});
        }
    }
    service.submit_with_images(&commit,&dir.0,vec![image])?;
    let jobs=service.jobs.lock();
    let job=jobs.values().next().ok_or("missing job")?;
    for snippet in ["build failed","src/main.rs","example.avif","synthetic only"] {assert!(job.text.contains(snippet));}
    Ok(())
}

#[test]
fn resume_skips_failed_handshake_and_checks_workspace() -> TestResult {
    let (dir, sink) = fixture()?;
    dispatch(&sink, "resume", "codex")?;
    let root = dir.0.clone();
    sink.kernel().submit_write(move |db| {
        db.execute("UPDATE orchestration_v2_projection_runs SET status='completed',completed_at='now'",[])?;
        db.execute("UPDATE orchestration_v2_projection_run_attempts SET status='completed',payload_json=json_set(payload_json,'$.nativeWorkspaceRoot',?1,'$.nativeThreadId','saved')",[root.to_str()])?;
        db.execute("UPDATE orchestration_v2_projection_provider_threads SET payload_json=json_set(payload_json,'$.nativeThreadRef',json_object('strength','strong','nativeId','saved'))",[])?;
        db.execute("INSERT INTO orchestration_v2_projection_runs VALUES ('failed','resume',2,'codex','provider-thread:message.dispatch-resume','failed','now','now','{}','codex')",[])?;
        Ok(())
    })?;
    assert!(can_resume_latest(&sink,"resume",&dir.0));
    assert!(!can_resume_latest(&sink,"resume",&dir.0.join("other")));
    sink.kernel().submit_write(|db| {
        db.execute("UPDATE orchestration_v2_projection_provider_threads SET payload_json=json_set(payload_json,'$.nativeThreadRef.driver','claudeAgent')",[])?;
        Ok(())
    })?;
    assert!(!can_resume_latest(&sink,"resume",&dir.0));
    Ok(())
}

#[test]
fn legacy_provider_threads_settle_without_an_instance_or_driver() -> TestResult {
    for kind in ["thread.stop", "run.interrupt"] {
        let (_dir, sink) = fixture()?;
        dispatch(&sink, "legacy", "codex")?;
        sink.kernel().submit_write(|tx| {
            tx.execute("INSERT INTO orchestration_v2_projection_provider_threads
                (provider_thread_id,thread_id,provider,status,updated_at,payload_json)
                VALUES ('old','legacy','codex','running','now','{}')", [])?;
            Ok(())
        })?;
        sink.decide_and_commit(CommandEnvelope {
            command_id: kind.into(), thread_id: "legacy".into(),
            command: OrchestrationCommand { command_type: kind.into(), fields: Default::default() },
            occurred_at: "2026-12-01T01:02:04.000Z".into(), existing_receipt: None,
            max_runtime_mode_ceiling: None, parent_read_only: false,
        })?;
        let settled: bool = sink.kernel().read(|db| Ok(db.query_row(
            "SELECT status='idle' AND provider_instance_id IS NULL
             AND json_extract(payload_json,'$.providerInstanceId') IS NULL
             AND json_extract(payload_json,'$.driver')='codex'
             FROM orchestration_v2_projection_provider_threads WHERE provider_thread_id='old'",
            [], |row| row.get(0),
        )?))?;
        assert!(settled, "{kind}");
    }
    Ok(())
}

#[tokio::test]
async fn control_worker_interrupts_an_already_claimed_turn() -> TestResult {
    let (dir, sink) = fixture()?;
    let service = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    service.submit(&dispatch(&sink, "active", "codex")?, &dir.0)?;
    let store = service.pool.store();
    let opts = ClaimPlanOptions { now_ms: 2_000_000_000_000, ..Default::default() };
    let turn = store.claim_next("provider", opts)?.ok_or("missing turn")?;
    let job = service.jobs.lock().get(&turn.effect_id).cloned().ok_or("missing job")?;
    store.enqueue("interrupt", &coop_orchestrator::OutboxDecision {
        effect_id: "stop-active".into(),
        thread_id: turn.thread_id,
        effect_type: OutboxEffectType::ProviderTurnInterrupt,
        payload: json!({"runId":job.run["id"]}),
    }, 1)?;
    service.pool.start();
    service.drain().await?;
    service.shutdown().await;
    assert!(*job.cancel.borrow());
    assert!(store.list_rows()?.iter().any(|row|
        row.effect_id == "stop-active" && row.status == OutboxStatus::Succeeded));
    Ok(())
}

#[tokio::test]
async fn interruption_before_claim_skips_launch_and_settles_cancelled() -> TestResult {
    let (dir, sink) = fixture()?;
    let service = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    let commit = dispatch(&sink, "stop", "codex")?;
    service.submit(&commit, &dir.0)?;
    let run = "run:message.dispatch-stop";
    assert!(!service.interrupt("unrelated", run));
    assert!(service.interrupt("stop", run));
    service.pool.start();
    service.drain().await?;
    service.shutdown().await;
    let rows = service.pool.store().list_rows()?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, OutboxStatus::Cancelled);
    let status: String = sink.kernel().read(|db| {
        Ok(db.query_row(
            "SELECT status FROM orchestration_v2_projection_runs WHERE run_id=?1",
            [run],
            |r| r.get(0),
        )?)
    })?;
    assert_eq!(status, "interrupted");
    Ok(())
}

#[tokio::test]
async fn persisted_plan_and_readonly_tags_override_execution_mode() -> TestResult {
    let (dir, sink) = fixture()?;
    let router = Arc::new(coop_mcp::McpServerRouter::new(
        coop_mcp::McpSessionRegistry::new("test", "http://127.0.0.1/mcp"),
    ));
    for name in ["task_plan", "coop_smart_exec", "orchestrator_capabilities"] {
        router.register_tool(Arc::new(PlanTool(sink.kernel().clone(), name)));
    }
    let service = ProviderExecution::new(sink.clone(), PathBuf::new())?.with_mcp(&router);
    for (tid, mode, interaction, tagged, readonly, exec) in [
        ("plan", "full-access", "plan", false, true, false),
        ("tagged", "auto", "default", true, true, false),
        ("edits", "auto-accept-edits", "default", false, false, false),
        ("auto", "auto", "default", false, false, true),
        ("full", "full-access", "default", false, false, true),
    ] {
        let commit = dispatch(&sink, tid, "codex")?;
        sink.kernel().submit_write(move |db|{
            db.execute("UPDATE orchestration_v2_projection_threads
               SET runtime_mode=?2,interaction_mode=?3,payload_json=json_set(payload_json,'$.tags',json(?4))
               WHERE thread_id=?1",(tid,mode,interaction,if tagged {r#"["coop:read-only"]"#}else{"[]"}))?;
            Ok(())
        })?;
        service.submit(&commit, &dir.0)?;
        let job = service
            .jobs
            .lock()
            .values()
            .find(|j| j.thread == tid)
            .cloned()
            .ok_or("missing job")?;
        assert_eq!(job.access.read_only, readonly);
        let tools = tools::TurnTools::open(&job).await?.ok_or("no tools")?;
        let includes = |name: &str| tools.definitions().iter().any(|t| t["name"] == name);
        assert!(includes("task_plan"));
        assert_eq!(includes("orchestrator_capabilities"), !readonly);
        assert_eq!(includes("coop_smart_exec"), exec);
    }
    assert_eq!(router.sessions().record_count(), 0);
    Ok(())
}

#[test]
fn dispatch_requires_a_proposed_plan_in_the_same_project() -> TestResult {
    let (dir, sink) = fixture()?;
    let service = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    dispatch(&sink, "source", "codex")?;
    let command = |id: &str, kind: &str, fields: Value| sink.decide_and_commit(CommandEnvelope {
        command_id: id.into(), thread_id: "destination".into(),
        command: OrchestrationCommand { command_type: kind.into(), fields: fields.as_object().cloned().unwrap_or_default() },
        occurred_at: "2026-12-01T02:02:03.000Z".into(), existing_receipt: None,
        max_runtime_mode_ceiling: None, parent_read_only: false,
    });
    command("new", "thread.create", json!({"title":"Implementation","projectId":"project","providerInstanceId":"codex"}))?;
    let send = |id: &str| command(id,"message.dispatch",json!({"messageId":"implementation","text":"Implement it","attachments":[],
        "modelSelection":{"instanceId":"codex","model":"test-model"},"dispatchMode":{"type":"start_immediately"},
        "sourcePlanRef":{"threadId":"source","planId":"plan"}}));
    assert!(send("missing").is_err());
    sink.kernel().submit_write(|tx| {
        tx.execute("INSERT INTO orchestration_v2_projection_plans (plan_id,thread_id,node_id,run_id,kind,status,payload_json)
            VALUES ('plan','source','node:message.dispatch-source','run:message.dispatch-source','proposed_plan','active',?1)",
            [json!({"id":"plan","kind":"proposed_plan","markdown":"Add a transaction guard"}).to_string()])?;
        tx.execute("UPDATE orchestration_v2_projection_threads SET project_id='other' WHERE thread_id='source'",[])?;
        Ok(())
    })?;
    assert!(send("foreign").is_err());
    sink.kernel().submit_write(|tx| {
        tx.execute("UPDATE orchestration_v2_projection_threads SET project_id='project' WHERE thread_id='source'",[])?;
        Ok(())
    })?;
    service.submit(&send("valid")?, &dir.0)?;
    assert!(service.jobs.lock().values().any(|job| job.text.contains("Add a transaction guard") && job.text.contains("Implement it")));
    Ok(())
}

#[test]
fn rejected_start_persists_one_error_on_the_failed_run() -> TestResult {
    let (_dir, sink) = fixture()?;
    dispatch(&sink, "startup", "codex")?;
    let command = CommandEnvelope {
        command_id: "reject".into(), thread_id: "startup".into(),
        command: OrchestrationCommand {
            command_type: "provider.start-failed".into(),
            fields: serde_json::from_value(json!({"runId":"run:message.dispatch-startup","failure":"Missing workspace"}))?,
        },
        occurred_at: "2026-12-01T02:02:03.000Z".into(), existing_receipt: None,
        max_runtime_mode_ceiling: None, parent_read_only: false,
    };
    sink.decide_and_commit(command.clone())?;
    assert!(!sink.decide_and_commit(command)?.committed);
    let count: i64 = sink.kernel().read(|db| Ok(db.query_row(
        "SELECT count(*) FROM orchestration_v2_projection_turn_items WHERE thread_id='startup'
         AND type='error' AND status='failed' AND run_id='run:message.dispatch-startup'
         AND json_extract(payload_json,'$.failure.message')='Missing workspace'", [], |r| r.get(0))?))?;
    assert_eq!(count, 1);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn compact_timeout_settles_the_running_item_and_attempt() -> TestResult {
    let (dir, sink) = fixture()?;
    let service = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    let commit = dispatch(&sink, "timeout", "codex")?;
    service.submit(&commit, &dir.0)?;
    let store = service.pool.store();
    let row = store
        .claim_next(
            "worker",
            ClaimPlanOptions {
                now_ms: 1_800_000_000_000,
                ..Default::default()
            },
        )?
        .ok_or("missing claim")?;
    let mut job = service
        .jobs
        .lock()
        .remove(&row.effect_id)
        .ok_or("missing job")?;
    let edit = Arc::get_mut(&mut job).ok_or("shared job")?;
    edit.text = "/compact".into();
    edit.idle_compaction = true;
    let ctx = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
    let mut state = events::Turn::new(&sink, &ctx, &job);
    state.publish("running", None).await?;
    let failure = compaction::bounded(&job, std::future::pending())
        .await
        .err()
        .ok_or("missing deadline")?;
    let failure_msg = failure.as_reason().ok_or("missing failure reason")?;
    assert!(failure_msg.contains("5 minutes"));
    state.publish("failed", Some(failure_msg)).await?;
    let result:String=sink.kernel().read(|db|Ok(db.query_row("SELECT group_concat(i.status||':'||a.status||':'||r.status||':'||json_extract(i.payload_json,'$.trigger')) FROM orchestration_v2_projection_runs r JOIN orchestration_v2_projection_run_attempts a USING(run_id) JOIN orchestration_v2_projection_turn_items i USING(run_id) WHERE i.type='compaction'",[],|r|r.get(0))?))?;
    assert_eq!(result, "failed:failed:failed:auto");
    let visible: bool = sink.kernel().read(|db| Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items WHERE thread_id='timeout' AND type='error' AND status='failed' AND json_extract(payload_json,'$.failure.message')=?1)",
        [failure_msg], |r| r.get(0))?))?;
    assert!(visible);
    drop(state);
    Arc::get_mut(&mut job).ok_or("shared job")?.text = "normal prompt".into();
    let auto = compaction::bounded(&job, async {
        job.watchdog.compacting(true);
        std::future::pending().await
    })
    .await;
    assert_eq!(auto, Err(failure));
    Ok(())
}

#[tokio::test]
async fn compact_codex_requires_matching_completion_and_keeps_early_usage() -> TestResult {
    let (dir, sink) = fixture()?;
    let service = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    let commit = dispatch(&sink, "compact", "codex")?;
    service.submit(&commit, &dir.0)?;
    let store = service.pool.store();
    let row = store
        .claim_next(
            "worker",
            ClaimPlanOptions {
                now_ms: 1_800_000_000_000,
                ..Default::default()
            },
        )?
        .ok_or("missing claim")?;
    let mut job = service
        .jobs
        .lock()
        .remove(&row.effect_id)
        .ok_or("missing job")?;
    Arc::get_mut(&mut job).ok_or("shared job")?.text = "/compact".into();
    let ctx = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
    let mut state = events::Turn::new(&sink, &ctx, &job);
    assert!(state.compaction.confirm(&job).is_err());
    let frames=br#"{"id":1,"result":{}}
{"id":2,"result":{"thread":{"id":"t"}}}
{"method":"turn/started","params":{"threadId":"t","turn":{"id":"a"}}}
{"method":"item/completed","params":{"threadId":"t","turnId":"a","item":{"type":"contextCompaction","summary":"short"}}}
{"method":"thread/tokenUsage/updated","params":{"threadId":"t","turnId":"a","tokenUsage":{"last":{"totalTokens":32},"modelContextWindow":8192}}}
{"id":3,"result":{}}
{"method":"item/completed","params":{"threadId":"t","turnId":"old","item":{"type":"contextCompaction","summary":"wrong"}}}
{"method":"turn/completed","params":{"threadId":"t","turn":{"id":"a","status":"completed"}}}
"#;
    let mut sent = Vec::new();
    codex::session(
        &JsonRpcRouter::default(),
        &job,
        &mut state,
        &mut sent,
        &frames[..],
    )
    .await?;
    assert!(std::str::from_utf8(&sent)?.contains("thread/compact/start"));
    state.compaction.confirm(&job)?;
    assert_eq!(state.compaction.summary, "short");
    assert_eq!(state.compaction.used, Some(32));
    assert_eq!(EventSink::recover_orphaned_runs(sink.kernel())?, 1);
    assert_eq!(EventSink::recover_orphaned_runs(sink.kernel())?, 0);
    let statuses: String=sink.kernel().read(|db|Ok(db.query_row("SELECT group_concat(status) FROM orchestration_v2_projection_turn_items WHERE type='compaction'",[],|row|row.get(0))?))?;
    assert_eq!(statuses, "interrupted");
    assert!(state.publish("completed", None).await.is_err());
    let mut late = commit
        .events
        .iter()
        .find(|row| row.event.event_type == "turn-item.updated")
        .ok_or("missing item")?
        .event
        .clone();
    late.base.id = "late-snapshot".into();
    late.payload["status"] = json!("running");
    sink.enqueue_provider_snapshot(crate::ProviderSnapshotUnit::new("compact", "late", late))?;
    assert!(matches!(
        sink.flush_provider_batch().await?.as_slice(),
        [crate::ProviderBatchUnitOutcome::RolledBack(_)]
    ));
    assert_eq!(store.list_rows()?[0].status, OutboxStatus::Cancelled);
    Ok(())
}

mod access;
mod elicitation;
mod queue;
mod reliability;

#[tokio::test]
async fn approval_required_is_not_readonly_and_composer_context_prewarms_browser_groups() -> TestResult {
    let (dir, sink) = fixture()?;
    let router = Arc::new(coop_mcp::McpServerRouter::new(
        coop_mcp::McpSessionRegistry::new("test", "http://127.0.0.1/mcp"),
    ));
    for name in ["task_plan", "orchestrator_capabilities", "coop_smart_exec"] {
        router.register_tool(Arc::new(PlanTool(sink.kernel().clone(), name)));
    }
    let service = ProviderExecution::new(sink.clone(), PathBuf::new())?.with_mcp(&router);
    sink.decide_and_commit(CommandEnvelope {
        command_id: "ar-create".into(),
        thread_id: "ar-thread".into(),
        command: OrchestrationCommand {
            command_type: "thread.create".into(),
            fields: serde_json::from_value(json!({
                "projectId":"project","title":"AR","providerInstanceId":"codex",
                "runtimeMode":"approval-required","interactionMode":"default"
            }))?,
        },
        occurred_at: "2026-12-01T01:02:03.000Z".into(),
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    })?;
    let commit = sink.decide_and_commit(CommandEnvelope {
        command_id: "ar-msg".into(),
        thread_id: "ar-thread".into(),
        command: OrchestrationCommand {
            command_type: "message.dispatch".into(),
            fields: serde_json::from_value(json!({
                "messageId":"ar-m1",
                "text":"Inspect [src/lib.rs](coop-context://v1/mention/c1) and open the built-in browser at http://localhost:3000 to take a screenshot",
                "attachments":[],
                "context":{"version":1,"records":[{"contextId":"c1","kind":"mention","path":"src/lib.rs"}]},
                "modelSelection":{"instanceId":"codex","model":"test-model"},
                "dispatchMode":{"type":"start_immediately"}
            }))?,
        },
        occurred_at: "2026-12-01T01:02:04.000Z".into(),
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    })?;
    service.submit(&commit, &dir.0)?;
    let job = service
        .jobs
        .lock()
        .values()
        .find(|j| j.thread == "ar-thread")
        .cloned()
        .ok_or("missing ar job")?;
    assert!(!job.access.read_only, "ApprovalRequired must NOT be read_only");
    assert!(job.text.contains("<coop_context version=\"1\">"), "{}", job.text);
    assert!(job.text.contains("path: src/lib.rs"), "{}", job.text);
    assert!(!job.text.contains("Referenced mention:"), "must not dump raw JSON");
    let tools = tools::TurnTools::open(&job).await?.ok_or("no tools")?;
    let prewarmed = &tools
        .session
        .scope
        .thread
        .as_ref()
        .ok_or("missing thread scope")?
        .prewarmed_groups;
    assert!(prewarmed.contains(&coop_mcp::McpExtensionGroup::Browser));
    assert!(prewarmed.contains(&coop_mcp::McpExtensionGroup::Preview));
    assert!(tools.definitions().iter().any(|t| t["name"] == "orchestrator_capabilities"));
    Ok(())
}
