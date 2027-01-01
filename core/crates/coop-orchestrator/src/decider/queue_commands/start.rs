//! Start existing queue entries without allocating a second run or user message.
use super::*;

pub(super) fn decide(
    state: &ThreadProjection,
    cmd: &CommandEnvelope,
    queue: Vec<(&Value, &Value)>,
) -> Result<DecisionOutcome, OrchestratorError> {
    let ty = cmd.command.command_type.as_str();
    let automatic = cmd.command.fields.get("afterCompletedRunId");
    if let Some(id) = automatic
        && (queue.is_empty()
            || state.active_run().is_some()
            || queue.iter().any(|(r, _)| r["queueHeld"] == true)
            || !state
                .runs
                .iter()
                .any(|r| r["id"] == *id && r["status"] == "completed"))
    {
        return Err(invalid("queue is not ready for automatic delivery"));
    }
    let chosen = match ty {
        "queue.resume" => None,
        "queued-run.start" => Some("runId"),
        _ => Some("queuedRunId"),
    };
    let next = if let Some(key) = chosen {
        let id = cmd
            .command
            .fields
            .get(key)
            .ok_or_else(|| invalid("missing queue selection"))?;
        let entry = queue
            .iter()
            .copied()
            .find(|(run, _)| run["id"] == *id)
            .ok_or_else(|| invalid("run is not queued"))?;
        if entry.1.get("delegatedCompletion").is_some() || entry.1.get("notification").is_some() {
            return Err(invalid("automatic delivery cannot be selected"));
        }
        Some(entry)
    } else {
        queue.iter().copied().min_by_key(|(run, message)| {
            let ordinal = run["ordinal"].as_i64().unwrap_or_default();
            (
                message.get("delegatedCompletion").is_none(),
                run["queuePosition"].as_i64().unwrap_or(ordinal),
                ordinal,
            )
        })
    };
    let Some((selected, message)) = next else {
        let metadata =
            serde_json::to_value(&state.thread).map_err(|_| invalid("invalid thread"))?;
        return Ok(build_outcome(
            state,
            cmd,
            vec![make_event(cmd, 0, "thread.metadata-updated", metadata)],
            vec![],
            vec![],
            vec![],
        ));
    };
    if ty == "queued-message.promote-to-steer" {
        return steer(state, cmd, selected, message);
    }
    if message.get("delegatedCompletion").is_some_and(|v| {
        !v["parentRunId"].is_string()
            || !v["taskIds"].is_array()
            || v["generation"].as_u64().is_none_or(|n| n == 0)
    }) {
        return Err(invalid("malformed completion delivery"));
    }
    let continuation = (message["createdBy"] == "agent"
        && matches!(message["creationSource"].as_str(), Some("mcp" | "server")))
        || !message["delegatedCompletion"].is_null()
        || !message["scheduledTaskId"].is_null()
        || !message["linkedSender"].is_null()
        || !message["senderThreadId"].is_null();
    if automatic.is_some()
        && ((message["createdBy"] != "user" && !continuation)
            || !message["notification"].is_null())
    {
        return Err(invalid(
            "automatic queue requires local input",
        ));
    }
    if state
        .thread
        .extra
        .get("worktreePath")
        .is_none_or(Value::is_null)
        && state.runs.iter().any(|r| {
            matches!(r["status"].as_str(), Some("failed" | "interrupted"))
                && r["workspacePreparation"]["type"] == "worktree"
        })
    {
        return Err(invalid("worktree setup is pending"));
    }
    if let Some(last) = state
        .runs
        .iter()
        .rev()
        .find(|r| r["status"] != "queued" && r["status"] != "cancelled")
        && last["providerInstanceId"] == selected["providerInstanceId"]
        && last["status"] == "failed"
        && state
            .turn_items
            .iter()
            .rev()
            .find(|i| {
                i["type"] == "error"
                    && i["runId"] == last["id"]
                    && i["nodeId"] == last["rootNodeId"]
            })
            .is_some_and(|i| i["failure"]["class"] == "usage_limit")
    {
        return Err(invalid(
            "continue the limited thread before resuming its queue",
        ));
    }
    let idle = state.active_run().is_none();
    if !idle && chosen.is_some() {
        return Err(invalid("an active run exists"));
    }
    let mut events = Vec::new();
    for (run, _) in queue {
        if automatic.is_some() || (idle && run["id"] == selected["id"]) {
            continue;
        }
        let mut released = run.clone();
        released["queueHeld"] = json!(false);
        events.push(event(cmd, events.len(), run, "run.updated", released));
    }
    if !idle {
        return Ok(build_outcome(state, cmd, events, vec![], vec![], vec![]));
    }
    let mut run = selected.clone();
    let (mut attempt, mut node, attempt_event) = if run["activeAttemptId"].is_null() {
        let root = format!("node:{}", cmd.command_id);
        let attempt = format!("attempt:{}", cmd.command_id);
        run["rootNodeId"] = json!(root);
        run["activeAttemptId"] = json!(attempt);
        run["providerThreadId"] = json!(state.thread.active_provider_thread_id.as_deref()
            .filter(|_| run["freshContext"] != true && state.thread.provider_instance_id.as_deref() == run["providerInstanceId"].as_str())
            .map(str::to_owned).unwrap_or_else(|| format!("provider-thread:{}", cmd.command_id)));
        (
            json!({"id":attempt,"runId":run["id"],"attemptOrdinal":1,"rootNodeId":root,
            "providerInstanceId":run["providerInstanceId"],"providerTurnId":null,
            "reason":"initial","status":"pending","startedAt":null,"completedAt":null}),
            json!({"id":root,"threadId":cmd.thread_id,"runId":run["id"],"parentNodeId":null,"rootNodeId":root,
            "kind":"root_turn","status":"pending","countsForRun":true,"providerTurnId":null,
            "nativeItemRef":null,"runtimeRequestId":null,"checkpointScopeId":null,"startedAt":null,"completedAt":null}),
            "run-attempt.created",
        )
    } else {
        let (attempt, node) = execution(state, &run)?;
        (attempt, node, "run-attempt.updated")
    };
    if !run["providerThreadId"].is_string()
        || attempt["status"] != "pending"
        || node["status"] != "pending"
    {
        return Err(invalid("invalid queued execution"));
    }
    attempt["providerThreadId"] = run["providerThreadId"].clone();
    node["providerThreadId"] = run["providerThreadId"].clone();
    run["queueHeld"] = json!(false);
    run["queuePosition"] = Value::Null;
    run["status"] = json!("starting");
    if let Some(map) = run.as_object_mut() {
        map.remove("steerWhenReadyRunId");
        map.remove("restartTargetRunId");
    }
    if selected["activeAttemptId"].is_null()
        && run["providerThreadId"].as_str() != state.thread.active_provider_thread_id.as_deref()
    {
        let provider = crate::decider::handlers_requests::message::new_provider_thread(cmd, &run);
        events.push(event(cmd, events.len(), &run, "provider-thread.updated", provider));
    }
    events.push(event(cmd, events.len(), &run, "run.updated", run.clone()));
    events.push(event(cmd, events.len(), &run, attempt_event, attempt));
    events.push(event(cmd, events.len(), &run, "node.updated", node));
    publish_input(state, cmd, &run, message, &mut events, "turn_start")?;
    Ok(start(state, cmd, &run, events))
}

pub(super) fn execution(
    state: &ThreadProjection,
    run: &Value,
) -> Result<(Value, Value), OrchestratorError> {
    let attempt = state
        .run_attempts
        .iter()
        .find(|a| a["id"] == run["activeAttemptId"] && a["runId"] == run["id"])
        .ok_or_else(|| invalid("missing run attempt"))?;
    let node = state
        .nodes
        .iter()
        .find(|n| n["id"] == run["rootNodeId"] && n["runId"] == run["id"])
        .ok_or_else(|| invalid("missing root node"))?;
    Ok((attempt.clone(), node.clone()))
}

pub(super) fn publish_input(
    state: &ThreadProjection,
    cmd: &CommandEnvelope,
    run: &Value,
    message: &Value,
    events: &mut Vec<OrchestrationDomainEvent>,
    intent: &str,
) -> Result<(), OrchestratorError> {
    let mut items = state
        .turn_items
        .iter()
        .filter(|i| i["type"] == "user_message" && i["messageId"] == message["id"]);
    let mut item = items
        .next()
        .ok_or_else(|| invalid("missing queued input"))?
        .clone();
    if items.next().is_some()
        || item["threadId"] != cmd.thread_id
        || item["runId"] != message["runId"]
        || item["nodeId"] != message["nodeId"]
        || item["attachments"] != message["attachments"]
        || item["context"] != message["context"]
    {
        return Err(invalid("inconsistent queued input"));
    }
    let mut input = message.clone();
    for record in [&mut input, &mut item] {
        record["runId"] = run["id"].clone();
        record["nodeId"] = run["rootNodeId"].clone();
        record["updatedAt"] = json!(cmd.occurred_at);
    }
    item["providerThreadId"] = run["providerThreadId"].clone();
    item["inputIntent"] = json!(intent);
    events.push(event(cmd, events.len(), run, "message.updated", input));
    events.push(event(cmd, events.len(), run, "turn-item.updated", item));
    Ok(())
}

pub(super) fn start(
    state: &ThreadProjection,
    cmd: &CommandEnvelope,
    run: &Value,
    events: Vec<OrchestrationDomainEvent>,
) -> DecisionOutcome {
    let effect = make_effect(
        cmd,
        0,
        OutboxEffectType::ProviderTurnStart,
        json!({"type":"provider-turn.start","runId":run["id"],"messageId":run["userMessageId"]}),
    );
    build_outcome(state, cmd, events, vec![effect], vec![], vec![])
}

fn steer(
    state: &ThreadProjection,
    cmd: &CommandEnvelope,
    run: &Value,
    message: &Value,
) -> Result<DecisionOutcome, OrchestratorError> {
    // Steering cancels the queued run and reuses the target's permissions and
    // budget. Keep preset turns separate, even while the target is starting.
    if !run["presetId"].is_null()
        || !run["presetBudget"].is_null()
        || !run["presetPrewarmToolGroups"].is_null()
        || run.get("presetRuntimeModeCeiling").is_some()
        || run.get("presetInteractionModeCeiling").is_some()
    {
        return Err(invalid("queued preset requires its own turn"));
    }
    let target = state
        .active_run()
        .filter(|r| {
            cmd.command.fields.get("targetRunId") == Some(&r["id"])
                && r["providerInstanceId"].is_string()
                && r["providerInstanceId"] == run["providerInstanceId"]
                && r["rootNodeId"].is_string()
        })
        .ok_or_else(|| invalid("no eligible steer target"))?;
    let has_attachments = message["attachments"]
        .as_array()
        .is_some_and(|a| !a.is_empty());
    let text_str = message["text"].as_str().unwrap_or("");
    if (text_str.trim().is_empty() && !has_attachments)
        || text_str.trim_start().starts_with('/')
    {
        return Err(invalid("steer requires a non-command message"));
    }
    if cmd.command.fields.get("whenReady") == Some(&Value::Bool(true))
        && (run["steerWhenReadyRunId"] != target["id"] || target["status"] != "running")
    {
        return Err(invalid("stale steering target"));
    }
    if target["status"] == "starting" {
        let mut queued = run.clone();
        queued["steerWhenReadyRunId"] = target["id"].clone();
        return Ok(build_outcome(
            state,
            cmd,
            vec![event(cmd, 0, run, "run.updated", queued)],
            vec![],
            vec![],
            vec![],
        ));
    }
    if target["status"] != "running" {
        return Err(invalid("target cannot receive steering"));
    }
    let mut events = Vec::new();
    let mut cancel = |ty, mut payload: Value| {
        payload["status"] = json!("cancelled");
        payload["completedAt"] = json!(cmd.occurred_at);
        events.push(event(cmd, events.len(), run, ty, payload));
    };
    let mut queued = run.clone();
    queued["queuePosition"] = Value::Null;
    if let Some(fields) = queued.as_object_mut() {
        fields.remove("steerWhenReadyRunId");
    }
    cancel("run.updated", queued);
    if !run["activeAttemptId"].is_null() {
        let (attempt, node) = execution(state, run)?;
        cancel("run-attempt.updated", attempt);
        cancel("node.updated", node);
    }
    publish_input(
        state,
        cmd,
        target,
        message,
        &mut events,
        "promoted_queued_to_steer",
    )?;
    let effect = make_effect(
        cmd,
        0,
        OutboxEffectType::ProviderTurnSteer,
        json!({
            "type":"provider-turn.steer","runId":target["id"],"messageId":message["id"],
            "queuedRunId":run["id"],"queuePosition":run["queuePosition"]
        }),
    );
    Ok(build_outcome(
        state,
        cmd,
        events,
        vec![effect],
        vec![],
        vec![],
    ))
}
