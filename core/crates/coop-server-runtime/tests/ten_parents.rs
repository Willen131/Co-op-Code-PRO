//! Exercise concurrent delegation and the real Control-lane stop cascade in one database.
use std::{path::PathBuf, sync::Arc, time::Duration};

use coop_contracts::OrchestrationCommand;
use coop_orchestrator::CommandEnvelope;
use coop_server_runtime::{EventSink, ProviderExecution};
use coop_sqlite::SqliteKernel;
use serde_json::{Value, json};
use tokio::{sync::Barrier, task::JoinSet, time::timeout};

const PARENTS: usize = 10;
const CHILDREN: usize = 10;
const LIMIT: Duration = Duration::from_secs(60);
type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

struct Home(PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn commit(sink: &EventSink, thread: &str, id: String, kind: &str, fields: Value) -> TestResult {
    let result = sink.decide_and_commit(CommandEnvelope {
        command_id: id,
        thread_id: thread.into(),
        command: OrchestrationCommand {
            command_type: kind.into(),
            fields: serde_json::from_value(fields)?,
        },
        occurred_at: "2026-01-01T00:00:00Z".into(),
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    })?;
    assert!(result.committed, "{thread} {kind} unexpectedly replayed");
    Ok(())
}

fn dispatch(sink: &EventSink, parent: &str) -> TestResult {
    let model = json!({"instanceId":"codex","model":"gpt-5.4"});
    commit(
        sink,
        parent,
        format!("create-{parent}"),
        "thread.create",
        json!({
            "projectId":"project","title":parent,"providerInstanceId":"codex",
            "runtimeMode":"full-access","interactionMode":"default"
        }),
    )?;
    commit(
        sink,
        parent,
        format!("start-{parent}"),
        "message.dispatch",
        json!({
            "messageId":format!("message-{parent}"),"text":"delegate","attachments":[],
            "modelSelection":model,"dispatchMode":{"type":"start_immediately"}
        }),
    )?;
    for index in 0..CHILDREN {
        let id = format!("{parent}-child-{index}");
        commit(
            sink,
            parent,
            id.clone(),
            "delegated_task.request",
            json!({
                "parentRunId":format!("run:start-{parent}"),"parentNodeId":format!("node:start-{parent}"),
                "task":id,"modelSelection":model,"runtimeMode":"full-access","interactionMode":"default"
            }),
        )?;
    }
    Ok(())
}

fn stop(sink: &EventSink, parent: &str) -> TestResult {
    commit(
        sink,
        parent,
        format!("stop-{parent}"),
        "thread.stop",
        json!({
            "runId":format!("run:start-{parent}"),"stopDelegatedTasks":true
        }),
    )
}

async fn concurrent(sink: &EventSink, action: fn(&EventSink, &str) -> TestResult) -> TestResult {
    let barrier = Arc::new(Barrier::new(PARENTS));
    let mut jobs = JoinSet::new();
    for index in 0..PARENTS {
        let sink = sink.clone();
        let gate = barrier.clone();
        jobs.spawn(async move {
            gate.wait().await;
            tokio::task::spawn_blocking(move || action(&sink, &format!("parent-{index}"))).await?
        });
    }
    while let Some(job) = jobs.join_next().await {
        job??;
    }
    Ok(())
}

fn check_queue(db: &SqliteKernel) -> TestResult {
    let groups = db.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT s.thread_id,count(DISTINCT s.subagent_id),count(DISTINCT r.thread_id),
                    count(DISTINCT o.effect_id)
             FROM orchestration_v2_projection_subagents s
             JOIN orchestration_v2_projection_runs r ON r.thread_id=s.child_thread_id
               AND json_extract(r.payload_json,'$.delegatedTaskId')=s.subagent_id
             JOIN orchestration_v2_effect_outbox o ON o.thread_id=r.thread_id
               AND json_extract(o.payload_json,'$.runId')=r.run_id
             WHERE s.origin='app_owned' AND s.status='running' AND r.status='starting'
               AND s.run_id='run:start-'||s.thread_id
               AND json_extract(s.payload_json,'$.launchPhase')='queued_for_slot'
               AND json_extract(r.payload_json,'$.launchPhase')='queued_for_slot'
               AND o.effect_type='provider-turn.start' AND o.status='pending' AND o.attempt_count=0
             GROUP BY s.thread_id ORDER BY s.thread_id",
        )?;
        Ok(stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, usize>(1)?,
                    row.get::<_, usize>(2)?,
                    row.get::<_, usize>(3)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?)
    })?;
    assert_eq!(groups.len(), PARENTS);
    for (index, group) in groups.into_iter().enumerate() {
        assert_eq!(
            group,
            (format!("parent-{index}"), CHILDREN, CHILDREN, CHILDREN)
        );
    }
    Ok(())
}

fn check_stopped(db: &SqliteKernel) -> TestResult {
    let tasks = PARENTS * CHILDREN;
    let runs = PARENTS + tasks;
    let count =
        |sql: &str| db.read(|conn| Ok(conn.query_row(sql, [], |row| row.get::<_, usize>(0))?));
    assert_eq!(
        count(
            "SELECT count(*) FROM orchestration_v2_effect_outbox
        WHERE effect_type='delegated-tasks.stop' AND status='succeeded' AND attempt_count=1
          AND json_array_length(payload_json,'$.targets')=10"
        )?,
        PARENTS
    );
    assert_eq!(
        count(
            "SELECT count(*) FROM orchestration_v2_effect_outbox
        WHERE effect_type='provider-turn.start' AND status='cancelled' AND attempt_count=0"
        )?,
        runs
    );
    assert_eq!(count("SELECT count(*) FROM orchestration_v2_effect_outbox
        WHERE status IN ('pending','running','failed') OR lease_owner IS NOT NULL OR lease_expires_at IS NOT NULL")?, 0);
    assert_eq!(
        count(
            "SELECT count(*) FROM orchestration_v2_projection_subagents
        WHERE status='interrupted' AND json_extract(payload_json,'$.launchPhase') IS NULL"
        )?,
        tasks
    );
    assert_eq!(
        count(
            "SELECT count(*) FROM orchestration_v2_projection_runs
        WHERE status='interrupted' AND json_extract(payload_json,'$.launchPhase') IS NULL"
        )?,
        runs
    );
    assert_eq!(
        count(
            "SELECT count(*) FROM orchestration_v2_projection_run_attempts
        WHERE status IN ('pending','starting','running','waiting')"
        )?,
        0
    );
    let integrity = db.read(|conn| {
        Ok(conn.query_row("PRAGMA integrity_check", [], |row| row.get::<_, String>(0))?)
    })?;
    assert_eq!(integrity, "ok");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ten_parents_dispatch_and_stop_one_hundred_queued_children() -> TestResult {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(&root)?;
    let path = root.join(format!("ten-parents-{:032x}", rand::random::<u128>()));
    std::fs::create_dir(&path)?;
    let home = Home(path);
    let db = Arc::new(SqliteKernel::open(&home.0.join("state.sqlite"))?);
    let sink = EventSink::new(db.clone());
    // Leave provider starts unsubmitted so all children are queued when Stop races
    // across parents. The production Control workers execute every child cancellation.
    let service =
        ProviderExecution::start_with_claude(sink.clone(), None, None, Default::default())?;
    timeout(LIMIT, concurrent(&sink, dispatch)).await??;
    check_queue(&db)?;
    timeout(LIMIT, concurrent(&sink, stop)).await??;
    timeout(LIMIT, service.drain()).await??;
    timeout(LIMIT, service.shutdown()).await?;
    check_stopped(&db)?;
    db.shutdown()?;
    Ok(())
}
