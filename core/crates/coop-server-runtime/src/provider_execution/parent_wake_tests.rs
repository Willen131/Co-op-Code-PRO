use super::*;
use crate::EffectExecutionContext;
use crate::provider_execution::{
    events, native,
    tests::{TestResult, fixture},
};
use coop_orchestrator::ClaimPlanOptions;
use std::path::PathBuf;

#[path = "parent_wake_tests/approval_soak.rs"]
mod approval_soak;
#[path = "parent_wake_tests/stale.rs"]
mod stale;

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

async fn spawn_child(
    delegation: &str,
) -> TestResult<(
    super::super::tests::Fixture,
    EventSink,
    ProviderExecution,
    Arc<Job>,
    EffectExecutionContext,
)> {
    let (dir, sink) = fixture()?;
    let exec = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    let root = dir.0.to_string_lossy().into_owned();
    sink.kernel().submit_write(move |tx| {
        tx.execute("INSERT INTO projection_projects(project_id,title,workspace_root,scripts_json,created_at,updated_at) VALUES('project','p',?1,'[]','now','now')", [root])?;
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
    let launch = sink.decide_and_commit(cmd("child", "p", "delegated_task.request", json!({
        "parentRunId":"run:parent","parentNodeId":"node:parent","task":"check","modelSelection":model,
        "runtimeMode":"approval-required","interactionMode":"default","approvalDelegation":delegation}))?)?;
    exec.submit(&launch, &dir.0)?;
    let (job, ctx) = claim(&exec)?;
    Ok((dir, sink, exec, job, ctx))
}

fn claim(exec: &ProviderExecution) -> TestResult<(Arc<Job>, EffectExecutionContext)> {
    let store = exec.pool.store();
    let row = store
        .claim_next(
            "worker",
            ClaimPlanOptions {
                now_ms: 1_900_000_000_000,
                ..Default::default()
            },
        )?
        .ok_or("no claim")?;
    let job = exec
        .jobs
        .lock()
        .get(&row.effect_id)
        .cloned()
        .ok_or("missing job")?;
    let ctx = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
    Ok((job, ctx))
}

fn statuses(sink: &EventSink, child: &str) -> TestResult<(String, String)> {
    Ok(sink.kernel().read(|db| {
        Ok((
            db.query_row(
                "SELECT status FROM orchestration_v2_projection_runs WHERE thread_id=?1",
                [child],
                |r| r.get(0),
            )?,
            db.query_row(
                "SELECT status FROM orchestration_v2_projection_subagents WHERE child_thread_id=?1",
                [child],
                |r| r.get(0),
            )?,
        ))
    })?)
}

#[tokio::test]
async fn question_waiting_projects_to_parent_and_observers_idempotently_without_prompt()
-> TestResult {
    let (_dir, sink, _exec, job, ctx) = spawn_child("parent").await?;
    let mut state = events::Turn::new(&sink, &ctx, &job);
    state.turn_id = Some("turn".into());
    state.publish("running", None).await?;
    let mut global_rx = sink.subscribe_all();
    let mut parent_rx = sink.subscribe_thread("p");
    let ask = async {
        let ans = native::questions::ask(
            &job,
            &mut state,
            &json!([{"id":"q","question":"SECRET_QUESTION_PROMPT"}]),
        )
        .await?
        .ok_or("cancelled")?;
        assert_eq!(ans.fields["q"], "yes");
        TestResult::Ok(())
    };
    let observe = async {
        let mut saw_parent_waiting = false;
        let mut wake_text = String::new();
        while !saw_parent_waiting || wake_text.is_empty() {
            let ev = parent_rx.recv().await?;
            if ev.event.event_type == "subagent.updated" && ev.event.payload["status"] == "waiting"
            {
                assert!(
                    !ev.event
                        .payload
                        .to_string()
                        .contains("SECRET_QUESTION_PROMPT")
                );
                saw_parent_waiting = true;
            } else if ev.event.event_type == "message.updated"
                && ev.event.payload["id"]
                    .as_str()
                    .is_some_and(|s| s.starts_with("request-wake:"))
            {
                wake_text = ev.event.payload["text"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
            }
        }
        assert_eq!(
            statuses(&sink, &job.thread)?,
            ("waiting".into(), "waiting".into())
        );
        assert!(
            wake_text.contains("coop_pending_request")
                && !wake_text.contains("SECRET_QUESTION_PROMPT")
        );
        let req_id: String = sink.kernel().read(|db| Ok(db.query_row(
            "SELECT runtime_request_id FROM orchestration_v2_projection_runtime_requests WHERE thread_id=?1 AND status='pending'",
            [&job.thread], |r| r.get(0))?))?;
        sync_waiting(&sink, &job, &req_id, true).await?;
        notify(&sink, &job, &req_id)?;
        let wake_count: i64 = sink.kernel().read(|db| Ok(db.query_row(
            "SELECT count(*) FROM orchestration_v2_projection_messages WHERE thread_id='p' AND message_id='request-wake:'||?1",
            [&req_id], |r| r.get(0))?))?;
        assert_eq!(wake_count, 1);
        let mut saw_run_wait = false;
        while let Ok(ev) = global_rx.try_recv() {
            if ev.event.event_type == "run.updated"
                && ev.event.base.thread_id == job.thread
                && ev.event.payload["status"] == "waiting"
            {
                saw_run_wait = true;
            }
        }
        assert!(saw_run_wait);
        let answer = sink.decide_and_commit(cmd(
            "ans",
            &job.thread,
            "runtime-request.respond",
            json!({"requestId":req_id,"answers":{"q":"yes"}}),
        )?)?;
        stale::assert_cancelled(&sink, &answer, &format!("request-wake:{req_id}"))?;
        TestResult::Ok(())
    };
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        tokio::try_join!(ask, observe)
    })
    .await??;
    assert_eq!(
        statuses(&sink, &job.thread)?,
        ("running".into(), "running".into())
    );
    Ok(())
}

#[tokio::test]
async fn user_delegated_approval_projects_waiting_without_waking_parent_agent() -> TestResult {
    let (_dir, sink, _exec, job, ctx) = spawn_child("user").await?;
    let mut state = events::Turn::new(&sink, &ctx, &job);
    state.turn_id = Some("turn".into());
    state.publish("running", None).await?;
    let mut parent_rx = sink.subscribe_thread("p");
    let ask = async {
        assert!(native::permission::ask(&job, &mut state, "codex", "SECRET_CMD_PROMPT").await?);
        TestResult::Ok(())
    };
    let observe = async {
        loop {
            let ev = parent_rx.recv().await?;
            if ev.event.event_type == "subagent.updated" && ev.event.payload["status"] == "waiting"
            {
                assert!(!ev.event.payload.to_string().contains("SECRET_CMD_PROMPT"));
                break;
            }
        }
        assert_eq!(
            statuses(&sink, &job.thread)?,
            ("waiting".into(), "waiting".into())
        );
        let req_id: String = sink.kernel().read(|db| Ok(db.query_row(
            "SELECT runtime_request_id FROM orchestration_v2_projection_runtime_requests WHERE thread_id=?1 AND status='pending'",
            [&job.thread], |r| r.get(0))?))?;
        notify(&sink, &job, &req_id)?;
        let wake_count: i64 = sink.kernel().read(|db| Ok(db.query_row(
            "SELECT count(*) FROM orchestration_v2_projection_messages WHERE thread_id='p' AND message_id LIKE 'request-wake:%'",
            [], |r| r.get(0))?))?;
        assert_eq!(wake_count, 0);
        sink.decide_and_commit(cmd(
            "ok",
            &job.thread,
            "runtime-request.respond",
            json!({"requestId":req_id,"decision":"accept"}),
        )?)?;
        TestResult::Ok(())
    };
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        tokio::try_join!(ask, observe)
    })
    .await??;
    assert_eq!(
        statuses(&sink, &job.thread)?,
        ("running".into(), "running".into())
    );
    Ok(())
}
