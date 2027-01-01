use super::*;

// notify() reads the child before dispatching to the parent. Recheck under the
// writer lock so an answer that committed in between cannot enqueue a stale turn.
fn check_dispatch(tx: &Connection, input: &CommitCommandInput) -> Result {
    let Some(id) = input.command_id.strip_prefix("request-wake:") else {
        return Ok(());
    };
    let Some(child) = input.events.iter().find_map(|e| {
        let m = &e.payload;
        (e.event_type == "message.updated"
            && m["id"] == input.command_id
            && m["createdBy"] == "agent"
            && m["creationSource"] == "server")
            .then(|| m["senderThreadId"].as_str())
            .flatten()
    }) else {
        return Ok(());
    };
    let pending: bool = tx.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runtime_requests q
         JOIN orchestration_v2_projection_nodes n ON n.thread_id=q.thread_id AND n.node_id=q.node_id
         JOIN orchestration_v2_projection_runs r ON r.thread_id=n.thread_id AND r.run_id=n.run_id
         JOIN orchestration_v2_projection_subagents s ON s.thread_id=?3 AND s.child_thread_id=q.thread_id
           AND s.subagent_id=json_extract(r.payload_json,'$.delegatedTaskId') AND s.origin='app_owned'
         WHERE {REQUEST_WAKE_ALLOWED} AND json_extract(s.payload_json,'$.cancelledRunId') IS NULL
           AND q.runtime_request_id=?1 AND q.thread_id=?2 AND q.status='pending'
           AND (q.kind='user_input' OR (json_extract(q.payload_json,'$.parentReview.status')='reviewing'
                AND json_extract(q.payload_json,'$.parentReview.parentThreadId')=?3)))"),
        (id, child, &input.aggregate_id),
        |row| row.get(0),
    )?;
    if !pending {
        return Err(reject("child request no longer needs a parent wake"));
    }
    Ok(())
}

pub(super) fn reconcile(tx: &Connection, input: &mut CommitCommandInput) -> Result {
    if input.command_type == "message.dispatch" {
        check_dispatch(tx, input)?;
    }
    for i in 0..input.events.len() {
        let event = &input.events[i];
        if event.event_type != "runtime-request.updated"
            || !matches!(event.payload["status"].as_str(), Some("resolved" | "expired"))
        {
            continue;
        }
        let id = key(&event.payload, "id")?;
        let wake = format!("request-wake:{id}");
        let rid = format!("run:{wake}");
        let Some((parent, raw)) = tx.query_row(
            "SELECT r.thread_id,r.payload_json FROM orchestration_v2_projection_runs r
             JOIN orchestration_v2_projection_messages m ON m.thread_id=r.thread_id AND m.run_id=r.run_id
             JOIN orchestration_command_receipts c ON c.command_id=m.message_id AND c.aggregate_id=r.thread_id
             WHERE r.run_id=?1 AND r.status='queued' AND m.message_id=?2 AND m.role='user'
               AND c.command_type='message.dispatch' AND c.status='accepted'
               AND json_extract(r.payload_json,'$.userMessageId')=m.message_id
               AND json_extract(r.payload_json,'$.activeAttemptId') IS NULL
               AND json_extract(r.payload_json,'$.rootNodeId') IS NULL
               AND json_extract(m.payload_json,'$.createdBy')='agent'
               AND json_extract(m.payload_json,'$.creationSource')='server'
               AND json_extract(m.payload_json,'$.senderThreadId')=?3",
            (&rid, &wake, &event.base.thread_id),
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        ).optional()? else {
            continue;
        };
        // Also respect any start or cancellation already staged in this command.
        let mut run: Value = match input.events.iter().rev().find(|e| {
            e.event_type == "run.updated" && e.base.thread_id == parent && e.payload["id"] == rid
        }) {
            Some(staged) => staged.payload.clone(),
            None => serde_json::from_str(&raw).map_err(reject)?,
        };
        if run["id"] != rid
            || run["status"] != "queued"
            || !run["activeAttemptId"].is_null()
            || !run["rootNodeId"].is_null()
        {
            continue;
        }
        run["status"] = json!("cancelled");
        run["completedAt"] = json!(input.occurred_at);
        run["queuePosition"] = Value::Null;
        run["queueHeld"] = json!(false);
        input.events.push(OrchestrationDomainEvent {
            base: EventBase {
                id: format!("evt:{}:cancel-wake:{}", input.command_id, input.events.len()),
                thread_id: parent,
                run_id: Some(rid),
                node_id: None,
                driver: None,
                provider_instance_id: run["providerInstanceId"].as_str().map(str::to_owned),
                raw_event_id: None,
                occurred_at: input.occurred_at.clone(),
            },
            event_type: "run.updated".into(),
            payload: run,
        });
    }
    Ok(())
}
