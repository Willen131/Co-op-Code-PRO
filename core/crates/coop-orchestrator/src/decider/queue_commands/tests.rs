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
