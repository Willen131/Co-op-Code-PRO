use super::*;
use coop_contracts::EventBase;
use serde_json::json;

#[test]
fn metadata_updates_typed_fields_without_shadowing_nulls_in_extra() {
    let mut state = ThreadProjection::empty("child");
    state
        .thread
        .extra
        .insert("activeProviderThreadId".into(), json!("old"));
    state
        .thread
        .extra
        .insert("lineage".into(), json!({"parentThreadId":"gone"}));
    state.thread.active_provider_thread_id = Some("prior".into());
    let patch = json!({
        "id":"child", "title":"retained", "projectId":"p", "providerInstanceId":"custom",
        "activeProviderThreadId":null, "modelSelection":{"model":"m"}, "tags":["tag"],
        "lineage":{"parentThreadId":null,"relationshipToParent":null,"rootThreadId":"child"},
        "unread":true, "pinnedAt":"now", "guestShare":null, "issues":[{"id":"issue"}],
        "pullRequests":[{"id":"pr"}], "branch":"feature"
    });
    assert!(apply_thread_event(
        &mut state,
        "thread.metadata-updated",
        &patch,
        "now"
    ));
    assert_eq!(
        state.thread.lineage.root_thread_id.as_deref(),
        Some("child")
    );
    assert_eq!(state.thread.active_provider_thread_id, None);
    assert_eq!(state.thread.provider_instance_id.as_deref(), Some("custom"));
    assert_eq!(state.thread.tags, ["tag"]);
    assert!(state.thread.unread);
    assert_eq!(state.thread.issues, [json!({"id":"issue"})]);
    assert_eq!(state.thread.pull_requests, [json!({"id":"pr"})]);
    assert_eq!(state.thread.extra.len(), 1);
    assert_eq!(state.thread.extra["branch"], "feature");
    assert!(
        state
            .thread
            .to_wire_value()
            .get("activeProviderThreadId")
            .is_none()
    );
}

#[test]
fn provider_rosters_keep_usage_until_reset_or_a_new_binding() -> Result<(), OrchestratorError> {
    let mut projection = ThreadProjection::empty("thread");
    let mut update = |seq, payload| {
        let event = OrchestrationDomainEvent {
            base: EventBase {
                id: format!("event-{seq}"),
                thread_id: "thread".into(),
                run_id: Some("run".into()),
                node_id: None,
                driver: Some("claudeAgent".into()),
                provider_instance_id: Some("work".into()),
                raw_event_id: None,
                occurred_at: "2026-12-27T00:00:00Z".into(),
            },
            event_type: "provider-thread.updated".into(),
            payload,
        };
        apply_event_to_projection(&mut projection, &event, EventSequence(seq))?;
        Ok::<_, OrchestratorError>(projection.provider_threads[0].clone())
    };
    let usage = json!({"usedTokens":1200,"maxTokens":8192,"cachedInputTokens":90});
    let mut frame = json!({"id":"pt","providerInstanceId":"work","driver":"claudeAgent",
        "pendingBackgroundTasks":[{"taskId":"task","runId":"run"}],"contextUsage":usage});
    assert_eq!(update(1, frame.clone())?["contextUsage"], usage);
    frame["contextUsage"] = Value::Null;
    frame["pendingBackgroundTasks"][0]["runId"] = json!("other-run");
    let roster = update(2, frame.clone())?;
    assert_eq!(roster["pendingBackgroundTasks"][0]["runId"], "run");
    assert_eq!(roster["contextUsage"], usage);
    frame["postCompactionPending"] = json!(true);
    assert_eq!(update(3, frame.clone())?["contextUsage"], Value::Null);
    frame["contextUsage"] = json!({"usedTokens":43});
    let refreshed = update(4, frame.clone())?;
    assert_eq!(refreshed["contextUsage"]["usedTokens"], 43);
    assert!(refreshed.get("postCompactionPending").is_none());
    let rebound = json!({"id":"pt","providerInstanceId":"personal","driver":"claudeAgent"});
    assert!(update(5, rebound)?.get("contextUsage").is_none());
    Ok(())
}

#[test]
fn sparse_turn_readings_keep_costs_and_measurements_until_compaction() {
    let prior = json!({
        "tokenUsage":{"usedTokens":42,"inputTokens":35,"outputTokens":7,"maxTokens":200},
        "turnTokenUsage":{"usageStatus":"partial","inputTokens":50,"otherUsage":{"inputTokens":6,"outputTokens":8}}
    });
    let patch = json!({
        "tokenUsage":{"estimated":true,"usedTokens":99,"inputTokens":90,"maxTokens":250},
        "turnTokenUsage":{"inputTokens":0,"outputTokens":12,"otherUsage":{"outputTokens":10}}
    });
    let merged = preserve_token_usage(Some(&prior), &patch);
    assert_eq!(
        merged["tokenUsage"],
        json!({"usedTokens":42,"inputTokens":35,"outputTokens":7,"maxTokens":250})
    );
    assert_eq!(
        merged["turnTokenUsage"],
        json!({"usageStatus":"partial","inputTokens":50,"outputTokens":12,"otherUsage":{"inputTokens":6,"outputTokens":10}})
    );
    let final_frame = preserve_token_usage(
        Some(&merged),
        &json!({"status":"interrupted","tokenUsage":{"usedTokens":0,"maxTokens":null}}),
    );
    assert_eq!(final_frame["tokenUsage"], merged["tokenUsage"]);
    assert_eq!(final_frame["turnTokenUsage"], merged["turnTokenUsage"]);

    let mut compacted = json!({"usedTokens":9,"estimated":true});
    merge_meter(&prior["tokenUsage"], &mut compacted, true);
    assert_eq!(
        compacted,
        json!({"usedTokens":9,"estimated":true,"maxTokens":200})
    );
}

#[test]
fn turn_timings_survive_fresh_context_and_sparse_terminal_updates() {
    let prior = json!({
        "id":"turn", "model":"m",
        "tokenUsage":{"model":"m","usedTokens":40,"inputTokens":35,"ttftMs":0,"outputDurationMs":82},
        "turnTokenUsage":{"ttftMs":0,"outputDurationMs":82}
    });
    let mut next = json!({
        "id":"turn", "model":"m",
        "tokenUsage":{"model":"m","usedTokens":52},
        "turnTokenUsage":{"ttftMs":11,"outputDurationMs":70}
    });
    let refreshed = preserve_token_usage(Some(&prior), &next);
    assert_eq!(
        refreshed["tokenUsage"],
        json!({"model":"m","usedTokens":52,"ttftMs":0,"outputDurationMs":82})
    );
    assert_eq!(refreshed["turnTokenUsage"], prior["turnTokenUsage"]);
    let terminal = preserve_token_usage(
        Some(&refreshed),
        &json!({"id":"turn","status":"completed","turnTokenUsage":{"outputDurationMs":120}}),
    );
    assert_eq!(terminal["tokenUsage"], refreshed["tokenUsage"]);
    assert_eq!(
        terminal["turnTokenUsage"],
        json!({"ttftMs":0,"outputDurationMs":120})
    );
    next["id"] = json!("next");
    assert_eq!(preserve_token_usage(Some(&prior), &next), next);
}

#[test]
fn timing_merge_ignores_invalid_values_and_respects_resets() {
    let invalid = json!({"ttftMs":-1,"outputDurationMs":1_u64 << 53});
    let prior = json!({"model":"m","usedTokens":10,"ttftMs":24,"outputDurationMs":60});
    let mut incoming = prior.clone();
    merge_meter(&invalid, &mut incoming, false);
    assert_eq!(incoming, prior);
    let mut sparse = invalid;
    merge_meter(&prior, &mut sparse, false);
    assert_eq!(sparse, prior);
    let mut estimate = json!({"estimated":true,"usedTokens":12,"ttftMs":0,"outputDurationMs":75});
    merge_meter(&prior, &mut estimate, false);
    assert_eq!(
        estimate,
        json!({"model":"m","usedTokens":10,"ttftMs":24,"outputDurationMs":75})
    );
    for (model, compacted) in [("other", false), ("m", true)] {
        let mut patch = json!({"model":model,"usedTokens":1});
        merge_meter(&prior, &mut patch, compacted);
        assert_eq!(patch, json!({"model":model,"usedTokens":1}));
    }
}

#[test]
fn context_refreshes_do_not_inherit_previous_turn_timings() {
    let prior = json!({"id":"pt","providerInstanceId":"work","driver":"codex","lastRunOrdinal":1,
        "contextUsage":{"model":"m","usedTokens":30,"maxTokens":200,"ttftMs":20,"outputDurationMs":200}});
    for reading in [
        json!({"model":"m","usedTokens":40}),
        json!({"usedTokens":40}),
        json!({"usedTokens":40,"estimated":true}),
        json!({"model":"m","usedTokens":40,"ttftMs":0,"outputDurationMs":5}),
    ] {
        let patch = json!({"id":"pt","providerInstanceId":"work","driver":"codex",
            "lastRunOrdinal":2,"contextUsage":reading});
        let merged = merge_provider_thread(Some(&prior), &patch, false);
        assert_eq!(merged["contextUsage"]["maxTokens"], 200);
        for key in ["ttftMs", "outputDurationMs"] {
            assert_eq!(merged["contextUsage"].get(key), reading.get(key));
        }
    }
}

#[test]
fn sparse_rosters_cannot_erase_the_window_or_cross_bindings() {
    let prior = json!({"id":"pt","driver":"codex","providerInstanceId":"a","contextUsage":{"usedTokens":87,"maxTokens":512}});
    let mut patch = json!({"id":"pt","driver":"codex","providerInstanceId":"a","contextUsage":{"usedTokens":0}});
    assert_eq!(
        merge_provider_thread(Some(&prior), &patch, false)["contextUsage"],
        prior["contextUsage"]
    );
    patch["providerInstanceId"] = json!("b");
    assert_eq!(
        merge_provider_thread(Some(&prior), &patch, false)["contextUsage"],
        patch["contextUsage"]
    );
}

#[test]
fn estimated_context_can_replace_measured_after_this_runs_compaction()
-> Result<(), OrchestratorError> {
    let mut projection = ThreadProjection::empty("thread");
    let mut event = OrchestrationDomainEvent {
        base: EventBase {
            id: "event-1".into(),
            thread_id: "thread".into(),
            run_id: Some("run".into()),
            node_id: None,
            driver: Some("codex".into()),
            provider_instance_id: Some("work".into()),
            raw_event_id: None,
            occurred_at: "2026-12-27T00:00:00Z".into(),
        },
        event_type: "provider-thread.updated".into(),
        payload: json!({"id":"pt","contextUsage":{"usedTokens":90,"maxTokens":100}}),
    };
    apply_event_to_projection(&mut projection, &event, EventSequence(1))?;
    for (sequence, run) in [(2, "older"), (4, "run")] {
        event.base.id = format!("event-{sequence}");
        event.event_type = "turn-item.updated".into();
        event.payload = json!({"id":run,"type":"compaction","runId":run,"status":"completed"});
        apply_event_to_projection(&mut projection, &event, EventSequence(sequence))?;
        event.base.id = format!("event-{}", sequence + 1);
        event.event_type = "provider-thread.updated".into();
        event.payload = json!({"id":"pt","contextUsage":{"usedTokens":15,"estimated":true}});
        apply_event_to_projection(&mut projection, &event, EventSequence(sequence + 1))?;
        let usage = &projection.provider_threads[0]["contextUsage"];
        assert_eq!(usage["usedTokens"], if run == "older" { 90 } else { 15 });
        assert_eq!(usage["maxTokens"], 100);
    }
    Ok(())
}
