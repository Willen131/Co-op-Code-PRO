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

const WAKE_BYTES: usize = 16_000;

fn append(out: &mut String, line: &str, reserve: usize) -> bool {
    let sep = if out.is_empty() { "" } else { "\n\n" };
    if out.len() + sep.len() + line.len() + reserve > WAKE_BYTES {
        return false;
    }
    out.push_str(sep);
    out.push_str(line);
    true
}

fn omitted(count: usize) -> String {
    format!("{count} more taskIds omitted. See delegatedCompletion.taskIds for the full list.")
}

#[cfg(test)]
#[test]
fn budget_includes_separators_fallback_and_omission() -> Result {
    let mut out = String::new();
    assert!(append(&mut out, &"a".repeat(7998), 0));
    assert!(append(&mut out, &"🚀".repeat(2000), 0));
    assert_eq!(out.len(), WAKE_BYTES);
    assert!(!append(&mut out, "x", 0));
    let db = Connection::open_in_memory()?;
    db.execute_batch(
        "CREATE TABLE orchestration_v2_projection_subagents(
        thread_id,run_id,origin,subagent_id,payload_json)",
    )?;
    let mut ids = Vec::new();
    for n in 0..200 {
        let id = format!("task-{n:03}-{}", "界".repeat(40));
        let task = json!({"title":"🚀".repeat(120),"id":id,"status":"completed",
            "result":if n < 2 { json!("a".repeat(8192)) } else { Value::Null }});
        db.execute(
            "INSERT INTO orchestration_v2_projection_subagents
            VALUES('parent','run','app_owned',?1,?2)",
            (&id, task.to_string()),
        )?;
        ids.push(json!(id));
    }
    let text = details(&db, "parent", "run", &ids, &Value::Null)?;
    assert!(text.len() <= WAKE_BYTES);
    assert!(text.contains("task_status"));
    assert!(text.contains("ended without assistant output"));
    let visible = ids
        .iter()
        .filter_map(Value::as_str)
        .filter(|id| text.contains(id))
        .count();
    assert!(visible > 1 && visible < ids.len());
    assert!(text.ends_with(&omitted(ids.len() - visible)));
    Ok(())
}

#[cfg(test)]
#[test]
fn wake_distinguishes_missing_output_from_an_omitted_result() -> Result {
    let db = Connection::open_in_memory()?;
    db.execute_batch(
        "CREATE TABLE orchestration_v2_projection_subagents(
        thread_id,run_id,origin,subagent_id,payload_json)",
    )?;
    for (status, result) in [
        ("completed", Value::Null),
        ("failed", json!("  \n\t")),
        ("interrupted", json!("")),
        ("cancelled", json!("\u{3000}")),
    ] {
        let task = json!({"id":"task","status":status,"childThreadId":"child","result":result});
        let text = details(&db, "parent", "run", &[json!("task")], &task)?;
        assert!(text.contains(&format!(
            "child thread child [{status}] ended without assistant output"
        )));
        assert!(text.contains("coop_thread_read"));
        assert!(!text.contains("task_status"));
    }
    Ok(())
}

fn details(
    tx: &Connection,
    tid: &str,
    parent: &str,
    ids: &[Value],
    changed: &Value,
) -> Result<String> {
    let mut out = String::new();
    let mut stmt = tx.prepare(
        "SELECT payload_json FROM orchestration_v2_projection_subagents
        WHERE thread_id=?1 AND run_id=?2 AND origin='app_owned' AND subagent_id=?3",
    )?;
    for (index, v) in ids.iter().enumerate() {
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
        let left = ids.len() - index - 1;
        let reserve = if left == 0 {
            0
        } else {
            2 + omitted(left).len()
        };
        let fallback = if let Some(result) =
            task["result"].as_str().filter(|s| !s.trim().is_empty())
        {
            if label.len() + 2 + result.len() <= WAKE_BYTES
                && append(&mut out, &format!("{label}:\n{result}"), reserve)
            {
                continue;
            }
            let hint = format!("Use task_status with taskId {id} to read the result.");
            if append(&mut out, &format!("{label}. {hint}"), reserve) {
                continue;
            }
            hint
        } else {
            let hint = "ended without assistant output. Inspect the child thread with coop_thread_read or delegate the task again.";
            if append(&mut out, &format!("{label} {hint}"), reserve) {
                continue;
            }
            format!("Task {id} ended without assistant output.")
        };
        if !append(&mut out, &fallback, reserve) {
            // All IDs stay in the structured reservation, including the unexpanded tail.
            if !append(&mut out, &omitted(left + 1), 0) {
                return Err(reject("wake reservation exceeds byte limit"));
            }
            break;
        }
    }
    Ok(out)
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
        AND json_extract(t.payload_json,'$.modelSelection.model') IS NOT 'gemini-direct'
        AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs active
           WHERE active.thread_id=t.thread_id AND active.status IN ('starting','running','waiting','preparing')
           AND active.run_id GLOB 'direct-run:*')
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
            || task["completionWake"] == "never"
            || direct_parent(&run, &Value::Null)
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
    let id = cmd.command.fields["messageId"]
        .as_str()
        .ok_or_else(|| reject("missing wake message"))?;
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
    let ids = delivery["taskIds"]
        .as_array()
        .filter(|ids| !ids.is_empty())
        .ok_or_else(|| reject("empty wake reservation"))?;
    if direct_parent(&run, thread) || tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM json_each(?1) ids
            LEFT JOIN orchestration_v2_projection_subagents s ON s.subagent_id=ids.value
              AND s.thread_id=?2 AND s.run_id=?3 AND s.origin='app_owned'
            WHERE s.subagent_id IS NULL OR json_extract(s.payload_json,'$.completionWake')='never'
              OR s.completion_delivery_state IS NOT 'claimed')
         OR EXISTS(SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=?2
            AND run_id GLOB 'direct-run:*' AND status IN ('preparing','starting','running','waiting'))",
        (delivery["taskIds"].to_string(),tid,parent), |row| row.get::<_,bool>(0),
    )? {
        return Err(reject("parent wake is disabled"));
    }
    let text = details(tx, tid, parent, ids, &Value::Null)?;
    let f = &mut cmd.command.fields;
    f.insert("text".into(), json!(text));
    f.insert(
        "delegatedCompletion".into(),
        json!({"parentRunId":parent,
        "generation":delivery["generation"],"taskIds":ids}),
    );
    if !run["modelSelection"].is_null() {
        f.insert("modelSelection".into(), run["modelSelection"].clone());
    }
    f.insert("createdBy".into(), json!("agent"));
    f.insert("creationSource".into(), json!("server"));
    Ok(())
}
