//! Only committed, locally owned requests can enqueue a parent message.
use super::{
    EventSink, Job, ProviderExecution,
    exec_error::{ExecResult, ProviderExecError},
};
use crate::CommitCommandInput;
use crate::event_sink::commit_tx::delegation::REQUEST_WAKE_ALLOWED;
use coop_contracts::{EventBase, OrchestrationCommand, OrchestrationDomainEvent};
use coop_orchestrator::CommandEnvelope;
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::{path::Path, sync::Arc};
use tokio::sync::broadcast::{Receiver, error::RecvError};

pub(super) type Dispatch = Arc<dyn Fn(&crate::CommitCommandResult, &Path) + Send + Sync>;

pub(super) fn dispatcher(exec: &ProviderExecution) -> Dispatch {
    // A pending child must not keep its own job map or worker pool alive.
    let jobs = Arc::downgrade(&exec.jobs);
    let pool = Arc::downgrade(&exec.pool);
    let launches = exec.launches.clone();
    let programs = exec.programs.clone();
    let meta = exec.meta.clone();
    let router = exec.router.clone();
    let sink = exec.sink.clone();
    let first_sequence = exec.first_sequence;
    let startup = exec.startup.clone();
    Arc::new(move |commit, root| {
        let (Some(jobs), Some(pool)) = (jobs.upgrade(), pool.upgrade()) else {
            return;
        };
        let view = ProviderExecution {
            launches: launches.clone(),
            jobs,
            pool,
            programs: programs.clone(),
            meta: meta.clone(),
            sink: sink.clone(),
            router: router.clone(),
            first_sequence,
            startup: startup.clone(),
            cleanup_hook: Default::default(),
            rollbacks: Default::default(),
            owns_pool: false,
        };
        if view.submit(commit, root).is_err()
            && let Some(e) = commit
                .events
                .iter()
                .find(|e| e.event.event_type == "run.created")
            && let Some(id) = e.event.payload["id"].as_str()
        {
            super::recovery::report_start_failed(
                &sink,
                &e.event.base.thread_id,
                id,
                "Parent wake unavailable",
            );
        }
    })
}

pub(super) fn reviewer(sink: &EventSink, job: &Job) -> ExecResult<Option<String>> {
    let Some(task) = job.run["delegatedTaskId"].as_str() else {
        return Ok(None);
    };
    sink.kernel()
        .read(|db| {
            Ok(db
                .query_row(
                    &format!(
                        "SELECT s.thread_id FROM orchestration_v2_projection_subagents s
         WHERE s.child_thread_id=?1 AND s.subagent_id=?2 AND s.origin='app_owned'
         AND s.status IN ('pending','running','waiting')
         AND json_extract(s.payload_json,'$.remoteChild') IS NULL
         AND json_extract(s.payload_json,'$.cancelledRunId') IS NULL
         AND json_extract(s.payload_json,'$.result') IS NULL
         AND json_extract(s.payload_json,'$.approvalDelegation')='parent'
         AND {REQUEST_WAKE_ALLOWED}"
                    ),
                    (&job.thread, task),
                    |r| r.get(0),
                )
                .optional()?)
        })
        .map_err(|_| "cannot check review delegation".into())
}

pub(super) fn notify(sink: &EventSink, job: &Job, id: &str) -> ExecResult {
    let Some(task) = job.run["delegatedTaskId"].as_str() else {
        return Ok(());
    };
    let target = sink.kernel().read(|db| Ok(db.query_row(
        &format!("SELECT s.thread_id, coalesce(json_extract(p.payload_json,'$.worktreePath'),pr.workspace_root),
                q.kind,q.created_at
         FROM orchestration_v2_projection_subagents s
         JOIN orchestration_v2_projection_threads c ON c.thread_id=s.child_thread_id
         JOIN orchestration_v2_projection_threads p ON p.thread_id=s.thread_id AND p.project_id=c.project_id
         JOIN projection_projects pr ON pr.project_id=p.project_id
         JOIN orchestration_v2_projection_runtime_requests q ON q.thread_id=c.thread_id
         JOIN orchestration_v2_projection_nodes n ON n.thread_id=c.thread_id AND n.node_id=q.node_id
         JOIN orchestration_v2_projection_runs r ON r.thread_id=c.thread_id AND r.run_id=n.run_id
         WHERE s.subagent_id=?1 AND c.thread_id=?2 AND q.runtime_request_id=?3 AND q.status='pending'
           AND s.origin='app_owned' AND s.status IN ('pending','running','waiting')
           AND json_extract(c.payload_json,'$.lineage.parentThreadId')=p.thread_id
           AND json_extract(c.payload_json,'$.lineage.relationshipToParent')='subagent'
           AND json_extract(r.payload_json,'$.activeAttemptId')=?4
           AND json_extract(r.payload_json,'$.delegatedTaskId')=s.subagent_id
           AND r.status IN ('running','waiting') AND json_extract(s.payload_json,'$.remoteChild') IS NULL
           AND json_extract(s.payload_json,'$.cancelledRunId') IS NULL
           AND json_extract(s.payload_json,'$.result') IS NULL
           AND {REQUEST_WAKE_ALLOWED}
           AND p.archived_at IS NULL AND p.deleted_at IS NULL AND c.deleted_at IS NULL AND c.archived_at IS NULL
           AND pr.deleted_at IS NULL AND pr.archived_at IS NULL
           AND (q.kind='user_input' OR (json_extract(s.payload_json,'$.approvalDelegation')='parent'
             AND json_extract(q.payload_json,'$.parentReview.status')='reviewing'
             AND json_extract(q.payload_json,'$.parentReview.parentThreadId')=p.thread_id))"),
        (task,&job.thread,id,job.attempt["id"].as_str()),|r|Ok((r.get::<_,String>(0)?,
        r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?))).optional()?))
        .map_err(|_| "cannot load parent")?;
    let Some((parent, root, kind, now)) = target else {
        return Ok(());
    };
    let tool = if kind == "user_input" {
        "coop_pending_request"
    } else {
        "coop_child_approval"
    };
    let notice =
        json!({"taskId":task,"childThreadId":job.thread,"requestId":id,"kind":kind,"tool":tool});
    let fields = json!({"messageId":format!("request-wake:{id}"),"createdBy":"agent","creationSource":"server",
        "notification":{"source":{"kind":"subagent","childThreadId":job.thread},
            "outcome":"updated","summary":"Child task needs input"},
        "senderThreadId":job.thread,"attachments":[],"dispatchMode":{"type":"queue_after_active"},
        "text":format!("Check the pending child request using {tool}. {notice}")});
    let commit = sink
        .decide_and_commit(CommandEnvelope {
            command_id: format!("request-wake:{id}"),
            thread_id: parent,
            occurred_at: now,
            command: OrchestrationCommand {
                command_type: "message.dispatch".into(),
                fields: serde_json::from_value(fields).map_err(|_| "invalid wake")?,
            },
            existing_receipt: None,
            parent_read_only: false,
            max_runtime_mode_ceiling: None,
        })
        .map_err(|_| "cannot enqueue parent wake")?;
    if commit.committed
        && commit
            .events
            .iter()
            .any(|e| e.event.event_type == "run.created" && e.event.payload["status"] == "starting")
    {
        (job.dispatch)(&commit, Path::new(&root));
    }
    Ok(())
}

struct ParentSubagentSnapshot {
    thread_id: String,
    run_id: Option<String>,
    run_stopped: bool,
    task_id: String,
    subagent: Value,
    node: Option<Value>,
    item: Option<Value>,
}

struct WaitingSnapshot {
    now: String,
    child_run: Option<Value>,
    parent: Option<ParentSubagentSnapshot>,
}

fn parse_opt_json(raw: Option<String>) -> ExecResult<Option<Value>> {
    raw.map(|s| {
        serde_json::from_str::<Value>(&s)
            .map_err(|_| ProviderExecError::from("invalid waiting projection"))
    })
    .transpose()
}

fn load_waiting_snapshot(
    sink: &EventSink,
    job: &Job,
    id: Option<&str>,
    entering: bool,
) -> ExecResult<Option<WaitingSnapshot>> {
    let rid = job.run["id"].as_str().ok_or("missing run")?;
    let attempt_id = job.attempt["id"].as_str();
    let task = job.run["delegatedTaskId"].as_str();
    let target_run_status = if entering { "running" } else { "waiting" };
    let raw = sink.kernel().read(|db| {
        if entering {
            if let Some(req_id) = id {
                let pending: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runtime_requests q
                     JOIN orchestration_v2_projection_nodes n ON n.thread_id=q.thread_id AND n.node_id=q.node_id
                     JOIN orchestration_v2_projection_runs r ON r.thread_id=n.thread_id AND r.run_id=n.run_id
                     WHERE q.thread_id=?1 AND q.runtime_request_id=?2 AND q.status='pending'
                       AND n.run_id=?3 AND json_extract(r.payload_json,'$.activeAttemptId')=?4
                       AND r.status IN ('running','waiting'))",
                    (&job.thread, req_id, rid, attempt_id), |r| r.get(0))?;
                if !pending { return Ok(None); }
            }
        } else {
            let still_pending: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runtime_requests q
                 JOIN orchestration_v2_projection_nodes n ON n.thread_id=q.thread_id AND n.node_id=q.node_id
                 WHERE q.thread_id=?1 AND n.run_id=?2 AND q.status='pending'
                   AND json_extract(q.payload_json,'$.responseCapability.type') IN ('live','local_approval'))",
                (&job.thread, rid), |r| r.get(0))?;
            if still_pending { return Ok(None); }
        }
        let now: String = db.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |r| r.get(0))?;
        let child_run: Option<String> = db.query_row(
            "SELECT payload_json FROM orchestration_v2_projection_runs
             WHERE thread_id=?1 AND run_id=?2 AND status=?3 AND json_extract(payload_json,'$.activeAttemptId')=?4",
            (&job.thread, rid, target_run_status, attempt_id), |r| r.get(0)).optional()?;
        let parent = if let Some(task_id) = task {
            db.query_row(
                "SELECT s.thread_id, s.run_id, s.payload_json, n.payload_json, i.payload_json,
                        EXISTS(SELECT 1 FROM orchestration_v2_projection_runs pr
                               WHERE pr.thread_id=s.thread_id AND pr.run_id=s.run_id
                                 AND pr.status IN ('interrupted','cancelled','failed','rolled_back'))
                 FROM orchestration_v2_projection_subagents s
                 JOIN orchestration_v2_projection_threads c ON c.thread_id=s.child_thread_id
                 JOIN orchestration_v2_projection_threads p ON p.thread_id=s.thread_id AND p.project_id=c.project_id
                 LEFT JOIN orchestration_v2_projection_nodes n
                   ON n.thread_id=s.thread_id AND n.node_id=s.subagent_id AND n.kind='subagent'
                 LEFT JOIN orchestration_v2_projection_turn_items i
                   ON i.thread_id=s.thread_id AND i.node_id=s.subagent_id AND i.type='subagent'
                 WHERE s.subagent_id=?1 AND s.child_thread_id=?2 AND s.origin='app_owned'
                   AND (?3=1 AND s.status IN ('pending','running') OR ?3=0 AND s.status='waiting')
                   AND json_extract(c.payload_json,'$.lineage.parentThreadId')=p.thread_id
                   AND json_extract(c.payload_json,'$.lineage.relationshipToParent')='subagent'
                   AND json_extract(s.payload_json,'$.remoteChild') IS NULL
                   AND json_extract(s.payload_json,'$.cancelledRunId') IS NULL
                   AND json_extract(s.payload_json,'$.result') IS NULL
                   AND p.deleted_at IS NULL AND c.deleted_at IS NULL",
                (task_id, &job.thread, i64::from(entering)),
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, String>(2)?,
                        r.get::<_, Option<String>>(3)?, r.get::<_, Option<String>>(4)?, r.get::<_, bool>(5)?)),
            ).optional()?
        } else {
            None
        };
        if child_run.is_none() && parent.is_none() { return Ok(None); }
        Ok(Some((now, child_run, parent)))
    }).map_err(|_| "cannot load waiting projection")?;
    let Some((now, child_run_raw, parent_raw)) = raw else {
        return Ok(None);
    };
    let child_run = parse_opt_json(child_run_raw)?;
    let parent = match (task, parent_raw) {
        (Some(task_id), Some((thread_id, run_id, sub_raw, node_raw, item_raw, run_stopped))) => {
            Some(ParentSubagentSnapshot {
                thread_id,
                run_id,
                run_stopped,
                task_id: task_id.to_owned(),
                subagent: serde_json::from_str(&sub_raw)
                    .map_err(|_| "invalid subagent projection")?,
                node: parse_opt_json(node_raw)?,
                item: parse_opt_json(item_raw)?,
            })
        }
        _ => None,
    };
    Ok(Some(WaitingSnapshot {
        now,
        child_run,
        parent,
    }))
}

fn build_child_run_event(
    job: &Job,
    mut run: Value,
    status: &str,
    event_id: String,
    now: &str,
) -> OrchestrationDomainEvent {
    run["status"] = json!(status);
    OrchestrationDomainEvent {
        base: EventBase {
            id: event_id,
            thread_id: job.thread.clone(),
            run_id: job.run["id"].as_str().map(str::to_owned),
            node_id: job.node["id"].as_str().map(str::to_owned),
            driver: Some(job.driver.clone()),
            provider_instance_id: job.run["providerInstanceId"].as_str().map(str::to_owned),
            raw_event_id: None,
            occurred_at: now.to_owned(),
        },
        event_type: "run.updated".into(),
        payload: run,
    }
}

fn build_parent_subagent_events(
    parent: ParentSubagentSnapshot,
    status: &str,
    id_prefix: &str,
    now: &str,
) -> Vec<OrchestrationDomainEvent> {
    let mut events = Vec::new();
    let entries = [
        parent.node.map(|p| ("node.updated", p)),
        Some(("subagent.updated", parent.subagent)),
        parent.item.map(|p| ("turn-item.updated", p)),
    ];
    for (kind, mut payload) in entries.into_iter().flatten() {
        payload["status"] = json!(status);
        if kind != "node.updated" {
            payload["updatedAt"] = json!(now);
        }
        events.push(OrchestrationDomainEvent {
            base: EventBase {
                id: format!("{id_prefix}:{}", events.len()),
                thread_id: parent.thread_id.clone(),
                run_id: parent.run_id.clone(),
                node_id: Some(parent.task_id.clone()),
                driver: payload["driver"].as_str().map(str::to_owned),
                provider_instance_id: payload["providerInstanceId"].as_str().map(str::to_owned),
                raw_event_id: None,
                occurred_at: now.to_owned(),
            },
            event_type: kind.into(),
            payload,
        });
    }
    events
}

pub(super) fn waiting_events(
    sink: &EventSink,
    job: &Job,
    nonce: &str,
    now: &str,
) -> ExecResult<(Vec<OrchestrationDomainEvent>, Vec<String>)> {
    let Some(snap) = load_waiting_snapshot(sink, job, None, true)? else {
        return Ok((Vec::new(), Vec::new()));
    };
    let mut events = Vec::new();
    let mut barriers = Vec::new();
    if let Some(run) = snap.child_run {
        events.push(build_child_run_event(
            job,
            run,
            "waiting",
            format!("evt:{nonce}:wait-run"),
            now,
        ));
    }
    if let Some(parent) = snap.parent
        && !parent.run_stopped
    {
        barriers.push(parent.thread_id.clone());
        events.extend(build_parent_subagent_events(
            parent,
            "waiting",
            &format!("evt:{nonce}:wait-subagent"),
            now,
        ));
    }
    Ok((events, barriers))
}

pub(super) async fn sync_waiting(
    sink: &EventSink,
    job: &Job,
    id: &str,
    waiting: bool,
) -> ExecResult {
    let Some(snap) = load_waiting_snapshot(sink, job, Some(id), waiting)? else {
        return Ok(());
    };
    let status = if waiting { "waiting" } else { "running" };
    let command_id = format!("request-status:{id}:{status}");
    let mut events = Vec::new();
    if let Some(run) = snap.child_run {
        events.push(build_child_run_event(
            job,
            run,
            status,
            format!("evt:{command_id}:run"),
            &snap.now,
        ));
    }
    if let Some(parent) = snap.parent.filter(|parent| !parent.run_stopped) {
        events.extend(build_parent_subagent_events(
            parent,
            status,
            &format!("evt:{command_id}:parent"),
            &snap.now,
        ));
    }
    if events.is_empty() {
        return Ok(());
    }
    // The sink derives the publication barriers from the parent and child event owners.
    sink.commit_command(CommitCommandInput {
        command_id,
        command_type: "provider.event".into(),
        aggregate_kind: "thread".into(),
        aggregate_id: job.thread.clone(),
        occurred_at: snap.now,
        actor_kind: "provider".into(),
        events,
        effects: vec![],
        cancel_outbox: None,
        barrier_threads: vec![],
    })
    .await
    .map_err(|_| "cannot update waiting projection")?;
    Ok(())
}

/// Live inputs suspend generation until the matching response or cancellation.
/// Message-only questions do not wait for the user in this turn.
pub(super) async fn wait_for_input(
    state: &mut super::events::Turn<'_>,
    job: &Job,
    id: &str,
    rx: Receiver<Arc<crate::SequencedEvent>>,
) -> ExecResult<Value> {
    state.approval_started(id);
    let result = wait(state.sink, job, id, rx).await;
    state.approval_finished(id);
    result
}

pub(super) async fn wait(
    sink: &EventSink,
    job: &Job,
    id: &str,
    mut rx: Receiver<Arc<crate::SequencedEvent>>,
) -> ExecResult<Value> {
    let _pause = job.watchdog.pause();
    let mut cancel = job.cancel.subscribe();
    let mut closed = false;
    if !*cancel.borrow() {
        if sync_waiting(sink, job, id, true).await.is_err() {
            tracing::warn!("Waiting status projection unavailable for pending request");
        }
        if notify(sink, job, id).is_err() {
            tracing::warn!(
                "Parent notification unavailable, request remains available for user review"
            );
        }
    }
    loop {
        if *cancel.borrow() {
            return Err(ProviderExecError::Interrupted);
        }
        let raw: String = sink.kernel().read(|db| Ok(db.query_row(
            "SELECT q.payload_json FROM orchestration_v2_projection_runtime_requests q
             JOIN orchestration_v2_projection_nodes n ON n.thread_id=q.thread_id AND n.node_id=q.node_id
             JOIN orchestration_v2_projection_runs r ON r.thread_id=n.thread_id AND r.run_id=n.run_id
             WHERE q.thread_id=?1 AND q.runtime_request_id=?2 AND n.run_id=?3
               AND json_extract(r.payload_json,'$.activeAttemptId')=?4",
            (&job.thread,id,job.run["id"].as_str(),job.attempt["id"].as_str()),|r|r.get(0))?))
            .map_err(|_| "runtime request no longer active")?;
        let p: Value = serde_json::from_str(&raw).map_err(|_| "invalid runtime request")?;
        if p["status"] != "pending" {
            return if p["status"] == "resolved" && p["id"] == id && !*cancel.borrow() {
                if sync_waiting(sink, job, id, false).await.is_err() {
                    tracing::warn!("Could not restore running projection after request resolution");
                }
                Ok(p)
            } else {
                Err(ProviderExecError::Interrupted)
            };
        }
        if closed {
            return Err("request subscription closed".into());
        }
        loop {
            tokio::select! {
                biased;
                _ = cancel.changed() => return Err(ProviderExecError::Interrupted),
                event = rx.recv() => match event {
                    Ok(e) if e.event.event_type == "runtime-request.updated"
                        && e.event.payload["id"] == id => break,
                    Ok(_) => continue,
                    Err(RecvError::Lagged(_)) => break,
                    Err(RecvError::Closed) => { closed = true; break; }
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "parent_wake_tests.rs"]
mod tests;
