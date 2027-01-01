//! Deterministic user turn records. Provider work begins after the outbox commits.
use serde_json::{Value, json};

use crate::decider::handlers::{build_outcome, make_effect, make_event};
use crate::{
    CommandEnvelope, DecisionOutcome, FollowUpTrigger, OutboxEffectType, ThreadProjection,
};

pub(in crate::decider) fn new_provider_thread(cmd: &CommandEnvelope, run: &Value) -> Value {
    let provider = &run["providerInstanceId"];
    let driver = cmd
        .command
        .fields
        .get("driver")
        .filter(|v| v.is_string())
        .unwrap_or(provider);
    json!({
        "id":run["providerThreadId"], "driver":driver, "providerInstanceId":provider,
        "providerSessionId":null,"appThreadId":cmd.thread_id,"ownerNodeId":null,
        "nativeThreadRef":null,"nativeConversationHeadRef":null,"status":"not_loaded",
        "firstRunOrdinal":run["ordinal"],"lastRunOrdinal":run["ordinal"],"handoffIds":[],
        "forkedFrom":null,"pendingBackgroundTasks":[],"contextUsage":null,"nativeMetadata":null,
        "goal":null,"createdAt":cmd.occurred_at,"updatedAt":cmd.occurred_at
    })
}

pub(super) fn dispatch(state: &ThreadProjection, cmd: &CommandEnvelope) -> DecisionOutcome {
    let f = &cmd.command.fields;
    let mode = f
        .get("dispatchMode")
        .and_then(|v| v.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("start_immediately");
    let queued = mode == "queue_after_active";
    let now = &cmd.occurred_at;
    let message_id = f
        .get("messageId")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("msg:{}", cmd.command_id));
    let run_id = f
        .get("runId")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("run:{}", cmd.command_id));
    let model = f
        .get("modelSelection")
        .or(state.thread.model_selection.as_ref());
    let provider = model
        .and_then(|m| m.get("instanceId"))
        .and_then(Value::as_str)
        .or(state.thread.provider_instance_id.as_deref())
        .unwrap_or("codex");
    let root = (!queued).then(|| format!("node:{}", cmd.command_id));
    let attempt = (!queued).then(|| format!("attempt:{}", cmd.command_id));
    let provider_thread = (!queued).then(|| {
        state
            .thread
            .active_provider_thread_id
            .clone()
            .filter(|_| state.thread.provider_instance_id.as_deref() == Some(provider))
            .filter(|_| f.get("freshContext") != Some(&Value::Bool(true)))
            .unwrap_or_else(|| format!("provider-thread:{}", cmd.command_id))
    });
    let status = match mode {
        "queue_after_active" => "queued",
        "defer_start" => "preparing",
        _ => "starting",
    };
    let mut run = json!({
        "id":run_id,"threadId":cmd.thread_id,"ordinal":state.next_run_ordinal(),
        "providerInstanceId":provider,"modelSelection":model,"providerThreadId":provider_thread,
        "userMessageId":message_id,"rootNodeId":root,"activeAttemptId":attempt,"status":status,
        "requestedAt":now,"startedAt":null,"completedAt":null,"checkpointId":null,"contextHandoffId":null
    });
    if mode == "defer_start"
        && let Some(strategy) = f["dispatchMode"].get("workspaceStrategy")
    {
        run["workspacePreparation"] = strategy.clone();
    }
    if queued {
        let pos = state
            .runs
            .iter()
            .filter_map(|r| r["queuePosition"].as_i64())
            .max()
            .unwrap_or(0);
        run["queuePosition"] = json!(pos.saturating_add(1));
    }
    for key in ["sourcePlanRef","restartContinuationOfRunId","manualContinuationOfRunId","usageLimitContinuationOfRunId","steerWhenReadyRunId","restartTargetRunId"] {
        if let Some(value)=f.get(key){run[key]=value.clone();}
    }
    let mut message = json!({
        "id":message_id,"threadId":cmd.thread_id,"runId":run_id,"nodeId":root,
        "role":"user","text":f.get("text").and_then(Value::as_str).unwrap_or(""),
        "createdBy":f.get("createdBy").and_then(Value::as_str).unwrap_or("user"),
        "creationSource":f.get("creationSource").and_then(Value::as_str).unwrap_or("web"),
        "attachments":f.get("attachments").cloned().unwrap_or_else(||json!([])),
        "streaming":false,"createdAt":now,"updatedAt":now
    });
    let ordinal = state
        .turn_items
        .iter()
        .filter_map(|i| i["ordinal"].as_i64())
        .max()
        .unwrap_or(-1)
        .saturating_add(1);
    let mut item = json!({
        "id":format!("user:{message_id}"),"type":"user_message","messageId":message_id,
        "threadId":cmd.thread_id,"runId":run_id,"nodeId":root,"providerThreadId":provider_thread,
        "providerTurnId":null,"nativeItemRef":null,"parentItemId":null,"ordinal":ordinal,
        "status":"completed","title":null,"startedAt":now,"completedAt":now,"updatedAt":now,
        "inputIntent":if queued {"queued_turn"} else {"turn_start"},
        "createdBy":message["createdBy"],"creationSource":message["creationSource"],
        "text":message["text"],"attachments":message["attachments"]
    });
    for key in [
        "context",
        "scheduledTaskId",
        "senderThreadId",
        "linkedSender",
        "idleCompaction",
        "delegatedCompletion",
        "notification",
    ] {
        if let Some(value) = f.get(key) {
            message[key] = value.clone();
            item[key] = value.clone();
        }
    }
    if let Some(fresh) = f.get("freshContext") {
        run["freshContext"] = fresh.clone();
        item["freshContext"] = fresh.clone();
    }
    if let Some( explicit_switch ) = f.get("modelSwitch") {
        item["modelSwitch"] = explicit_switch.clone();
    } else if state.thread.provider_instance_id.as_deref() == Some(provider)
        && let (Some(prev), Some(curr)) = (state.thread.model_selection.as_ref(), model)
        && prev != curr
    {
        item["modelSwitch"] = json!({ "from": prev, "to": curr });
    }
    let mut events = Vec::new();
    let mut emit = |ty, payload| {
        let mut ev = make_event(cmd, events.len(), ty, payload);
        ev.base.run_id = Some(run_id.clone());
        ev.base.node_id = root.clone();
        ev.base.provider_instance_id = Some(provider.to_owned());
        events.push(ev);
    };
    if !queued
        && provider_thread.as_ref() != state.thread.active_provider_thread_id.as_ref()
    {
        emit("provider-thread.updated", new_provider_thread(cmd, &run));
    }
    emit("run.created", run);
    if !queued {
        emit(
            "run-attempt.created",
            json!({
                "id":attempt,"runId":run_id,"attemptOrdinal":1,"rootNodeId":root,
                "providerInstanceId":provider,"providerThreadId":provider_thread,"providerTurnId":null,
                "reason":"initial","status":"pending","startedAt":null,"completedAt":null
            }),
        );
        emit(
            "node.updated",
            json!({
                "id":root,"threadId":cmd.thread_id,"runId":run_id,"parentNodeId":null,"rootNodeId":root,
                "kind":"root_turn","status":"pending","countsForRun":true,"providerThreadId":provider_thread,
                "providerTurnId":null,"nativeItemRef":null,"runtimeRequestId":null,"checkpointScopeId":null,
                "startedAt":null,"completedAt":null
            }),
        );
    }
    emit("message.updated", message);
    emit("turn-item.updated", item);
    if mode == "defer_start" {
        emit(
            "turn-item.updated",
            json!({
                "id":format!("workspace-preparation:{run_id}"),"type":"command_execution",
                "threadId":cmd.thread_id,"runId":run_id,"nodeId":root,"providerThreadId":provider_thread,
                "providerTurnId":null,"nativeItemRef":null,"parentItemId":null,"ordinal":ordinal.saturating_add(1),
                "status":"running","title":"Preparing workspace","input":"Preparing workspace",
                "startedAt":now,"completedAt":null,"updatedAt":now
            }),
        );
    }
    let mut follow_ups = Vec::new();
    let effect_type = match mode {
        "steer_active" => {
            follow_ups.push(FollowUpTrigger::StartNextQueuedRun);
            Some(OutboxEffectType::ProviderTurnSteer)
        }
        "restart_active" => Some(OutboxEffectType::ProviderTurnRestart),
        "queue_after_active" | "defer_start" => None,
        _ => Some(OutboxEffectType::ProviderTurnStart),
    };
    let effects = effect_type
        .into_iter()
        .map(|ty| {
            make_effect(
                cmd,
                0,
                ty,
                json!({"type":ty.as_str(),"runId":run_id,"messageId":message_id}),
            )
        })
        .collect();
    build_outcome(state, cmd, events, effects, Vec::new(), follow_ups)
}
