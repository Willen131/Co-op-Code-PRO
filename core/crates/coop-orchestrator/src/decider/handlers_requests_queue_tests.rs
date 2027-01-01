use coop_contracts::OrchestrationCommand;
use coop_primitives::RuntimeMode;
use serde_json::json;

use crate::{CommandEnvelope, OrchestratorDecider, OrchestratorError, ThreadProjection};

fn fixture() -> (ThreadProjection, CommandEnvelope) {
    let mut state = ThreadProjection::empty("t");
    state.exists = true;
    state.runs.push(
        json!({"id":"r","threadId":"t","userMessageId":"m","status":"queued",
        "providerInstanceId":"custom","queuePosition":2}),
    );
    state
        .messages
        .push(json!({"id":"m","threadId":"t","role":"user","runId":"r","text":"hello"}));
    let cmd = CommandEnvelope {
        command_id: "cancel".into(),
        thread_id: "t".into(),
        command: OrchestrationCommand {
            command_type: "queued-run.cancel".into(),
            fields: [("runId".into(), json!("r"))].into_iter().collect(),
        },
        occurred_at: "2026-12-29T00:00:00Z".into(),
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    };
    (state, cmd)
}

#[test]
fn cancel_requires_an_unstarted_run_and_its_own_user_message() -> Result<(), OrchestratorError> {
    let (mut state, cmd) = fixture();
    for key in ["delegatedCompletion", "notification"] {
        state.messages[0][key] = json!({});
        assert!(matches!(OrchestratorDecider::decide(&state,&cmd),
            Err(OrchestratorError::InvalidState{message}) if message == "automatic delivery cannot be changed"));
        if let Some(m) = state.messages[0].as_object_mut() {
            m.remove(key);
        }
    }
    state
        .messages
        .insert(0, json!({"id":"other","notification":{}}));
    let decision = OrchestratorDecider::decide(&state, &cmd)?;
    assert_eq!(decision.events.len(), 1);
    let event = &decision.events[0];
    assert_eq!(event.payload["status"], "cancelled");
    assert_eq!(event.base.provider_instance_id.as_deref(), Some("custom"));
    assert!(event.payload["queuePosition"].is_null());
    assert!(decision.effects.is_empty());
    for key in [
        "rootNodeId",
        "activeAttemptId",
        "threadId",
        "status",
        "userMessageId",
    ] {
        let mut invalid = state.clone();
        invalid.runs[0][key] = json!("other");
        assert!(
            OrchestratorDecider::decide(&invalid, &cmd).is_err(),
            "{key}"
        );
    }
    for key in ["runId", "threadId", "role", "nodeId", "id"] {
        let mut invalid = state.clone();
        invalid.messages[1][key] = json!("invalid");
        assert!(
            OrchestratorDecider::decide(&invalid, &cmd).is_err(),
            "{key}"
        );
    }
    state.messages.clear();
    assert!(OrchestratorDecider::decide(&state, &cmd).is_err());
    Ok(())
}

#[test]
fn cancel_checks_thread_parent_archive_and_runtime_ceiling() {
    let (mut state, mut cmd) = fixture();
    cmd.parent_read_only = true;
    assert!(matches!(
        OrchestratorDecider::decide(&state, &cmd),
        Err(OrchestratorError::ReadOnlyThreadViolation { .. })
    ));
    cmd.parent_read_only = false;
    state.thread.tags.push("coop:read-only".into());
    assert!(matches!(
        OrchestratorDecider::decide(&state, &cmd),
        Err(OrchestratorError::ReadOnlyThreadViolation { .. })
    ));
    state.thread.tags.clear();
    state.thread.archived_at = Some(cmd.occurred_at.clone());
    assert!(OrchestratorDecider::decide(&state, &cmd).is_err());
    state.thread.archived_at = None;
    state.thread.runtime_mode = RuntimeMode::FullAccess;
    cmd.max_runtime_mode_ceiling = Some(RuntimeMode::ApprovalRequired);
    assert!(matches!(
        OrchestratorDecider::decide(&state, &cmd),
        Err(OrchestratorError::AboveModeLimit { .. })
    ));
}
