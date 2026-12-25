use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_orchestrator::{
    COALESCE_WINDOW_MS, HistoryPagePolicy, LIVE_DEDUPE_MEMORY, LiveBodyDeduper, LiveEventCoalescer,
    MAX_DETAIL_STRING_BYTES, MAX_DYNAMIC_VALUE_BYTES, MAX_WIRE_CHECKPOINT_FILES,
    NEWEST_SETTLED_KEPT, ProjectedTurnItem, SequencedLiveEvent, ShellResumeInput, ShellResumePlan,
    ShellThreadSummary, ShellTrimOptions, THREAD_HISTORY_INLINE_WORK_ITEM_LIMIT,
    THREAD_RESUME_MAX_REPLAY_EVENTS, ThreadHistoryCursor, ThreadProjection, ThreadResumeInput,
    ThreadResumePlan, ThreadSnapshotReason, UnchangedShellSkipper, WireProjector,
    decode_thread_history_cursor, encode_thread_history_cursor, fold_deferred_work_groups,
    is_fork_history_replacement_event, plan_shell_resume, plan_thread_resume, project_for_wire,
    select_history_page,
    trim_shell_threads,
};
use serde_json::{Value, json};

fn domain_ev(id: &str, event_type: &str, run_id: Option<&str>, payload: Value) -> OrchestrationDomainEvent {
    OrchestrationDomainEvent {
        base: EventBase {
            id: id.to_owned(),
            thread_id: String::from("t1"),
            run_id: run_id.map(str::to_owned),
            node_id: None,
            driver: None,
            provider_instance_id: None,
            raw_event_id: None,
            occurred_at: String::from("2026-01-01T00:00:00Z"),
        },
        event_type: event_type.to_owned(),
        payload,
    }
}

#[test]
fn wire_projection_enforces_caps_stripping_and_on_demand_details() {
    let mut proj = ThreadProjection::empty("t1");
    let files: Vec<Value> = (0..250)
        .map(|i| json!({"path": format!("f{i}.rs"), "additions": 2, "deletions": 1}))
        .collect();
    proj.checkpoints.push(json!({"id":"cp1","files":files}));
    proj.context_handoffs.push(json!({"id":"h1","summaryText":"secret","history":["a"],"delivery":{"x":1}}));

    let long_detail = "x".repeat(MAX_DETAIL_STRING_BYTES + 1_000);
    let big_input = "a".repeat(MAX_DYNAMIC_VALUE_BYTES + 1_000);
    proj.turn_items = vec![
        json!({"id":"cmd1","type":"command_execution","status":"completed","exitCode":0,"output":"error: harmless grep match"}),
        json!({"id":"cmd2","type":"command_execution","status":"completed","output":"fatal: boom"}),
        json!({"id":"fc-ok","type":"file_change","status":"completed","oldStr":"a","newStr":"b","diffStr":"diff"}),
        json!({"id":"fc-fail","type":"file_change","status":"failed","oldStr":"a","newStr":"b","diffStr":long_detail}),
        json!({"id":"ho1","type":"handoff","summary":"drop me"}),
        json!({"id":"sub1","type":"subagent","prompt":long_detail,"progress":long_detail,"result":long_detail}),
        json!({"id":"dt1","type":"dynamic_tool","input":big_input,"output":{"ok":true}}),
    ];

    let slim = project_for_wire(&proj);
    assert_eq!(slim.checkpoints[0]["files"].as_array().map(Vec::len), Some(MAX_WIRE_CHECKPOINT_FILES));
    assert_eq!(slim.checkpoints[0]["filesTotal"], json!({"count":250,"additions":500,"deletions":250}));
    assert_eq!(slim.context_handoffs[0]["summaryText"], json!(""));
    assert!(slim.context_handoffs[0].get("history").is_none());

    // cmd1 has exitCode 0 -> must NOT set outputIndicatesFailure despite "error:" in output.
    assert!(slim.turn_items[0].get("output").is_none());
    assert!(slim.turn_items[0].get("outputIndicatesFailure").is_none());
    assert_eq!(slim.turn_items[0]["outputOmitted"], json!(true));
    // cmd2 has no exitCode and fatal output -> sets outputIndicatesFailure.
    assert_eq!(slim.turn_items[1]["outputIndicatesFailure"], json!(true));
    // file_change strips diffStr on success, keeps bounded diffStr on failure.
    assert!(slim.turn_items[2].get("diffStr").is_none());
    assert!(slim.turn_items[3]["diffStr"].as_str().is_some_and(|s| s.len() <= MAX_DETAIL_STRING_BYTES));
    // handoff strips summary.
    assert!(slim.turn_items[4].get("summary").is_none());
    // subagent prompt bounded to 32 KiB.
    assert!(slim.turn_items[5]["prompt"].as_str().is_some_and(|s| s.len() <= MAX_DETAIL_STRING_BYTES));
    // dynamic_tool >16 KiB input summarized, output stripped with outputOmitted.
    assert_eq!(slim.turn_items[6]["input"]["truncated"], json!(true));
    assert_eq!(slim.turn_items[6]["outputOmitted"], json!(true));

    // On-demand detail strips base64 image data while preserving {type:"image", mimeType}.
    let detail = WireProjector::project_turn_item_for_detail(&json!({
        "id": "dt2",
        "type": "dynamic_tool",
        "output": [{"type":"image","mimeType":"image/png","data":"BASE64..."}]
    }));
    assert_eq!(detail["output"][0], json!({"type":"image","mimeType":"image/png"}));
}

#[test]
fn live_body_deduper_and_50ms_coalescer_ordering_guard() {
    let mut deduper = LiveBodyDeduper::new();
    for i in 0..(LIVE_DEDUPE_MEMORY + 5) {
        let _ = deduper.dedupe_live_event(&domain_ev(&format!("m{i}"), "message.updated", None, json!({"id":format!("msg-{i}"),"text":format!("body-{i}")})));
    }
    assert_eq!(deduper.tracked_counts().0, LIVE_DEDUPE_MEMORY);

    let deduped = deduper.dedupe_live_event(&domain_ev("ti1", "turn-item.updated", None, json!({"id":"ti1","type":"assistant_message","messageId":"msg-36","text":"body-36"})));
    assert_eq!(deduped.payload["textOmitted"], json!(true));
    assert_eq!(deduped.payload["text"], json!(""));

    // Inherited row is NEVER deduped.
    let inherited = deduper.dedupe_live_event(&domain_ev("ti2", "turn-item.updated", None, json!({"id":"ti2","visibility":"inherited","sourceThreadId":"other","type":"assistant_message","messageId":"msg-36","text":"body-36"})));
    assert_eq!(inherited.payload["text"], json!("body-36"));

    // 50ms coalescer merges paired message.updated + turn-item.updated, clears on identity switch.
    let mut coal = LiveEventCoalescer::new();
    assert!(coal.push(SequencedLiveEvent { sequence: 1, received_at_ms: 100, event: domain_ev("e1", "message.updated", Some("r1"), json!({"id":"m1","role":"assistant","streaming":true,"text":"h"})) }).is_empty());
    assert!(coal.push(SequencedLiveEvent { sequence: 2, received_at_ms: 110, event: domain_ev("e2", "turn-item.updated", Some("r1"), json!({"id":"ti1","type":"assistant_message","status":"running","streaming":true,"text":"h"})) }).is_empty());
    assert!(coal.push(SequencedLiveEvent { sequence: 3, received_at_ms: 120, event: domain_ev("e3", "message.updated", Some("r1"), json!({"id":"m1","role":"assistant","streaming":true,"text":"hello"})) }).is_empty());
    let flushed = coal.flush_if_due(100 + COALESCE_WINDOW_MS);
    assert_eq!(flushed.len(), 2);
    assert_eq!(flushed[0].event.payload["text"], json!("hello"));
}

#[test]
fn thread_and_shell_resume_planners_and_trimming() {
    let base = ThreadResumeInput {
        after_sequence: 10,
        high_water: 20,
        pruned_through_before: 5,
        pruned_through_after: 5,
        event_count: 10,
        raw_payload_bytes: 1_024,
        post_coalesce_encoded_bytes: 1_024,
        has_create_event: false,
        has_existing_shell: true,
        has_fork_history_replacement: false,
    };
    assert_eq!(plan_thread_resume(&base), ThreadResumePlan::ReplayEvents);
    assert_eq!(
        plan_thread_resume(&ThreadResumeInput { event_count: THREAD_RESUME_MAX_REPLAY_EVENTS + 1, ..base.clone() }),
        ThreadResumePlan::Snapshot(ThreadSnapshotReason::ReplayEventCountExceeded)
    );
    assert_eq!(
        plan_thread_resume(&ThreadResumeInput { pruned_through_after: 15, ..base.clone() }),
        ThreadResumePlan::Snapshot(ThreadSnapshotReason::PrunedAfterRead)
    );
    assert!(is_fork_history_replacement_event(&domain_ev(
        "[\"t1\",\"history\"]",
        "thread.metadata-updated",
        None,
        json!({"forkHistoryAttachmentIds": ["att-1"]}),
    )));

    assert_eq!(
        plan_shell_resume(&ShellResumeInput {
            after_sequence: 100,
            high_water: 500,
            pruned_through: 50,
            raw_payload_bytes: 1_000,
            change_log_covers_after_sequence: true,
            changed_aggregate_count: 5,
            http_snapshot_fallback: true,
        }),
        ShellResumePlan::Events
    );
    assert_eq!(
        plan_shell_resume(&ShellResumeInput {
            after_sequence: 0,
            high_water: 5_000,
            pruned_through: 0,
            raw_payload_bytes: 1_000,
            change_log_covers_after_sequence: true,
            changed_aggregate_count: 10,
            http_snapshot_fallback: true,
        }),
        ShellResumePlan::Changes
    );
    assert_eq!(
        plan_shell_resume(&ShellResumeInput {
            after_sequence: 0,
            high_water: 5_000,
            pruned_through: 0,
            raw_payload_bytes: 1_000,
            change_log_covers_after_sequence: false,
            changed_aggregate_count: 99,
            http_snapshot_fallback: true,
        }),
        ShellResumePlan::SnapshotRequired
    );

    let mut threads: Vec<ShellThreadSummary> = (0..30)
        .map(|i| ShellThreadSummary {
            id: format!("settled-{i}"),
            project_id: Some(String::from("p1")),
            parent_thread_id: None,
            is_subagent: false,
            is_live: false,
            is_settled: true,
            is_pinned: false,
            is_active_snoozed: false,
            updated_at: format!("2026-01-{:02}T00:00:00Z", (i % 28) + 1),
        })
        .collect();
    threads.push(ShellThreadSummary {
        id: String::from("idle-sub"),
        project_id: Some(String::from("p1")),
        parent_thread_id: Some(String::from("settled-0")),
        is_subagent: true,
        is_live: false,
        is_settled: false,
        is_pinned: false,
        is_active_snoozed: false,
        updated_at: String::from("2026-01-20T00:00:00Z"),
    });
    let trimmed = trim_shell_threads(
        &threads,
        &ShellTrimOptions {
            omit_idle_subagents: true,
            omit_older_settled: true,
            newest_settled_kept: None,
            as_of_sequence: 42,
            ..Default::default()
        },
    );
    assert!(!trimmed.kept.iter().any(|t| t.id == "idle-sub"));
    // 25 newest settled + settled-0 protected as parent of hidden child = 26 kept, 4 omitted.
    assert_eq!(trimmed.kept.len(), NEWEST_SETTLED_KEPT + 1);
    assert_eq!(trimmed.older_settled.as_ref().map(|s| s.total_count), Some(4));

    // 5s unchanged shell skip ignores updatedAt, bypasses on acknowledges_command.
    let mut skipper = UnchangedShellSkipper::new();
    assert!(!skipper.should_skip("t1", &json!({"title":"A","updatedAt":"t1"}), 1_000, false));
    assert!(skipper.should_skip("t1", &json!({"title":"A","updatedAt":"t2"}), 4_000, false));
    assert!(!skipper.should_skip("t1", &json!({"title":"A","updatedAt":"t3"}), 4_500, true));
    assert!(!skipper.should_skip("t1", &json!({"title":"A","updatedAt":"t4"}), 10_000, false));
}

#[test]
fn history_cursors_deferred_work_folding_and_bounded_paging() -> Result<(), Box<dyn std::error::Error>> {
    let cursor = ThreadHistoryCursor {
        v: 1,
        seq: 99,
        st: String::from("t1"),
        si: String::from("item-5"),
        p: 5,
        inclusive: Some(true),
    };
    let encoded = encode_thread_history_cursor(&cursor)?;
    assert_eq!(decode_thread_history_cursor(&encoded)?, cursor);
    assert!(decode_thread_history_cursor("").is_err());
    assert!(decode_thread_history_cursor(&"a".repeat(5_000)).is_err());

    // 151 completed deferrable work items in one completed run fold onto first item.
    let rows: Vec<ProjectedTurnItem> = (0..=(THREAD_HISTORY_INLINE_WORK_ITEM_LIMIT))
        .map(|i| ProjectedTurnItem {
            position: i,
            visibility: String::from("local"),
            source_thread_id: String::from("t1"),
            source_item_id: format!("w-{i}"),
            item: json!({"id":format!("w-{i}"),"type":"command_execution","status":"completed","runId":"r1","runStatus":"completed","ordinal":i}),
        })
        .collect();
    let folded = fold_deferred_work_groups(&rows, 500)?;
    assert_eq!(folded.len(), 1);
    assert_eq!(folded[0].item["deferredWork"]["itemCount"], json!(151));
    let dw_cursor = folded[0].item["deferredWork"]["cursor"].as_str().unwrap_or("");
    assert_eq!(decode_thread_history_cursor(dw_cursor)?.inclusive, Some(true));

    // Bounded paging always admits >= 1 row even when oversized.
    let huge = vec![ProjectedTurnItem {
        position: 0,
        visibility: String::from("local"),
        source_thread_id: String::from("t1"),
        source_item_id: String::from("huge"),
        item: json!({"id":"huge","text":"x".repeat(2_000)}),
    }];
    let page = select_history_page(
        &huge,
        "t1",
        10,
        &HistoryPagePolicy { max_encoded_bytes: 100, bounded_snapshot_mode: true, ..Default::default() },
    )?;
    assert_eq!(page.items.len(), 1);
    assert!(!page.has_more_history);
    Ok(())
}
