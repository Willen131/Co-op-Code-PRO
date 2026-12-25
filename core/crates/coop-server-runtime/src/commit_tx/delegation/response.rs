use super::*;

#[path = "review.rs"]
mod review;

fn read(tx: &Connection, sql: &str, tid: &str, id: &str) -> Result<Option<Value>> {
    tx.query_row(sql, (tid, id), |r| r.get::<_, String>(0))
        .optional()?
        .map(|s| serde_json::from_str(&s).map_err(reject))
        .transpose()
}

fn answer_message(
    tx: &Connection,
    input: &mut CommitCommandInput,
    cmd: &CommandEnvelope,
    state: &ThreadProjection,
    item: &Value,
    answers: &Value,
) -> Result {
    let mut text = Vec::new();
    for q in item["questions"]
        .as_array()
        .ok_or_else(|| reject("missing questions"))?
    {
        let answer = &answers[key(q, "id")?];
        let value = match answer {
            Value::String(s) => s.trim().to_string(),
            Value::Array(a) => a
                .iter()
                .map(|v| v.as_str().ok_or_else(|| reject("invalid answer")))
                .collect::<Result<Vec<_>>>()?
                .join(", "),
            Value::Null => String::new(),
            _ => return Err(reject("invalid answer")),
        };
        if value.is_empty() {
            if q["required"] != false {
                return Err(reject("answer each required question"));
            }
        } else {
            text.push(format!("{}\n{}", key(q, "question")?, value));
        }
    }
    if text.is_empty() {
        return Err(reject("missing answer"));
    }
    let mut state = state.clone();
    let mut stmt=tx.prepare("SELECT payload_json FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND
        (status IN ('starting','running','waiting','queued','preparing') OR ordinal=(SELECT max(ordinal) FROM orchestration_v2_projection_runs WHERE thread_id=?1)) ORDER BY ordinal")?;
    for r in stmt.query_map([&cmd.thread_id], |r| r.get::<_, String>(0))? {
        state.runs.push(serde_json::from_str(&r?).map_err(reject)?);
    }
    let last:i64=tx.query_row("SELECT coalesce(max(ordinal),-1) FROM orchestration_v2_projection_turn_items WHERE thread_id=?1",[&cmd.thread_id],|r|r.get(0))?;
    state.turn_items.push(json!({"ordinal":last}));
    let mut answer = cmd.clone();
    let message = format!("async-answer:{}", key(item, "requestId")?);
    if tx.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_messages WHERE message_id=?1) OR
        EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items WHERE turn_item_id='user:'||?1)",[&message],|r|r.get::<_,bool>(0))?{return Err(reject("duplicate answer"));}
    answer.command=OrchestrationCommand{command_type:"message.dispatch".into(),fields:serde_json::from_value(json!({
        "messageId":message,"text":text.join("\n\n"),"attachments":[],"createdBy":"user","creationSource":"server",
        "dispatchMode":{"type":if state.active_run().is_some(){"queue_after_active"}else{"start_immediately"}}
    })).map_err(reject)?};
    let outcome = OrchestratorDecider::decide(&state, &answer).map_err(reject)?;
    input.events.extend(outcome.events);
    input.effects.extend(outcome.effects);
    Ok(())
}

pub(super) fn resolve(
    tx: &Connection,
    input: &mut CommitCommandInput,
    cmd: &CommandEnvelope,
    state: &ThreadProjection,
    thread: &Value,
) -> Result {
    let f = &cmd.command.fields;
    let kind = cmd.command.command_type.as_str();
    let tid = &cmd.thread_id;
    let now = &cmd.occurred_at;
    let id = f["requestId"]
        .as_str()
        .ok_or_else(|| reject("missing request id"))?;
    let mut req=read(tx,"SELECT payload_json FROM orchestration_v2_projection_runtime_requests WHERE thread_id=?1 AND runtime_request_id=?2
        AND status=json_extract(payload_json,'$.status') AND node_id=json_extract(payload_json,'$.nodeId')",tid,id)?
        .ok_or_else(||reject("request not found"))?;
    if req["id"] != id || req.get("threadId").is_some_and(|s| s != tid) {
        return Err(reject("request owner mismatch"));
    }
    let takeover = kind == "runtime-request.parent-review.takeover";
    let parent = kind == "runtime-request.parent-respond";
    let dismiss = kind == "thread.user-input.dismiss";
    if req["status"] != "pending" {
        if takeover
            || (kind == "runtime-request.respond"
                && req["status"] == "resolved"
                && req["decision"] == "accept"
                && f.get("decision") == Some(&json!("accept")))
        {
            return Ok(());
        }
        return Err(reject("request no longer pending"));
    }
    let node_id = key(&req, "nodeId")?;
    let mut node=read(tx,"SELECT payload_json FROM orchestration_v2_projection_nodes WHERE thread_id=?1 AND node_id=?2",tid,node_id)?.unwrap_or_default();
    let mut item=read(tx,"SELECT payload_json FROM orchestration_v2_projection_turn_items WHERE thread_id=?1 AND type IN ('approval_request','user_input_request')
        AND json_extract(payload_json,'$.requestId')=?2",tid,id)?.unwrap_or_default();
    if item.is_object() && item["nodeId"] != node_id {
        return Err(reject("request item mismatch"));
    }
    if takeover {
        if req["parentReview"]["status"] == "reviewing" {
            req["parentReview"] = json!({"parentThreadId":req["parentReview"]["parentThreadId"],"status":"escalated","updatedAt":now,"escalatedReason":"User took over approval review"});
            emit(input, cmd, "runtime-request.updated", req);
        }
        return Ok(());
    }
    let question = req["kind"] == "user_input";
    let capability = key(&req["responseCapability"], "type")?.to_string();
    if dismiss && (!question || capability != "message") {
        return Err(reject("only message questions can be dismissed"));
    }
    let decision = if dismiss {
        Some("cancel")
    } else if parent {
        match review::authorize(tx, cmd, thread, &req, &item)? {
            Ok(decision) => Some(decision),
            Err(reason) => {
                req["parentReview"] = json!({"parentThreadId":f["parentThreadId"],"status":"escalated","updatedAt":now,"escalatedReason":reason});
                emit(input, cmd, "runtime-request.updated", req);
                return Ok(());
            }
        }
    } else {
        f.get("decision").and_then(Value::as_str)
    };
    let cancelled = matches!(decision, Some("decline" | "cancel"));
    let status = if cancelled { "cancelled" } else { "completed" };
    if (!question && (decision.is_none() || f.contains_key("answers")))
        || (question && !cancelled && !f.contains_key("answers"))
    {
        return Err(reject("wrong response kind"));
    }
    if f.contains_key("feedback")
        && (question
            || decision != Some("decline")
            || capability != "live"
            || req["responseCapability"]["supportsFeedback"] != true)
    {
        return Err(reject("invalid decline feedback"));
    }
    let mut answers = f.get("answers").cloned().unwrap_or_default();
    if let Some(map) = answers.as_object_mut() {
        for value in map.values_mut() {
            if let Some(list) = value.get("answers") {
                *value = list.clone();
            }
            if !value.is_string()
                && !value
                    .as_array()
                    .is_some_and(|a| a.iter().all(Value::is_string))
            {
                return Err(reject("invalid answer"));
            }
        }
    }
    match capability.as_str() {
        "message" if question => {}
        "local_approval" if matches!(decision, Some("accept" | "decline" | "cancel")) => {}
        "live" => {
            let sid = key(&req["responseCapability"], "providerSessionId")?;
            if !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_provider_sessions
                WHERE provider_session_id=?1 AND (thread_id=?2 OR thread_id IS NULL))
                OR EXISTS(SELECT 1 FROM orchestration_v2_projection_run_attempts
                    WHERE 'codex-run:'||attempt_id=?1 AND thread_id=?2 AND run_id=?3
                    AND provider_instance_id='codex' AND status='running')",
                (sid, tid, node["runId"].as_str()),
                |r| r.get::<_, bool>(0),
            )? {
                return Err(reject("provider session not found"));
            }
            let mut payload =
                json!({"type":"runtime-request.respond","providerSessionId":sid,"requestId":id});
            if let Some(d) = decision {
                payload["decision"] = json!(d);
            }
            if let Some(v) = f.get("feedback") {
                payload["feedback"] = v.clone();
            }
            if !answers.is_null() {
                payload["answers"] = answers.clone();
            }
            input.effects.push(OutboxDecision {
                effect_id: format!("effect:{}:runtime-request.respond:{id}", cmd.command_id),
                thread_id: tid.clone(),
                effect_type: OutboxEffectType::RuntimeRequestRespond,
                payload,
            });
        }
        _ => return Err(reject("request cannot be resumed")),
    }
    req["status"] = json!("resolved");
    req["resolvedAt"] = json!(now);
    req["resolvedBy"] = json!(if parent { "parent_agent" } else { "user" });
    if let Some(d) = decision {
        req["decision"] = json!(d);
    }
    if let Some(v) = f.get("feedback") {
        req["feedback"] = v.clone();
    }
    if let Some(v) = f.get("reason").filter(|_| parent) {
        req["resolutionReason"] = v.clone();
    }
    if !answers.is_null() {
        req["answers"] = answers.clone();
    }
    emit(input, cmd, "runtime-request.updated", req);
    if let Some(event) = input.events.last_mut() {
        event.base.run_id = node["runId"].as_str().map(str::to_owned);
    }
    if node.is_object() && capability != "local_approval" {
        node["status"] = json!(status);
        node["completedAt"] = json!(now);
        emit(input, cmd, "node.updated", node);
    }
    if item.is_object() {
        item["status"] = json!(status);
        item["updatedAt"] = json!(now);
        item["completedAt"] = json!(now);
        if question && answers.is_object() {
            let mut labels = json!({});
            for q in item["questions"].as_array().into_iter().flatten() {
                labels[key(q, "id")?] = q["question"].clone();
            }
            item["questionAnswer"] = json!({"requestId":id,"answers":answers,"questionTextById":labels,
                "attachmentsByQuestionId":f.get("attachmentsByQuestionId").cloned().unwrap_or_else(||json!({}))});
        }
        emit(input, cmd, "turn-item.updated", item.clone());
    }
    if capability == "message" && !cancelled {
        answer_message(tx, input, cmd, state, &item, &answers)?;
    }
    Ok(())
}
