use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_orchestrator::{
    PositionPlacement, SCHEMA_VERSION, ThreadProjection, TurnItemPositionAllocator,
    apply_event_to_projection,
};
use coop_primitives::{EventSequence, RunOrdinal};
use serde_json::{Value, json};

fn ev(id: &str, event_type: &str, occurred_at: &str, payload: Value) -> OrchestrationDomainEvent {
    OrchestrationDomainEvent {
        base: EventBase {
            id: id.to_owned(),
            thread_id: String::from("t1"),
            run_id: None,
            node_id: None,
            driver: None,
            provider_instance_id: None,
            raw_event_id: None,
            occurred_at: occurred_at.to_owned(),
        },
        event_type: event_type.to_owned(),
        payload,
    }
}

#[test]
fn sticky_merges_preserve_recorded_fields_and_first_resolution() -> Result<(), Box<dyn std::error::Error>> {
    let mut proj = ThreadProjection::empty("t1");
    assert_eq!(proj.schema_version, SCHEMA_VERSION);
    assert_eq!(SCHEMA_VERSION, 2);

    apply_event_to_projection(&mut proj, &ev("e1", "thread.created", "2026-01-01T00:00:00Z", json!({"id":"t1","title":"Demo"})), EventSequence(1))?;

    // Run recorded fields preserved when later run.updated omits them.
    apply_event_to_projection(&mut proj, &ev("e2", "run.created", "2026-01-01T00:01:00Z", json!({"id":"r1","status":"running","delegatedCompletion":{"delivered":true},"restartCancelledBackgroundWork":["bg1"]})), EventSequence(2))?;
    apply_event_to_projection(&mut proj, &ev("e3", "run.updated", "2026-01-01T00:02:00Z", json!({"id":"r1","status":"completed"})), EventSequence(3))?;
    assert_eq!(proj.runs[0].get("delegatedCompletion"), Some(&json!({"delivered":true})));
    assert_eq!(proj.runs[0].get("restartCancelledBackgroundWork"), Some(&json!(["bg1"])));

    // Subagent completionDelivery preserved.
    apply_event_to_projection(&mut proj, &ev("e4", "subagent.updated", "2026-01-01T00:03:00Z", json!({"id":"s1","status":"running","completionDelivery":{"state":"pending"}})), EventSequence(4))?;
    apply_event_to_projection(&mut proj, &ev("e5", "subagent.updated", "2026-01-01T00:04:00Z", json!({"id":"s1","status":"completed"})), EventSequence(5))?;
    assert_eq!(proj.subagents[0].get("completionDelivery"), Some(&json!({"state":"pending"})));

    // Runtime request first resolution wins.
    apply_event_to_projection(&mut proj, &ev("e6", "runtime-request.updated", "2026-01-01T00:05:00Z", json!({"id":"req1","status":"resolved","decision":"approve"})), EventSequence(6))?;
    apply_event_to_projection(&mut proj, &ev("e7", "runtime-request.updated", "2026-01-01T00:06:00Z", json!({"id":"req1","status":"resolved","decision":"decline"})), EventSequence(7))?;
    assert_eq!(proj.runtime_requests[0].get("decision"), Some(&json!("approve")));

    // Provider turn tokenUsage preserved.
    apply_event_to_projection(&mut proj, &ev("e8", "provider-turn.updated", "2026-01-01T00:07:00Z", json!({"id":"pt1","tokenUsage":{"input":100}})), EventSequence(8))?;
    apply_event_to_projection(&mut proj, &ev("e9", "provider-turn.updated", "2026-01-01T00:08:00Z", json!({"id":"pt1","status":"completed"})), EventSequence(9))?;
    assert_eq!(proj.provider_turns[0].get("tokenUsage"), Some(&json!({"input":100})));

    // Provider thread queued placeholder does not overwrite activeProviderThreadId; background task runId preserved.
    apply_event_to_projection(&mut proj, &ev("e10", "provider-thread.updated", "2026-01-01T00:09:00Z", json!({"id":"pth-real","status":"active","pendingBackgroundTasks":[{"taskId":"bg-1","runId":"r1"}]})), EventSequence(10))?;
    apply_event_to_projection(&mut proj, &ev("e11", "provider-thread.updated", "2026-01-01T00:10:00Z", json!({"id":"pth-q","status":"queued","nativeThreadId":""})), EventSequence(11))?;
    assert_eq!(proj.thread.active_provider_thread_id.as_deref(), Some("pth-real"));
    apply_event_to_projection(&mut proj, &ev("e12", "provider-thread.updated", "2026-01-01T00:11:00Z", json!({"id":"pth-real","status":"active","pendingBackgroundTasks":[{"taskId":"bg-1","runId":"r2"}]})), EventSequence(12))?;
    assert_eq!(proj.provider_threads[0]["pendingBackgroundTasks"][0]["runId"], json!("r1"));

    // Provider session detach removes session.
    apply_event_to_projection(&mut proj, &ev("e13", "provider-session.attached", "2026-01-01T00:12:00Z", json!({"id":"ps1"})), EventSequence(13))?;
    assert_eq!(proj.provider_sessions.len(), 1);
    apply_event_to_projection(&mut proj, &ev("e14", "provider-session.detached", "2026-01-01T00:13:00Z", json!({"providerSessionId":"ps1"})), EventSequence(14))?;
    assert!(proj.provider_sessions.is_empty());
    Ok(())
}

#[test]
fn timestamp_non_bump_rules_and_position_allocator_bands() -> Result<(), Box<dyn std::error::Error>> {
    let mut proj = ThreadProjection::empty("t1");
    apply_event_to_projection(&mut proj, &ev("e1", "thread.created", "2026-01-01T01:00:00Z", json!({"id":"t1"})), EventSequence(1))?;
    assert_eq!(proj.updated_at, "2026-01-01T01:00:00Z");

    for (seq, ty) in [(2, "thread.visited"), (3, "thread.marked-unread"), (4, "thread.visit-recorded"), (5, "thread.pull-request-link-updated")] {
        apply_event_to_projection(&mut proj, &ev(&format!("e{seq}"), ty, "2026-01-01T09:00:00Z", json!({})), EventSequence(seq))?;
        assert_eq!(proj.thread.updated_at, "2026-01-01T01:00:00Z");
        assert_eq!(proj.updated_at, "2026-01-01T01:00:00Z");
    }

    apply_event_to_projection(&mut proj, &ev("e6", "thread.tags-updated", "2026-01-01T10:00:00Z", json!({"tags":["a"],"updatedAt":"2026-01-01T01:00:00Z"})), EventSequence(6))?;
    assert_eq!(proj.updated_at, "2026-01-01T01:00:00Z");

    let mut alloc = TurnItemPositionAllocator::new();
    let start_ord = alloc.normalize("item-start", Some(RunOrdinal(2)), PositionPlacement::RunStart, false);
    assert_eq!(start_ord, 2_000_000);
    let append_ord = alloc.normalize("item-next", Some(RunOrdinal(2)), PositionPlacement::Append, false);
    assert_eq!(append_ord, 2_000_001);
    // Pending steer keeps existing ordinal across run boundary, then relocates once non-pending.
    let kept = alloc.normalize("item-next", Some(RunOrdinal(3)), PositionPlacement::Append, true);
    assert_eq!(kept, 2_000_001);
    let moved = alloc.normalize("item-next", Some(RunOrdinal(3)), PositionPlacement::Append, false);
    assert_eq!(moved, 3_000_001);
    Ok(())
}
