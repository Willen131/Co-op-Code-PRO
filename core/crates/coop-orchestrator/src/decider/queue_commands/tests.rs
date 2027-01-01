use super::*;
use crate::OrchestratorDecider;
use coop_contracts::OrchestrationCommand;

fn command(ty: &str, fields: Value) -> CommandEnvelope {
    let Value::Object(fields) = fields else { panic!("command fields must be an object") };
    CommandEnvelope {
        command_id: "test".into(),
        thread_id: "thread".into(),
        command: OrchestrationCommand {
            command_type: ty.into(),
            fields,
        },
        occurred_at: "2026-12-22T00:00:00Z".into(),
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    }
}
fn queued() -> ThreadProjection {
    let mut state = ThreadProjection::empty("thread");
    state.exists = true;
    for n in 1..=2 {
        let id = format!("run{n}");
        let message = format!("msg{n}");
        state.runs.push(json!({"id":id,"threadId":"thread","ordinal":n,"status":"queued",
            "queueHeld":true,"queuePosition":3-n,"providerInstanceId":"codex","userMessageId":message}));
        state
            .messages
            .push(json!({"id":message,"threadId":"thread","role":"user","text":"go","runId":id}));
        state.turn_items.push(
            json!({"id":format!("user:{message}"),"threadId":"thread","runId":id,
            "type":"user_message","messageId":message,"inputIntent":"queued_turn","ordinal":n}),
        );
    }
    state
}
#[test]
fn read_only_release_uses_persisted_markers_for_the_entire_queue() -> Result<(), Box<dyn std::error::Error>> {
    let mut state = queued();
    state.thread.tags.push("coop:read-only".into());
    state.thread.interaction_mode = coop_primitives::InteractionMode::Plan;
    state.thread.runtime_mode = coop_primitives::RuntimeMode::ApprovalRequired;
    for mut request in [
        command("queued-run.start", json!({"runId":"run1", "presetReadOnly":true})),
        command("queue.resume", json!({"presetReadOnly":true})),
    ] {
        state.runs[0]["presetReadOnly"] = json!(true);
        state.runs[1]["presetReadOnly"] = Value::Null;
        assert!(OrchestratorDecider::decide(&state, &request).is_err());
        state.runs[1]["presetReadOnly"] = json!(true);
        let release = OrchestratorDecider::decide(&state, &request)?;
        assert_eq!(release.effects.len(), 1);
        state.thread.tags.clear();
        assert!(OrchestratorDecider::decide(&state, &request).is_err());
        state.thread.tags.push("coop:read-only".into());
        request.parent_read_only = true;
        assert!(OrchestratorDecider::decide(&state, &request).is_err());
    }
    assert!(OrchestratorDecider::decide(&state, &command("queued-run.edit", json!({
        "runId":"run1", "text":"changed", "presetReadOnly":true
    }))).is_err());
    Ok(())
}

#[test]
fn queued_preset_cannot_steer_an_existing_turn() {
    let mut state = queued();
    state.thread.runtime_mode = coop_primitives::RuntimeMode::FullAccess;
    state.thread.interaction_mode = coop_primitives::InteractionMode::Default;
    let plain = state.runs[0].clone();
    for (key, value) in [
        ("presetId", json!("review")),
        ("presetBudget", json!({"maxToolCalls":1})),
        ("presetPrewarmToolGroups", json!(["search"])),
        ("presetRuntimeModeCeiling", json!("approval-required")),
        ("presetInteractionModeCeiling", json!("plan")),
        ("presetRuntimeModeCeiling", Value::Null),
        ("presetInteractionModeCeiling", Value::Null),
    ] {
        state.runs[0] = plain.clone();
        state.runs[0][key] = value;
        for (status, ready) in [("starting", false), ("running", false), ("running", true)] {
            state.runs[1]["status"] = json!(status);
            state.runs[1]["rootNodeId"] = json!("node");
            state.runs[0]["steerWhenReadyRunId"] = if ready { json!("run2") } else { Value::Null };
            let promote = command(
                "queued-message.promote-to-steer",
                json!({"queuedRunId":"run1","targetRunId":"run2","whenReady":ready}),
            );
            assert!(
                matches!(OrchestratorDecider::decide(&state, &promote),
                    Err(OrchestratorError::InvalidState { message })
                        if message == "queued preset requires its own turn"),
                "{key}, target {status}, whenReady {ready}"
            );
        }
    }
}

#[test]
fn ordinary_steering_and_separate_preset_start_preserve_queue_policy() -> Result<(), OrchestratorError> {
    let mut state = queued();
    state.runs[1]["presetId"] = json!("review");
    state.runs[1]["presetRuntimeModeCeiling"] = json!("approval-required");
    state.runs[1]["presetInteractionModeCeiling"] = json!("plan");
    let start = command("queued-run.start", json!({"runId":"run2"}));
    let started = OrchestratorDecider::decide(&state, &start)?;
    assert_eq!(started.effects[0].effect_type, OutboxEffectType::ProviderTurnStart);
    assert!(started.events.iter().any(|e| e.event_type == "run.updated"
        && e.payload["id"] == "run2"
        && e.payload["status"] == "starting"
        && e.payload["presetRuntimeModeCeiling"] == "approval-required"
        && e.payload["presetInteractionModeCeiling"] == "plan"));

    // A sibling preset must not block steering an ordinary, older queue entry.
    state.runs.push(json!({"id":"active","threadId":"thread","status":"starting",
        "providerInstanceId":"codex","rootNodeId":"node","providerThreadId":"provider"}));
    let mut promote = command(
        "queued-message.promote-to-steer",
        json!({"queuedRunId":"run1","targetRunId":"active"}),
    );
    let deferred = OrchestratorDecider::decide(&state, &promote)?;
    assert!(deferred.effects.is_empty());
    assert_eq!(deferred.events[0].payload["steerWhenReadyRunId"], "active");
    state.runs[0] = deferred.events[0].payload.clone();
    state.runs[2]["status"] = json!("running");
    promote.command.fields.insert("whenReady".into(), json!(true));
    let promoted = OrchestratorDecider::decide(&state, &promote)?;
    assert_eq!(promoted.effects.len(), 1);
    assert_eq!(promoted.effects[0].effect_type, OutboxEffectType::ProviderTurnSteer);
    assert_eq!(promoted.effects[0].payload["runId"], "active");
    assert_eq!(promoted.effects[0].payload["messageId"], "msg1");
    Ok(())
}

#[test]
fn resume_starts_by_position_and_releases_other_holds() -> Result<(), Box<dyn std::error::Error>> {
    let mut state = queued();
    let resume = command("queue.resume", json!({}));
    let outcome = OrchestratorDecider::decide(&state, &resume)?;
    assert_eq!(outcome.effects.len(), 1);
    assert_eq!(outcome.effects[0].payload["runId"], "run2");
    assert!(outcome.events.iter().any(|e| e.event_type == "provider-thread.updated"
        && e.payload["id"] == "provider-thread:test" && e.payload["appThreadId"] == "thread"));
    assert!(outcome.events.iter().any(|e| e.payload["id"] == "run1"
        && e.payload["queueHeld"] == false
        && e.payload["status"] == "queued"));
    let start = command("queued-run.start", json!({"runId":"run1"}));
    let outcome = OrchestratorDecider::decide(&state, &start)?;
    assert_eq!(outcome.effects[0].payload["runId"], "run1");
    assert!(
        outcome
            .events
            .iter()
            .any(|e| e.event_type == "run-attempt.created" && e.payload["runId"] == "run1")
    );
    state.runs.push(json!({"id":"other","status":"running"}));
    assert!(OrchestratorDecider::decide(&state, &start).is_err());
    assert!(
        OrchestratorDecider::decide(&state, &resume)?
            .effects
            .is_empty()
    );
    Ok(())
}

#[test]
fn prepared_commands_require_a_workspace_item_and_linked_execution() -> Result<(), Box<dyn std::error::Error>> {
    let mut state = queued();
    let fail = command(
        "prepared-run.fail",
        json!({"runId":"run2","failure":{"message":"no disk"}}),
    );
    assert!(OrchestratorDecider::decide(&state, &fail).is_err());
    state.runs[1] = json!({"id":"run2","threadId":"thread","ordinal":2,"status":"preparing","rootNodeId":"node",
        "activeAttemptId":"attempt","providerThreadId":"provider","userMessageId":"msg2","providerInstanceId":"codex",
        "workspacePreparation":{"type":"worktree"}});
    state
        .nodes
        .push(json!({"id":"node","runId":"run2","status":"pending"}));
    state
        .run_attempts
        .push(json!({"id":"attempt","runId":"run2","status":"pending"}));
    state
        .provider_threads
        .push(json!({"id":"provider","driver":"codex"}));
    state.turn_items.push(json!({"id":"setup","threadId":"thread","type":"command_execution","runId":"run2","input":"Preparing workspace","ordinal":3}));
    let failed = OrchestratorDecider::decide(&state, &fail)?;
    for ev in failed.events {
        match ev.event_type.as_str() {
            "turn-item.updated" if ev.payload["type"] == "error" => {
                state.turn_items.push(ev.payload)
            }
            "turn-item.updated" => state.turn_items[2] = ev.payload,
            "run.updated" if ev.payload["id"] == "run2" => state.runs[1] = ev.payload,
            "run-attempt.updated" => state.run_attempts[0] = ev.payload,
            "node.updated" => state.nodes[0] = ev.payload,
            _ => {}
        }
    }
    assert_eq!(state.turn_items[2]["output"], "no disk");
    assert_eq!(state.runs[1]["status"], "failed");
    let retry = command("prepared-run.retry", json!({"runId":"run2"}));
    let outcome = OrchestratorDecider::decide(&state, &retry)?;
    assert!(outcome.events.iter().any(|e| e.payload["id"] == "setup"
        && e.payload.get("output").is_none()
        && e.payload["status"] == "running"));
    assert!(
        outcome
            .events
            .iter()
            .any(|e| e.payload["id"] == "run1" && e.payload["queueHeld"] == false)
    );
    assert!(outcome.effects.is_empty());
    Ok(())
}
