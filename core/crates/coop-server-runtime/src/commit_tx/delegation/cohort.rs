//! Keep the spawning run's reservation and an existing queued wake in sync.
use super::*;

fn run_event(input: &mut CommitCommandInput, tid: &str, p: Value) {
    input.events.push(OrchestrationDomainEvent {
        base: EventBase {
            id: format!("evt:{}:cohort:{}", input.command_id, input.events.len()),
            thread_id: tid.to_owned(),
            run_id: p["id"].as_str().map(str::to_owned),
            node_id: p["rootNodeId"].as_str().map(str::to_owned),
            driver: None,
            provider_instance_id: p["providerInstanceId"].as_str().map(str::to_owned),
            raw_event_id: None,
            occurred_at: input.occurred_at.clone(),
        },
        event_type: "run.updated".into(),
        payload: p,
    });
}

fn details(
    tx: &Connection,
    tid: &str,
    parent: &str,
    ids: &[Value],
    changed: &Value,
) -> Result<String> {
    let mut remaining = 16_000;
    let mut lines = Vec::new();
    let mut stmt = tx.prepare(
        "SELECT payload_json FROM orchestration_v2_projection_subagents
        WHERE thread_id=?1 AND run_id=?2 AND origin='app_owned' AND subagent_id=?3",
    )?;
    for v in ids {
        let id = v
            .as_str()
            .ok_or_else(|| reject("invalid delivery task id"))?;
        let row;
        let task = if *v == changed["id"] {
            changed
        } else {
            let raw: String = stmt.query_row((tid, parent, id), |r| r.get(0))?;
            row = serde_json::from_str::<Value>(&raw).map_err(reject)?;
            &row
        };
        let mut label = format!("Delegated task {id}");
        if let Some(title) = task["title"].as_str() {
            label.push_str(&format!(" ({title})"));
        }
        if let Some(child) = task["childThreadId"].as_str() {
            label.push_str(&format!(" in child thread {child}"));
        }
        label.push_str(&format!(" [{}]", key(task, "status")?));
        if let Some(worktree) = task.get("worktree") {
            label.push_str(&format!(" (isolated checkout {worktree})"));
        }
        if let Some(result) = task["result"].as_str()
            && label.len() + 2 + result.len() <= remaining
        {
            remaining -= label.len() + 2 + result.len();
            lines.push(format!("{label}:\n{result}"));
        } else {
            lines.push(format!(
                "{label}. Use task_status with taskId {id} to read the result."
            ));
        }
    }
    Ok(lines.join("\n\n"))
}

pub(super) fn update(
    tx: &Connection,
    input: &mut CommitCommandInput,
    task: &mut Value,
    reserve: bool,
) -> Result {
    let tid = key(task, "threadId")?.to_owned();
    let Some(parent) = task["runId"].as_str().map(str::to_owned) else {
        if reserve {
            task["completionDelivery"] = json!({"state":"disposed","observedByRunId":null});
        }
        return Ok(());
    };
    let row=tx.query_row("SELECT r.payload_json,t.archived_at IS NULL AND t.deleted_at IS NULL
        FROM orchestration_v2_projection_runs r JOIN orchestration_v2_projection_threads t ON t.thread_id=r.thread_id
        WHERE r.thread_id=?1 AND r.run_id=?2",(&tid,&parent),|r|Ok((r.get::<_,String>(0)?,r.get::<_,bool>(1)?))).optional()?;
    let Some((raw, available)) = row else {
        if reserve {
            task["completionDelivery"] = json!({"state":"disposed","observedByRunId":null});
        }
        return Ok(());
    };
    let mut run: Value = serde_json::from_str(&raw).map_err(reject)?;
    if reserve {
        if !available
            || (!run["delegatedCompletion"].is_null()
                && run["delegatedCompletion"]["disposition"] != "open")
        {
            task["completionDelivery"] = json!({"state":"disposed","observedByRunId":null});
            return Ok(());
        }
        if task["completionWake"] != "always"
            && matches!(
                run["status"].as_str(),
                Some("pending" | "starting" | "running" | "waiting" | "preparing")
            )
        {
            return Ok(());
        }
    }
    if run["delegatedCompletion"]["delivery"].is_null() {
        if !reserve {
            return Ok(());
        }
        let generation = run["delegatedCompletion"]["nextGeneration"]
            .as_u64()
            .unwrap_or(1);
        let next = generation
            .checked_add(1)
            .ok_or_else(|| reject("delivery generation overflow"))?;
        let id: String = tx.query_row("SELECT 'msg:' || lower(hex(randomblob(16)))", [], |r| {
            r.get(0)
        })?;
        run["delegatedCompletion"] = json!({"disposition":"open","nextGeneration":next,"delivery":{"generation":generation,"messageId":id,"taskIds":[]}});
    }
    let delivery = &run["delegatedCompletion"]["delivery"];
    let message = key(delivery, "messageId")?;
    let mut ids = delivery["taskIds"]
        .as_array()
        .ok_or_else(|| reject("invalid delivery tasks"))?
        .clone();
    let row = tx
        .query_row(
            "SELECT m.payload_json,r.payload_json FROM orchestration_v2_projection_messages m
        JOIN orchestration_v2_projection_runs r ON r.run_id=m.run_id AND r.thread_id=m.thread_id
        WHERE m.thread_id=?1 AND m.message_id=?2 AND m.role='user'",
            (&tid, message),
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?;
    let mut queued = None;
    let absent = row.is_none();
    if let Some((raw, wake)) = row {
        let wake: Value = serde_json::from_str(&wake).map_err(reject)?;
        if wake["status"] == "queued" && wake["userMessageId"] == message {
            let m: Value = serde_json::from_str(&raw).map_err(reject)?;
            if m["delegatedCompletion"]["generation"] != delivery["generation"]
                || m["delegatedCompletion"]["parentRunId"] != parent
            {
                return Err(reject("wake generation mismatch"));
            }
            queued = Some((m, wake));
        } else if reserve {
            return Ok(());
        }
    }
    if reserve {
        if !ids.contains(&task["id"]) {
            ids.push(task["id"].clone());
        }
        task["completionDelivery"] = json!({"state":"claimed","observedByRunId":null});
    } else {
        if !ids.contains(&task["id"]) {
            return Ok(());
        }
        ids.retain(|v| v != &task["id"]);
    }
    let clear = ids.is_empty() && (absent || queued.is_some());
    run["delegatedCompletion"]["delivery"]["taskIds"] = json!(ids);
    if clear {
        run["delegatedCompletion"]["delivery"] = Value::Null;
    }
    run_event(input, &tid, run);
    if let Some((mut m, mut wake)) = queued {
        if clear {
            if !wake["rootNodeId"].is_null() || !wake["activeAttemptId"].is_null() {
                return Err(reject("wake has an active attempt"));
            }
            wake["status"] = json!("cancelled");
            wake["completedAt"] = json!(input.occurred_at);
            run_event(input, &tid, wake);
        } else {
            m["delegatedCompletion"]["taskIds"] = json!(ids);
            m["text"] = json!(details(tx, &tid, &parent, &ids, task)?);
            m["updatedAt"] = json!(input.occurred_at);
            input.events.push(OrchestrationDomainEvent {
                base: EventBase {
                    id: format!("evt:{}:cohort:{}", input.command_id, input.events.len()),
                    thread_id: tid,
                    run_id: m["runId"].as_str().map(str::to_owned),
                    node_id: m["nodeId"].as_str().map(str::to_owned),
                    driver: None,
                    provider_instance_id: wake["providerInstanceId"].as_str().map(str::to_owned),
                    raw_event_id: None,
                    occurred_at: input.occurred_at.clone(),
                },
                event_type: "message.updated".into(),
                payload: m,
            });
        }
    }
    Ok(())
}

/// Only a server-generated reservation can supply the automatic follow-up's prompt.
pub(crate) fn prepare_wake(tx: &Connection, cmd: &mut CommandEnvelope, thread: &Value) -> Result {
    let id = cmd.command.fields["messageId"].as_str().ok_or_else(|| reject("missing wake message"))?;
    let tid = &cmd.thread_id;
    let raw: String = tx.query_row(
        "SELECT payload_json FROM orchestration_v2_projection_runs
         WHERE thread_id=?1 AND json_extract(payload_json,'$.delegatedCompletion.disposition')='open'
         AND json_extract(payload_json,'$.delegatedCompletion.delivery.messageId')=?2
         AND provider_instance_id=?3 AND status IN ('starting','running','waiting','completed','interrupted')",
        (tid, id, thread["providerInstanceId"].as_str()), |r| r.get(0))
        .optional()?.ok_or_else(|| reject("wake reservation changed"))?;
    let run: Value = serde_json::from_str(&raw).map_err(reject)?;
    let delivery = &run["delegatedCompletion"]["delivery"];
    let parent = key(&run, "id")?;
    let ids = delivery["taskIds"].as_array().filter(|ids| !ids.is_empty())
        .ok_or_else(|| reject("empty wake reservation"))?;
    let text = details(tx, tid, parent, ids, &Value::Null)?;
    let f = &mut cmd.command.fields;
    f.insert("text".into(), json!(text));
    f.insert("delegatedCompletion".into(), json!({"parentRunId":parent,
        "generation":delivery["generation"],"taskIds":ids}));
    if !run["modelSelection"].is_null() {
        f.insert("modelSelection".into(), run["modelSelection"].clone());
    }
    f.insert("createdBy".into(), json!("agent"));
    f.insert("creationSource".into(), json!("server"));
    Ok(())
}
