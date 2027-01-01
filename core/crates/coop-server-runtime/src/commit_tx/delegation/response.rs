use super::*;

#[path = "response/answers.rs"]
mod answers;
#[path = "review.rs"]
mod review;

fn read(tx: &Connection, sql: &str, tid: &str, id: &str) -> Result<Option<Value>> {
    tx.query_row(sql, (tid, id), |r| r.get::<_, String>(0))
        .optional()?
        .map(|s| serde_json::from_str(&s).map_err(reject))
        .transpose()
}

fn local_decision_supported(item: &Value, decision: &str) -> bool {
    let once = matches!(decision, "accept" | "decline" | "cancel");
    if !once && !matches!(decision, "acceptForSession" | "acceptAlways") {
        return false;
    }
    match item.get("options") {
        // Older projections predate explicit options and cannot grant persistent access.
        None => once,
        Some(options) => options
            .as_array()
            .is_some_and(|list| list.iter().any(|option| option["decision"] == decision)),
    }
}

fn answer_prompt<'a>(item: &'a Value, answers: &Value) -> Result<(String, Vec<&'a Value>)> {
    let mut text = Vec::new();
    let mut attachments: Vec<&Value> = Vec::new();
    for q in item["questions"]
        .as_array()
        .ok_or_else(|| reject("missing questions"))?
    {
        let id = key(q, "id")?;
        let answer = &answers[id];
        let mut value = match answer {
            Value::String(s) => s.trim().to_string(),
            Value::Array(a) => a
                .iter()
                .map(|v| v.as_str().ok_or_else(|| reject("invalid answer")))
                .collect::<Result<Vec<_>>>()?
                .join(", "),
            Value::Null => String::new(),
            _ => return Err(reject("invalid answer")),
        };
        if let Some(files) = item["questionAnswer"]["attachmentsByQuestionId"][id].as_array() {
            attachments.extend(files);
            if value.is_empty() {
                value = files
                    .iter()
                    .map(|file| key(file, "name"))
                    .collect::<Result<Vec<_>>>()?
                    .join(", ");
            }
        }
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
    Ok((text.join("\n\n"), attachments))
}

fn answer_message_id(tx: &Connection, item: &Value) -> Result<String> {
    let id = key(item, "requestId")?;
    if id.trim() != id || id.contains(['\r', '\n']) {
        return Err(reject("invalid requestId"));
    }
    let message = format!("async-answer:{id}");
    if tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_messages WHERE message_id=?1) OR
         EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items WHERE turn_item_id='user:'||?1)",
        [&message],
        |r| r.get::<_, bool>(0),
    )? {
        return Err(reject("duplicate answer"));
    }
    Ok(message)
}

fn answer_message(
    tx: &Connection,
    input: &mut CommitCommandInput,
    cmd: &CommandEnvelope,
    state: &ThreadProjection,
    item: &Value,
    answers: &Value,
) -> Result {
    let (text, attachments) = answer_prompt(item, answers)?;
    let message = answer_message_id(tx, item)?;
    let mut state = state.clone();
    let mut stmt=tx.prepare("SELECT payload_json FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND
        (status IN ('starting','running','waiting','queued','preparing') OR ordinal=(SELECT max(ordinal) FROM orchestration_v2_projection_runs WHERE thread_id=?1)) ORDER BY ordinal")?;
    for r in stmt.query_map([&cmd.thread_id], |r| r.get::<_, String>(0))? {
        state.runs.push(serde_json::from_str(&r?).map_err(reject)?);
    }
    let last:i64=tx.query_row("SELECT coalesce(max(ordinal),-1) FROM orchestration_v2_projection_turn_items WHERE thread_id=?1",[&cmd.thread_id],|r|r.get(0))?;
    state.turn_items.push(json!({"ordinal":last}));
    let mut answer = cmd.clone();
    answer.command=OrchestrationCommand{command_type:"message.dispatch".into(),fields:serde_json::from_value(json!({
        "messageId":message,"text":text,"attachments":attachments,"createdBy":"user","creationSource":"server",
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
    let mut items = tx.prepare(
        "SELECT payload_json FROM orchestration_v2_projection_turn_items
         WHERE thread_id=?1 AND node_id=?2 AND type IN ('approval_request','user_input_request')
         AND json_extract(payload_json,'$.requestId')=?3 LIMIT 2",
    )?;
    let mut rows = items.query((tid, node_id, id))?;
    let mut item: Value = match rows.next()? {
        Some(row) => serde_json::from_str(&row.get::<_, String>(0)?).map_err(reject)?,
        None => Value::Null,
    };
    if rows.next()?.is_some() {
        return Err(reject("ambiguous request item"));
    }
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
    // External approval was evaluated on a snapshot. Bind it to the same request and
    // permission ceiling in the writer transaction, including message-based answers.
    if let Some(ceiling) = cmd.max_runtime_mode_ceiling {
        let mode =
            serde_json::from_value::<coop_primitives::RuntimeMode>(thread["runtimeMode"].clone())
                .map_err(reject)?;
        if id.starts_with("direct-approval:")
            || mode > ceiling
            || !thread["archivedAt"].is_null()
            || f.get("expectedRequestKind") != Some(&req["kind"])
            || (!question
                && (item["type"] != "approval_request"
                    || item["requestKind"] != req["kind"]
                    || !item["fullAccessOverride"].is_null()))
        {
            return Err(reject("Approval target or permissions changed"));
        }
    }
    let capability = key(&req["responseCapability"], "type")?.to_string();
    if dismiss && (!question || !matches!(capability.as_str(), "message" | "live")) {
        return Err(reject("question cannot be dismissed"));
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
    let has_answer = f.contains_key("answers") || f.contains_key("attachmentsByQuestionId");
    if (!question && (decision.is_none() || has_answer))
        || (question && !cancelled && !f.contains_key("answers"))
        || (cancelled && has_answer)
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
    let provider_answers = if question && !cancelled {
        answers::validate_answers(&item, &mut answers, f)?
    } else {
        None
    };
    match capability.as_str() {
        "message" if question => {}
        "local_approval"
            if !question && decision.is_some_and(|d| local_decision_supported(&item, d)) => {}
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
            if let Some(run) = node["runId"].as_str() {
                payload["runId"] = json!(run);
            }
            if let Some(d) = decision {
                payload["decision"] = json!(d);
            }
            if let Some(v) = f.get("feedback") {
                payload["feedback"] = v.clone();
            }
            if !answers.is_null() {
                payload["answers"] = provider_answers.unwrap_or_else(|| answers.clone());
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
    if request_node(&node, id) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn async_answer_keeps_question_order_multiline_values_and_files() -> Result {
        let item = json!({
            "questions":[{"id":"b","question":"Pick\ncolors?"},{"id":"a","question":"Notes?"},
                         {"id":"c","question":"File?"},{"id":"skip","required":false}],
            "questionAnswer":{"attachmentsByQuestionId":{"c":[{"name":"report.txt"}]}}
        });
        let (prompt, files) = answer_prompt(&item, &json!({"a":"One\n\nTwo","b":["Red","Blue"]}))?;
        assert_eq!(
            prompt,
            "Pick\ncolors?\nRed, Blue\n\nNotes?\nOne\n\nTwo\n\nFile?\nreport.txt"
        );
        assert_eq!(
            files,
            vec![&item["questionAnswer"]["attachmentsByQuestionId"]["c"][0]]
        );
        assert!(answer_prompt(&item, &json!({"b":[false]})).is_err());
        assert!(answer_prompt(&item, &json!({})).is_err());
        Ok(())
    }

    #[test]
    fn async_answer_rejects_invalid_ids_and_either_restored_duplicate() -> Result {
        let tx = Connection::open_in_memory()?;
        tx.execute_batch(
            "CREATE TABLE orchestration_v2_projection_messages(message_id TEXT PRIMARY KEY);
             CREATE TABLE orchestration_v2_projection_turn_items(turn_item_id TEXT PRIMARY KEY);
             INSERT INTO orchestration_v2_projection_messages VALUES('async-answer:sent');
             INSERT INTO orchestration_v2_projection_turn_items VALUES('user:async-answer:queued');",
        )?;
        for id in ["", " ", "bad\nid", "sent", "queued"] {
            assert!(answer_message_id(&tx, &json!({"requestId":id})).is_err());
        }
        assert_eq!(
            answer_message_id(&tx, &json!({"requestId":"req:1"}))?,
            "async-answer:req:1"
        );
        Ok(())
    }
}
