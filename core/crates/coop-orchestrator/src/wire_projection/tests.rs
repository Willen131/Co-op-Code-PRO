use serde_json::{Value, json};

use super::{MAX_DYNAMIC_VALUE_BYTES, WireProjector};
use crate::projection::{ProjectedTurnItem, ThreadProjection};

#[test]
fn oversized_write_preserves_only_targets_and_summary() -> serde_json::Result<()> {
    let item = json!({
        "type": "dynamic_tool", "toolName": "mcp",
        "input": {
            "apiKey": "PRIVATE_KEY", "toolName": "write_file",
            "toolArguments": {
                "content": {"path": "fake.rs", "text": "PRIVATE_BODY".repeat(2000)},
                "file_path": "src/main.rs",
                "headers": {"authorization": "PRIVATE_TOKEN"}
            }
        },
        "output": "PRIVATE_OUTPUT"
    });
    let wire = WireProjector::project_turn_item_for_wire(&item);
    let input = &wire["input"];
    assert_eq!(input["toolName"], "write_file");
    assert_eq!(input["toolArguments"], json!({"file_path": "src/main.rs"}));
    assert_eq!(input["truncated"], true);
    assert!(
        input["summary"]
            .as_str()
            .is_some_and(|s| !s.is_empty() && s.chars().count() <= 160)
    );
    assert_eq!(wire["outputOmitted"], true);
    let encoded = serde_json::to_string(&wire)?;
    assert!(!encoded.contains("PRIVATE") && !encoded.contains("fake.rs"));
    assert_eq!(WireProjector::project_turn_item_for_wire(&wire), wire);
    Ok(())
}

#[test]
fn oversized_acp_locations_fit_the_encoded_input_budget() -> serde_json::Result<()> {
    let locations: Vec<_> = (0..200)
        .map(|i| json!({"path": format!(r"C:\{}界{i}.rs", "\\".repeat(500)), "line": 42, "text": "PRIVATE"}))
        .collect();
    let item = json!({
        "type": "dynamic_tool", "toolName": "other", "kind": "edit",
        "input": {"locations": locations, "rawInput": "PRIVATE".repeat(3000)}
    });
    let mut projection = ThreadProjection::empty("thread");
    projection.turn_items.push(item);
    let wire = WireProjector::project_for_wire(&projection);
    let input = &wire.turn_items[0]["input"];
    let encoded = serde_json::to_vec(input)?;
    assert!(encoded.len() <= MAX_DYNAMIC_VALUE_BYTES);
    assert_eq!(input["truncated"], true);
    for i in 0..2 {
        assert_eq!(input["locations"][i], json!({"path": locations[i]["path"]}));
    }
    assert!(!input.to_string().contains("PRIVATE"));
    Ok(())
}

#[test]
fn oversized_batch_preserves_move_and_delete_actions_without_replacement_text() {
    let operations = json!([
        {"op": "move", "path": "before", "to": "after"},
        {"op": "delete", "path": "obsolete"},
    ]);
    let item = json!({
        "type": "dynamic_tool", "toolName": "mcp__coop__coop_direct_edit",
        "input": {"operations": operations, "content": "PRIVATE".repeat(3000)}
    });
    let wire = WireProjector::project_turn_item_for_wire(&item);
    assert_eq!(wire["input"]["operations"], operations);
    assert!(!wire.to_string().contains("PRIVATE"));
    let replacement = json!({
        "type": "dynamic_tool", "toolName": "replace",
        "input": {"path": "a", "from": "PRIVATE", "to": "PRIVATE", "content": "x".repeat(17000)}
    });
    let wire = WireProjector::project_turn_item_for_wire(&replacement);
    assert_eq!(wire["input"]["path"], "a");
    assert!(!wire.to_string().contains("PRIVATE"));
}

#[test]
fn large_mcp_inputs_decode_only_argument_envelopes() {
    let arguments = json!({
        "edits": [{"path": "one.rs"}, {"path": "two.rs"}],
        "content": "PRIVATE".repeat(3000),
        "source": "PRIVATE_SOURCE",
        "uri": "https://user:PRIVATE@example.invalid/file"
    });
    let mut item = json!({
        "type": "dynamic_tool", "toolName": "tools/call",
        "input": {"rawInput": {"name": "apply_edits", "arguments": arguments.to_string()}}
    });
    let wire = WireProjector::project_turn_item_for_wire(&item);
    assert_eq!(wire["input"]["toolName"], "apply_edits");
    assert_eq!(
        wire["input"]["rawInput"]["arguments"]["edits"],
        arguments["edits"]
    );
    assert!(!wire.to_string().contains("PRIVATE"));

    for marker in [
        json!({"command": "view"}),
        json!({"kind": "read"}),
        json!({"sensitive": true}),
    ] {
        item["input"]["rawInput"]["arguments"] = marker;
        item["input"]["locations"] = json!([{"path": "PRIVATE.rs"}]);
        item["input"]["content"] = arguments["content"].clone();
        let wire = WireProjector::project_turn_item_for_wire(&item);
        assert_eq!(wire["input"]["truncated"], true);
        assert!(!wire.to_string().contains("PRIVATE"));
    }
}

#[test]
fn write_projection_uses_the_exact_json_threshold() -> serde_json::Result<()> {
    let mut item =
        json!({"type":"dynamic_tool","toolName":"Write","input":{"path":"a","content":""}});
    let remaining = MAX_DYNAMIC_VALUE_BYTES - serde_json::to_vec(&item["input"])?.len();
    item["input"]["content"] = json!("x".repeat(remaining));
    assert_eq!(
        serde_json::to_vec(&item["input"])?.len(),
        MAX_DYNAMIC_VALUE_BYTES
    );
    assert_eq!(WireProjector::project_turn_item_for_wire(&item), item);
    item["input"]["content"] = json!("x".repeat(remaining + 1));
    let wire = WireProjector::project_turn_item_for_wire(&item);
    assert_eq!(wire["input"]["path"], "a");
    assert!(wire["input"].get("content").is_none());
    assert_eq!(wire["input"]["truncated"], true);
    Ok(())
}

#[test]
fn context_transfer_keeps_only_safe_timing_measurements() {
    let project = |ttft: Value, output: Value| {
        let transfer = json!({"sourceTokenUsage":{
            "usedTokens":12, "updatedAt":"2026-12-01T00:00:00Z",
            "ttftMs":ttft, "outputDurationMs":output
        }});
        let wire = WireProjector::project_context_transfer_for_wire(&transfer);
        assert_eq!(
            WireProjector::project_context_transfer_for_wire(&wire),
            wire
        );
        wire["sourceTokenUsage"].clone()
    };
    let max = (1_u64 << 53) - 1;
    let valid = project(json!(0), json!(max));
    assert_eq!(valid["ttftMs"], 0);
    assert_eq!(valid["outputDurationMs"], max);
    let zero = project(json!(max), json!(0));
    assert_eq!(zero["ttftMs"], max);
    assert!(zero.get("outputDurationMs").is_none());
    for invalid in [
        json!(-1),
        json!(0.5),
        json!(max + 1),
        json!("2"),
        Value::Null,
    ] {
        assert_eq!(
            project(invalid.clone(), invalid),
            json!({"usedTokens":12,"updatedAt":"2026-12-01T00:00:00Z"})
        );
    }
}

#[test]
fn heals_poisoned_context_transfer_rows_for_wire() {
    let poisoned_handoff_transfer = json!({
        "id": "transfer:handoff:c1",
        "type": "provider_handoff",
        "status": "consumed",
        "sourceThreadId": "thr-1",
        "targetThreadId": "thr-1",
        "targetRunId": "run-2",
        "sourceProviderInstanceId": "codex",
        "targetProviderInstanceId": "claudeAgent",
        "sourceTokenUsage": null,
        "resolution": { "strategy": "portable_context", "contextHandoffId": "ho-1" },
        "createdAt": "2026-12-01T00:00:00Z",
        "updatedAt": "2026-12-01T00:00:00Z",
        "consumedAt": "2026-12-01T00:00:00Z"
    });
    let healed = WireProjector::project_context_transfer_for_wire(&poisoned_handoff_transfer);
    assert_eq!(healed["sourcePoint"], json!({ "threadId": "thr-1" }));
    assert_eq!(healed["basePoint"], Value::Null);
    assert_eq!(healed["createdBy"], json!("user"));
    assert_eq!(healed["error"], Value::Null);
    assert!(healed.get("sourceTokenUsage").is_none());
    assert_eq!(WireProjector::project_context_transfer_for_wire(&healed), healed);

    let poisoned_delegation = json!({
        "id": "transfer:sub:1",
        "type": "subagent_spawn",
        "sourceThreadId": "parent-1",
        "targetThreadId": "child-1",
        "sourcePoint": {
            "threadId": "parent-1",
            "runId": null,
            "checkpointId": "",
            "providerThreadRef": { "driver": "codex", "nativeId": "nat-1", "strength": "strong", "fingerprint": null }
        },
        "basePoint": { "threadId": "", "runId": null },
        "createdBy": null,
        "status": "consumed",
        "createdAt": "2026-12-01T00:00:00Z",
        "updatedAt": "2026-12-01T00:00:00Z",
        "consumedAt": "2026-12-01T00:00:00Z"
    });
    let healed_sub = WireProjector::project_context_transfer_for_wire(&poisoned_delegation);
    assert_eq!(healed_sub["createdBy"], json!("agent"));
    assert!(healed_sub["sourcePoint"].get("runId").is_none());
    assert!(healed_sub["sourcePoint"].get("checkpointId").is_none());
    assert!(healed_sub["sourcePoint"]["providerThreadRef"].get("fingerprint").is_none());
    assert_eq!(healed_sub["basePoint"], json!({ "threadId": "parent-1" }));
    assert_eq!(healed_sub["error"], Value::Null);
    assert_eq!(healed_sub["resolution"], Value::Null);

    // Invalid actor like "provider" is not in OrchestrationV2Actor ("user"|"agent"|"system").
    let bad_actor = json!({
        "id": "transfer:bad-actor",
        "type": "fork",
        "sourceThreadId": "thr-a",
        "targetThreadId": "thr-b",
        "createdBy": "provider",
        "status": "pending",
        "createdAt": "2026-12-01T00:00:00Z",
        "updatedAt": "2026-12-01T00:00:00Z"
    });
    let healed_actor = WireProjector::project_context_transfer_for_wire(&bad_actor);
    assert_eq!(healed_actor["createdBy"], json!("user"));
    assert_eq!(healed_actor["consumedAt"], Value::Null);
}

#[test]
fn heals_legacy_recovery_context_handoff_and_turn_item() {
    let legacy_recovery_handoff = json!({
        "id": "handoff:recovery:abc",
        "threadId": "thr-1",
        "targetRunId": "run-3",
        "runId": "run-3",
        "nodeId": "node-3",
        "fromProviderThreadIds": ["pt-1"],
        "toProviderThreadId": "pt-2",
        "strategy": "full_thread_summary",
        "status": "applied",
        "sourceRunRange": { "fromOrdinal": 0, "toOrdinal": 2 },
        "selectedItems": [{ "role": "user", "text": "hi" }],
        "omittedItemCount": 0,
        "omittedItemIds": [],
        "delivery": null,
        "history": null,
        "detailInTurnItem": false,
        "summaryText": "recovered prompt",
        "payload": { "title": "Recovered context" },
        "createdAt": "2026-12-01T00:00:00Z",
        "updatedAt": "2026-12-01T00:00:00Z"
    });
    let healed = WireProjector::project_context_handoff_for_wire(&legacy_recovery_handoff);
    assert_eq!(healed["status"], json!("ready"));
    assert_eq!(healed["coveredRunOrdinals"], json!({ "from": 1, "to": 2 }));
    assert_eq!(healed["summaryMessageId"], Value::Null);
    assert_eq!(healed["summaryText"], json!(""));
    assert_eq!(healed["createdByProviderInstanceId"], Value::Null);
    assert_eq!(healed["fromProviderThreadIds"], json!(["pt-1"]));
    assert_eq!(healed["toProviderThreadId"], json!("pt-2"));
    for stripped in [
        "delivery",
        "history",
        "detailInTurnItem",
        "sourceRunRange",
        "selectedItems",
        "omittedItemCount",
        "omittedItemIds",
        "payload",
        "runId",
        "nodeId",
    ] {
        assert!(healed.get(stripped).is_none(), "key `{stripped}` must be stripped");
    }
    assert_eq!(WireProjector::project_context_handoff_for_wire(&healed), healed);

    let legacy_recovery_item = json!({
        "id": "handoff:recovery:abc",
        "type": "handoff",
        "threadId": "thr-1",
        "runId": "run-3",
        "nodeId": "node-3",
        "providerThreadId": "pt-2",
        "ordinal": 4,
        "status": "completed",
        "title": "Recovered context",
        "handoffId": "ho-legacy-1",
        "fromModelSelections": null,
        "toModel": null,
        "summary": "Recovered text",
        "startedAt": "2026-12-01T00:00:00Z",
        "completedAt": "2026-12-01T00:00:00Z",
        "updatedAt": "2026-12-01T00:00:00Z"
    });
    let wire_item = WireProjector::project_turn_item_for_wire(&legacy_recovery_item);
    assert_eq!(wire_item["contextHandoffId"], json!("ho-legacy-1"));
    assert!(wire_item.get("handoffId").is_none());
    assert_eq!(wire_item["fromProviderThreadIds"], json!([]));
    assert_eq!(wire_item["toProviderThreadId"], json!("pt-2"));
    assert_eq!(wire_item["fromProviderInstanceIds"], json!([]));
    assert_eq!(wire_item["toProviderInstanceId"], json!("recovered"));
    assert_eq!(wire_item["strategy"], json!("full_thread_summary"));
    assert!(wire_item.get("fromModelSelections").is_none());
    assert!(wire_item.get("toModel").is_none());
    assert!(wire_item.get("summary").is_none());

    let detail_item = WireProjector::project_turn_item_for_detail(&legacy_recovery_item);
    assert_eq!(detail_item["contextHandoffId"], json!("ho-legacy-1"));
    assert_eq!(detail_item["summary"], json!("Recovered text"));
    assert!(detail_item.get("toModel").is_none());
    assert!(detail_item.get("fromModelSelections").is_none());

    let mut null_summary = legacy_recovery_item.clone();
    null_summary["summary"] = Value::Null;
    let detail_null = WireProjector::project_turn_item_for_detail(&null_summary);
    assert!(detail_null.get("summary").is_none());

    let mut proj = ThreadProjection::empty("thr-1");
    proj.context_transfers.push(json!({
        "id": "transfer:1",
        "type": "provider_handoff",
        "sourceThreadId": "thr-1",
        "targetThreadId": "thr-1",
        "status": "consumed",
        "createdAt": "2026-12-01T00:00:00Z",
        "updatedAt": "2026-12-01T00:00:00Z",
        "consumedAt": "2026-12-01T00:00:00Z"
    }));
    proj.context_handoffs.push(legacy_recovery_handoff);
    proj.turn_items.push(legacy_recovery_item.clone());
    proj.visible_turn_items.push(ProjectedTurnItem {
        position: 0,
        visibility: String::from("local"),
        source_thread_id: String::from("thr-1"),
        source_item_id: String::from("handoff:recovery:abc"),
        item: legacy_recovery_item,
    });
    let slim = WireProjector::project_for_wire(&proj);
    assert_eq!(slim.context_transfers[0]["createdBy"], json!("user"));
    assert_eq!(slim.context_transfers[0]["sourcePoint"], json!({ "threadId": "thr-1" }));
    assert_eq!(slim.context_handoffs[0]["status"], json!("ready"));
    assert_eq!(slim.turn_items[0]["contextHandoffId"], json!("ho-legacy-1"));
    assert_eq!(slim.visible_turn_items[0].item["contextHandoffId"], json!("ho-legacy-1"));
}

#[test]
fn failure_scan_preserves_exit_precedence_and_drops_large_fields() {
    for marker in ["COMMAND failed", "Exit Code 2", "FATAL:", "Traceback (most recent call last)", "Error:"] {
        let mut item = json!({"type":"command_execution","output":format!("{}{marker}", "界".repeat(10000))});
        let wire = WireProjector::project_turn_item_for_wire(&item);
        assert_eq!(wire["outputIndicatesFailure"], true);
        assert!(wire.get("output").is_none());
        item["exitCode"] = json!(0);
        let ok = WireProjector::project_turn_item_for_wire(&item);
        assert!(ok.get("outputIndicatesFailure").is_none());
    }
    let tool = json!({"type":"dynamic_tool", "input":{"a":"界".repeat(20000)}, "output":"x".repeat(10000)});
    let wire = WireProjector::project_turn_item_for_wire(&tool);
    assert!(wire.get("output").is_none());
    assert_eq!(wire["input"]["truncated"], true);
}
