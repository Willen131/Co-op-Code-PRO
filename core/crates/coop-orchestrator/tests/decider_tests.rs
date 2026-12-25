use coop_contracts::OrchestrationCommand;
use coop_contracts::generated::{INTERNAL_COMMAND_TYPES, PUBLIC_COMMAND_TYPES};
use coop_orchestrator::{
    CommandEnvelope, CommandReceipt, FollowUpTrigger, LockStep, LockTopology, OrchestratorDecider,
    OrchestratorError, ReceiptStatus, SUBAGENT_EMPTY_RESULT_DIAGNOSTIC_TURN_ITEM_TYPES,
    SubagentRunOutcome, ThreadProjection, apply_event_to_projection, finalize_app_owned_subagent,
    is_zero_event_allowed_command, plan_locks_for_command, plan_run_update_locks,
    release_unattended_holds,
};
use coop_primitives::{EventSequence, RuntimeMode};
use serde_json::{Map, Value, json};

fn make_cmd(command_id: &str, thread_id: &str, command_type: &str, fields: Value) -> CommandEnvelope {
    let map = match fields {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    CommandEnvelope {
        command_id: command_id.to_owned(),
        thread_id: thread_id.to_owned(),
        command: OrchestrationCommand {
            command_type: command_type.to_owned(),
            fields: map,
        },
        occurred_at: String::from("2026-01-01T00:00:00Z"),
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    }
}

fn live_thread(id: &str) -> Result<ThreadProjection, Box<dyn std::error::Error>> {
    let mut proj = ThreadProjection::empty(id);
    let create = make_cmd("c0", id, "thread.create", json!({"title":"Demo"}));
    let outcome = OrchestratorDecider::decide(&proj, &create)?;
    for (i, ev) in outcome.events.iter().enumerate() {
        apply_event_to_projection(&mut proj, ev, EventSequence(i64::try_from(i + 1)?))?;
    }
    Ok(proj)
}

#[test]
fn decider_covers_all_77_server_commands_and_rejects_unknown() -> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(PUBLIC_COMMAND_TYPES.len(), 59);
    assert_eq!(INTERNAL_COMMAND_TYPES.len(), 18);

    let live = live_thread("t1")?;
    let empty = ThreadProjection::empty("t-new");

    for (idx, cmd_type) in PUBLIC_COMMAND_TYPES
        .iter()
        .chain(INTERNAL_COMMAND_TYPES.iter())
        .enumerate()
    {
        let state = if *cmd_type == "thread.create" || *cmd_type == "thread.fork" {
            &empty
        } else {
            &live
        };
        let tid = if state.exists { "t1" } else { "t-new" };
        let env = make_cmd(&format!("cmd-{idx}"), tid, cmd_type, json!({}));
        let res = OrchestratorDecider::decide(state, &env);
        if matches!(*cmd_type, "queued-run.start" | "queued-message.promote-to-steer"
            | "prepared-run.progress" | "prepared-run.fail" | "prepared-run.retry" | "prepared-run.release"
            | "queued-run.edit" | "queued-run.reorder" | "queued-run.cancel") {
            assert!(matches!(res, Err(OrchestratorError::InvalidState { .. })), "command {cmd_type}: {res:?}");
        } else {
            assert!(res.is_ok(), "command {cmd_type} failed: {res:?}");
        }
    }

    let bad = make_cmd("cmd-bad", "t1", "unknown.command", json!({}));
    assert!(matches!(
        OrchestratorDecider::decide(&live, &bad),
        Err(OrchestratorError::UnknownCommand { .. })
    ));
    Ok(())
}

#[test]
fn receipt_idempotency_conflicts_mode_ceilings_and_zero_event_cases() -> Result<(), Box<dyn std::error::Error>> {
    let mut proj = live_thread("t1")?;
    proj.thread.runtime_mode = RuntimeMode::FullAccess;

    // Accepted replay returns replayed=true and re-triggers StartNextQueuedRun for queue.resume.
    let mut replay = make_cmd("cmd-1", "t1", "queue.resume", json!({}));
    replay.existing_receipt = Some(CommandReceipt {
        command_id: String::from("cmd-1"),
        thread_id: String::from("t1"),
        status: ReceiptStatus::Accepted,
        result_sequence: EventSequence(5),
        error: None,
    });
    let out = OrchestratorDecider::decide(&proj, &replay)?;
    assert!(out.replayed && !out.committed);
    assert_eq!(out.follow_ups, vec![FollowUpTrigger::StartNextQueuedRun]);

    // Thread mismatch => CommandIdConflict.
    let mut conflict = make_cmd("cmd-1", "t2", "thread.pin", json!({}));
    conflict.existing_receipt = replay.existing_receipt.clone();
    assert!(matches!(
        OrchestratorDecider::decide(&proj, &conflict),
        Err(OrchestratorError::CommandIdConflict { .. })
    ));

    // Previously rejected => PreviouslyRejected.
    let mut prev_rej = make_cmd("cmd-2", "t1", "thread.pin", json!({}));
    prev_rej.existing_receipt = Some(CommandReceipt {
        command_id: String::from("cmd-2"),
        thread_id: String::from("t1"),
        status: ReceiptStatus::Rejected,
        result_sequence: EventSequence(5),
        error: Some(String::from("nope")),
    });
    assert!(matches!(
        OrchestratorDecider::decide(&proj, &prev_rej),
        Err(OrchestratorError::PreviouslyRejected { .. })
    ));

    // Mode-ceiling refusals MUST NOT be recorded as rejected receipts.
    let mut above = make_cmd("cmd-3", "t1", "message.dispatch", json!({"text":"hi"}));
    above.max_runtime_mode_ceiling = Some(RuntimeMode::Auto);
    let err = match OrchestratorDecider::decide(&proj, &above) {
        Err(e) => e,
        Ok(_) => return Err("expected AboveModeLimit".into()),
    };
    assert!(!err.should_record_rejected_receipt());

    // Zero-event receipt-only case: thread.stop when idle.
    assert!(is_zero_event_allowed_command("thread.stop"));
    let stop = make_cmd("cmd-stop", "t1", "thread.stop", json!({}));
    let stop_out = OrchestratorDecider::decide(&proj, &stop)?;
    assert!(stop_out.zero_event_receipt_only);
    assert!(stop_out.events.is_empty());
    assert_eq!(stop_out.receipt.result_sequence, proj.last_sequence);
    Ok(())
}

#[test]
fn lock_order_plan_prevents_deadlocks_across_delete_fork_and_run_update() {
    let delete_plan = plan_locks_for_command(
        "thread.delete",
        "parent",
        &LockTopology {
            side_chat_ids: vec![String::from("sc-parent")],
            delegated_descendant_ids: vec![String::from("child-1"), String::from("child-2")],
            descendant_side_chat_ids: vec![(String::from("child-1"), vec![String::from("sc-c1")])],
            ..Default::default()
        },
    );
    assert_eq!(
        delete_plan.steps,
        vec![
            LockStep::GlobalDeletion,
            LockStep::ThreadDispatch(String::from("parent")),
            LockStep::ThreadDispatch(String::from("sc-parent")),
            LockStep::ThreadDispatch(String::from("child-1")),
            LockStep::ThreadDispatch(String::from("sc-c1")),
            LockStep::ThreadDispatch(String::from("child-2")),
        ]
    );
    assert_eq!(delete_plan.deletion_execution_order, vec!["child-2", "child-1", "parent"]);

    let fork_plan = plan_locks_for_command(
        "thread.fork",
        "target",
        &LockTopology {
            source_thread_id: Some(String::from("source")),
            target_thread_id: Some(String::from("target")),
            latest_stable_source: true,
            ..Default::default()
        },
    );
    assert_eq!(fork_plan.await_latest_run_capture_outside_locks.as_deref(), Some("source"));
    assert_eq!(
        fork_plan.steps,
        vec![
            LockStep::ThreadDispatch(String::from("source")),
            LockStep::ThreadDispatch(String::from("target")),
        ]
    );

    let reaction = plan_run_update_locks("child", Some(String::from("parent")));
    assert!(!reaction.is_nested());
    assert_eq!(reaction.first_child_lock, LockStep::ThreadDispatch(String::from("child")));
    assert_eq!(reaction.second_parent_lock, Some(LockStep::ThreadDispatch(String::from("parent"))));
}

#[test]
fn release_unattended_holds_and_59b088b1_subagent_diagnostic_finalization() -> Result<(), Box<dyn std::error::Error>> {
    let mut proj = live_thread("t1")?;
    proj.runs = vec![
        json!({"id":"r1","ordinal":1,"status":"completed"}),
        json!({"id":"r-user","ordinal":2,"status":"queued","queueHeld":true,"messageId":"m-user"}),
        json!({"id":"r-agent","ordinal":3,"status":"queued","queueHeld":true,"messageId":"m-agent"}),
        json!({"id":"r-sched","ordinal":4,"status":"queued","queueHeld":true,"messageId":"m-sched"}),
    ];
    proj.messages = vec![
        json!({"id":"m-user","createdBy":"user"}),
        json!({"id":"m-agent","createdBy":"agent"}),
        json!({"id":"m-sched","createdBy":"user","scheduledTaskId":"sched-1"}),
    ];

    assert_eq!(release_unattended_holds(&proj, "r1", false), vec!["r-agent", "r-sched"]);
    assert!(release_unattended_holds(&proj, "r1", true).is_empty());

    // User interrupt request prevents unattended hold release.
    proj.turn_items.push(json!({"id":"irq1","runId":"r1","type":"run_interrupt_request","status":"completed"}));
    assert!(release_unattended_holds(&proj, "r1", false).is_empty());

    // 59b088b1 finalize_app_owned_subagent diagnostic inspection.
    assert_eq!(SUBAGENT_EMPTY_RESULT_DIAGNOSTIC_TURN_ITEM_TYPES.len(), 7);
    let mut child = live_thread("child-1")?;
    child.turn_items = vec![
        json!({"id":"i1","runId":"run-c1","ordinal":1,"type":"assistant_message","text":"Checking..."}),
    ];
    let extra = vec![json!({
        "id": "i2",
        "runId": "run-c1",
        "ordinal": 2,
        "type": "command_execution",
        "status": "completed",
        "input": "cargo test",
        "exitCode": 101,
        "output": "test failed: assertion error"
    })];
    let fin = finalize_app_owned_subagent(&child, "run-c1", SubagentRunOutcome::Completed, &extra);
    assert!(fin.has_completed_run_failure);
    let text = fin.result_text.as_deref().unwrap_or("");
    assert!(text.starts_with("Child task completed without an assistant result.\n\nLatest failed item: command_execution (cargo test): exit code 101:"));

    // If an assistant message occurs AFTER the failure, it succeeds normally.
    child.turn_items.push(json!({"id":"i3","runId":"run-c1","ordinal":3,"type":"assistant_message","text":"Recovered and done."}));
    let ok_fin = finalize_app_owned_subagent(&child, "run-c1", SubagentRunOutcome::Completed, &extra);
    assert!(!ok_fin.has_completed_run_failure);
    assert_eq!(ok_fin.result_text.as_deref(), Some("Recovered and done."));
    Ok(())
}
