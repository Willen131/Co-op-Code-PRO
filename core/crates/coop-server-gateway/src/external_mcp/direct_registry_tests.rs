use super::*;
use coop_primitives::EventSequence;
use coop_server_runtime::event_sink::SequencedEvent;

fn session(run: &str) -> Arc<Session> {
    Arc::new(Session::new(
        "thread".into(),
        run.into(),
        "node".into(),
        "owner".into(),
        PathBuf::new(),
        RuntimeMode::Auto,
    ))
}

fn update(run: &str, status: &str) -> CommitCommandResult {
    let event = OrchestrationDomainEvent {
        base: EventBase {
            id: "event".into(),
            thread_id: "thread".into(),
            run_id: Some(run.into()),
            node_id: None,
            driver: None,
            provider_instance_id: None,
            raw_event_id: None,
            occurred_at: now(),
        },
        event_type: "run.updated".into(),
        payload: json!({"id":run,"status":status}),
    };
    CommitCommandResult {
        committed: true,
        result_sequence: EventSequence(1),
        events: vec![SequencedEvent {
            sequence: EventSequence(1),
            aggregate_kind: "thread".into(),
            stream_id: "thread".into(),
            stream_version: 1,
            command_id: None,
            event,
        }],
        cancelled_effect_ids: vec![],
        interrupted_runs: vec![],
    }
}

#[test]
fn delayed_terminal_event_and_finish_cannot_stop_resumed_run() -> Result<(), McpError> {
    let registry = DirectSessionRegistry::default();
    let old = session("old");
    let next = session("next");
    registry.try_insert(old.clone())?;
    let stop = update("old", "interrupted");
    registry.observe(&stop);
    assert!(old.cancel.is_cancelled());
    registry.try_insert(next.clone())?;

    registry.observe(&stop);
    registry.stop_session(&old);
    registry.observe(&update("next", "waiting"));
    registry.observe(&update("next", "running"));
    assert!(!next.cancel.is_cancelled());
    assert!(
        registry
            .owned_session("thread", "owner")
            .is_some_and(|s| Arc::ptr_eq(&s, &next))
    );
    registry.observe(&update("next", "completed"));
    assert!(next.cancel.is_cancelled());
    registry.check_vacant("thread")
}

#[tokio::test]
async fn resume_rechecks_vacancy_without_waiting_for_the_old_gate() -> Result<(), McpError> {
    let registry = DirectSessionRegistry::default();
    let old = session("old");
    let next = session("next");
    let command = old.cancel.child_token();
    let _gate = old.gate.lock().await;
    let _edits = registry.edits.lock().await;
    registry.check_vacant("thread")?;
    // Another registration wins between the preflight and insertion.
    registry.try_insert(old.clone())?;
    assert!(registry.check_vacant("thread").is_err());
    assert!(
        registry
            .try_insert(next.clone())
            .is_err_and(|e| e.to_string().contains("Retry later"))
    );
    registry.stop_session(&next);
    assert!(
        registry
            .owned_session("thread", "owner")
            .is_some_and(|s| Arc::ptr_eq(&s, &old))
    );
    assert!(!command.is_cancelled());

    registry.observe(&update("old", "cancelled"));
    assert!(command.is_cancelled());
    registry.try_insert(next.clone())?;
    assert!(!next.cancel.is_cancelled());
    Ok(())
}

#[test]
fn stop_matches_under_the_registry_lock() -> Result<(), McpError> {
    let registry = DirectSessionRegistry::default();
    let old = session("old");
    registry.try_insert(old.clone())?;
    registry.stop_if("thread", |s| {
        assert!(registry.sessions.try_lock().is_none());
        s.run == "old"
    });
    assert!(old.cancel.is_cancelled());
    registry.check_vacant("thread")
}
