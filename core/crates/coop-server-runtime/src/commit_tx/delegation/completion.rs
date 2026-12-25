use super::*;

fn related(
    input: &mut CommitCommandInput,
    tid: &str,
    rid: Option<&str>,
    node: &str,
    kind: &str,
    p: Value,
) {
    input.events.push(OrchestrationDomainEvent {
        base: EventBase {
            id: format!(
                "evt:{}:settle-child:{}",
                input.command_id,
                input.events.len()
            ),
            thread_id: tid.into(),
            run_id: rid.map(str::to_owned),
            node_id: Some(node.into()),
            driver: p["driver"].as_str().map(str::to_owned),
            provider_instance_id: p["providerInstanceId"].as_str().map(str::to_owned),
            raw_event_id: None,
            occurred_at: input.occurred_at.clone(),
        },
        event_type: kind.into(),
        payload: p,
    });
}

fn expire(tx: &Connection, input: &mut CommitCommandInput, tid: &str, rid: &str) -> Result {
    let mut stmt=tx.prepare("SELECT q.payload_json,n.payload_json,i.payload_json
       FROM orchestration_v2_projection_runtime_requests q
       JOIN orchestration_v2_projection_nodes n ON n.thread_id=q.thread_id AND n.node_id=q.node_id
       LEFT JOIN orchestration_v2_projection_turn_items i ON i.thread_id=q.thread_id AND i.node_id=q.node_id
          AND json_extract(i.payload_json,'$.requestId')=q.runtime_request_id
       WHERE q.thread_id=?1 AND n.run_id=?2 AND q.status='pending'
          AND json_extract(q.payload_json,'$.responseCapability.type')='live'")?;
    let mut rows = stmt.query((tid, rid))?;
    while let Some(row) = rows.next()? {
        let mut req: Value = serde_json::from_str(&row.get::<_, String>(0)?).map_err(reject)?;
        let mut node: Value = serde_json::from_str(&row.get::<_, String>(1)?).map_err(reject)?;
        let id = key(&req, "nodeId")?.to_owned();
        req["status"] = json!("expired");
        req["resolvedAt"] = json!(input.occurred_at);
        related(input, tid, Some(rid), &id, "runtime-request.updated", req);
        node["status"] = json!("cancelled");
        node["completedAt"] = json!(input.occurred_at);
        related(input, tid, Some(rid), &id, "node.updated", node);
        if let Some(raw) = row.get::<_, Option<String>>(2)? {
            let mut item: Value = serde_json::from_str(&raw).map_err(reject)?;
            item["status"] = json!("cancelled");
            item["updatedAt"] = json!(input.occurred_at);
            item["completedAt"] = json!(input.occurred_at);
            related(input, tid, Some(rid), &id, "turn-item.updated", item);
        }
    }
    Ok(())
}

pub(crate) fn settle(tx: &Connection, input: &mut CommitCommandInput) -> Result {
    for i in 0..input.events.len() {
        let e = &input.events[i];
        if e.event_type != "run.updated"
            || input.command_type.starts_with("delegated_task.")
            || input.command_type == "notification.delivery.accept"
            || !matches!(
                e.payload["status"].as_str(),
                Some("completed" | "interrupted" | "failed" | "cancelled")
            )
        {
            continue;
        }
        let Some(rid) = e.payload["id"].as_str().map(str::to_owned) else {
            continue;
        };
        let child = e.base.thread_id.clone();
        let task_id = e.payload["delegatedTaskId"].as_str().map(str::to_owned);
        let status = e.payload["status"].clone();
        if input.command_type == "provider.event" {
            // A sibling can reserve a wake while this provider is still using its startup snapshot.
            let delivery:Option<String>=tx.query_row(
                "SELECT json_extract(payload_json,'$.delegatedCompletion') FROM orchestration_v2_projection_runs
                 WHERE thread_id=?1 AND run_id=?2",(&child,&rid),|r|r.get(0))?;
            if let Some(raw) = delivery {
                input.events[i].payload["delegatedCompletion"] =
                    serde_json::from_str(&raw).map_err(reject)?;
            }
            expire(tx, input, &child, &rid)?;
            if let Some(attempt) = input.events[i].payload["activeAttemptId"].as_str() {
                let outbox_now = crate::effect_outbox_store::effect_outbox_sql::normalize_outbox_ts_ms(&input.occurred_at);
                tx.execute("UPDATE orchestration_v2_effect_outbox SET status='failed',lease_owner=NULL,updated_at=?3,completed_at=?3,
                    last_error='Turn ended before the approval could be delivered'
                    WHERE thread_id=?1 AND effect_type='runtime-request.respond' AND status IN ('pending','running')
                    AND json_extract(payload_json,'$.providerSessionId')='codex-run:'||?2",(&child,attempt,outbox_now.as_str()))?;
            }
        }
        let Some(id) = task_id else {
            continue;
        };
        if input
            .events
            .iter()
            .any(|e| e.event_type == "subagent.updated" && e.payload["id"] == id)
        {
            continue;
        }
        let raw=tx.query_row("SELECT s.thread_id,s.run_id,s.payload_json,n.payload_json,i.payload_json
            FROM orchestration_v2_projection_subagents s
            JOIN orchestration_v2_projection_threads c ON c.thread_id=s.child_thread_id AND json_extract(c.payload_json,'$.lineage.parentThreadId')=s.thread_id
            JOIN orchestration_v2_projection_nodes n ON n.thread_id=s.thread_id AND n.node_id=s.subagent_id
            JOIN orchestration_v2_projection_turn_items i ON i.thread_id=s.thread_id AND i.node_id=s.subagent_id AND i.type='subagent'
            WHERE s.subagent_id=?1 AND s.child_thread_id=?2 AND s.origin='app_owned' AND s.status IN ('running','waiting','pending')",
            (&id,&child),|r|Ok((r.get::<_,String>(0)?,r.get::<_,Option<String>>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?))).optional()?;
        let Some((parent, run, task, node, item)) = raw else {
            continue;
        };
        let result = input
            .events
            .iter()
            .rev()
            .find(|e| {
                e.event_type == "message.updated"
                    && e.base.thread_id == child
                    && e.payload["runId"] == rid
                    && e.payload["role"] == "assistant"
                    && e.payload["streaming"] != true
            })
            .map(|e| e.payload["text"].clone())
            .unwrap_or(Value::Null);
        for (kind, raw) in [
            ("node.updated", node),
            ("subagent.updated", task),
            ("turn-item.updated", item),
        ] {
            let mut p: Value = serde_json::from_str(&raw).map_err(reject)?;
            p["status"] = status.clone();
            p["completedAt"] = json!(input.occurred_at);
            if kind != "node.updated" {
                p["updatedAt"] = json!(input.occurred_at);
                p["result"] = result.clone();
            }
            if kind == "subagent.updated" && p["completionDelivery"].is_null() {
                p["completionDelivery"] = json!({"state":"pending","observedByRunId":null});
                cohort::update(tx, input, &mut p, true)?;
            }
            related(input, &parent, run.as_deref(), &id, kind, p);
        }
    }
    Ok(())
}
