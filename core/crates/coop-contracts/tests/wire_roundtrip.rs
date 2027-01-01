use coop_contracts::generated::http_routes::{
    HTTP_ROUTES, MOBILE_ACCESS_CONTROL_PATH, MOBILE_DELEGATION_PATH, MOBILE_FILES_PATH,
};
use coop_contracts::generated::ipc_channels::{
    ALL_DESKTOP_IPC_CHANNELS, SSH_PASSWORD_PROMPT_CANCELLED_RESULT,
};
use coop_contracts::generated::ws_methods::{
    ALL_WS_METHODS, client_guarded_rpc_scope, paired_phone_rpc_scope,
};
use coop_contracts::generated::{
    DOMAIN_EVENT_TYPES, INTERNAL_COMMAND_TYPES, PUBLIC_COMMAND_TYPES, TURN_ITEM_TYPES,
};
use coop_contracts::{
    ContractsError, EffectCause, EffectExit, EffectFailureReason, EffectOption, FramePartJoiner,
    MobileFileRequest, OrchestrationCommand, OrchestrationDomainEvent, RpcClientFrame,
    RpcServerFrame, SOCKET_FRAME_PART_BYTES, SOCKET_FRAME_PART_PREFIX, SOCKET_HEARTBEAT_FRAME,
    ShellStreamItem, ThreadStreamItem, TurnItem, decode_with_id_table,
    deserialize_forward_compatible_vec, encode_with_id_table, expand_record_ids,
    is_known_server_command, is_public_ws_command, split_socket_frame_parts,
};
use serde::Deserialize;
use serde_json::{Value, json};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn interrupt_result_sources_are_optional_and_typed() -> TestResult {
    use coop_contracts::InterruptSource;
    let legacy = json!({"type":"run_interrupt_result", "message":"old"});
    let historical: TurnItem = serde_json::from_value(legacy.clone())?;
    assert!(matches!(
        historical,
        TurnItem::RunInterruptResult {
            interrupt_source: None,
            ..
        }
    ));
    assert_eq!(serde_json::to_value(historical)?, legacy);
    for (source, name) in [
        (InterruptSource::User, "user"),
        (InterruptSource::ParentCancel, "parent_cancel"),
        (InterruptSource::BudgetGuard, "budget_guard"),
        (InterruptSource::System, "system"),
    ] {
        let item = json!({"type":"run_interrupt_result","message":"","interruptSource":name});
        let decoded: TurnItem = serde_json::from_value(item.clone())?;
        assert!(matches!(decoded, TurnItem::RunInterruptResult {
            interrupt_source: Some(actual), ..
        } if actual == source));
        assert_eq!(serde_json::to_value(decoded)?, item);
    }
    let invalid = json!({"type":"run_interrupt_result","interruptSource":"unknown"});
    assert!(serde_json::from_value::<TurnItem>(invalid).is_err());
    Ok(())
}

#[test]
fn generated_contract_counts_match_baseline() {
    assert_eq!(ALL_WS_METHODS.len(), 221);
    for method in ["preview.pickElement", "preview.cancelPickElement"] {
        assert_eq!(client_guarded_rpc_scope(method), Some("preview:operate"));
    }
    let notifications = [
        "desktop:native-resume",
        "desktop:window-hidden-state",
        "desktop:show-thread-notification",
        "desktop:dismiss-thread-notification",
        "desktop:thread-notification-activated",
        "desktop:thread-notification-failed",
    ];
    assert_eq!(ALL_DESKTOP_IPC_CHANNELS.len(), 136 + notifications.len());
    for channel in notifications {
        assert_eq!(
            ALL_DESKTOP_IPC_CHANNELS.iter().filter(|&&id| id == channel).count(),
            1,
            "{channel}"
        );
    }
    assert_eq!(SSH_PASSWORD_PROMPT_CANCELLED_RESULT, "ssh-password-prompt-cancelled");
    assert_eq!(HTTP_ROUTES.len(), 40);
    assert_eq!(MOBILE_ACCESS_CONTROL_PATH, "/api/desktop/mobile-access");
    assert_eq!(MOBILE_FILES_PATH, "/api/mobile/files");
    assert_eq!(MOBILE_DELEGATION_PATH, "/api/mobile/api-delegation");
    assert_eq!(TURN_ITEM_TYPES.len(), 28);
    assert_eq!(DOMAIN_EVENT_TYPES.len(), 48);
    assert_eq!(PUBLIC_COMMAND_TYPES.len(), 59);
    assert_eq!(INTERNAL_COMMAND_TYPES.len(), 18);
    assert!(client_guarded_rpc_scope("orchestration.stopWorkflow").is_some());
    assert!(client_guarded_rpc_scope("server.probe").is_none());
    assert_eq!(paired_phone_rpc_scope("filesystem.browse"), None);
    for method in ["filesystem.browse", "filesystem.getMetadata", "projects.readFile", "projects.listEntries"] {
        assert_eq!(client_guarded_rpc_scope(method), Some("filesystem:read"), "{method}");
    }
    assert_eq!(client_guarded_rpc_scope("projects.writeFile"), Some("filesystem:write"));
    assert_eq!(paired_phone_rpc_scope("server.probe"), None);
}

#[test]
fn rpc_envelopes_and_effect_v4_exit_failure_roundtrip() -> TestResult {
    let req = RpcClientFrame::Request {
        id: String::from("req_1"),
        tag: String::from("orchestration.subscribeThread"),
        payload: json!({ "threadId": "t1" }),
        headers: vec![(String::from("x-test"), String::from("1"))],
    };
    let req_json = serde_json::to_string(&req)?;
    assert_eq!(serde_json::from_str::<RpcClientFrame>(&req_json)?, req);

    for frame in [
        RpcClientFrame::Ack { request_id: String::from("r1") },
        RpcClientFrame::Interrupt { request_id: String::from("r1") },
        RpcClientFrame::Ping,
        RpcClientFrame::Eof,
    ] {
        let encoded = serde_json::to_string(&frame)?;
        assert_eq!(serde_json::from_str::<RpcClientFrame>(&encoded)?, frame);
    }

    let exit_frame: RpcServerFrame = RpcServerFrame::Exit {
        request_id: String::from("req_1"),
        exit: EffectExit::Failure {
            cause: EffectCause {
                reasons: vec![
                    EffectFailureReason::Fail { error: json!({ "_tag": "Denied" }) },
                    EffectFailureReason::Die { defect: json!("boom") },
                    EffectFailureReason::Interrupt { fiber_id: Some(42) },
                ],
            },
        },
    };
    let exit_json = serde_json::to_string(&exit_frame)?;
    let exit_val: Value = serde_json::from_str(&exit_json)?;
    assert!(exit_val["exit"]["cause"]["reasons"].is_array());
    assert_eq!(serde_json::from_str::<RpcServerFrame>(&exit_json)?, exit_frame);

    let ok_void: EffectExit<String, String> = EffectExit::success_void();
    let ok_void_json = serde_json::to_string(&ok_void)?;
    assert_eq!(ok_void_json, r#"{"_tag":"Success"}"#);
    assert_eq!(serde_json::from_str::<EffectExit<String, String>>(&ok_void_json)?, ok_void);
    assert!(ok_void.is_success());
    Ok(())
}

#[test]
fn effect_option_and_forward_compatible_vec_roundtrip() -> TestResult {
    let some: EffectOption<i32> = Some(7).into();
    let none: EffectOption<i32> = None.into();
    assert_eq!(serde_json::to_string(&some)?, r#"{"_tag":"Some","value":7}"#);
    assert_eq!(serde_json::to_string(&none)?, r#"{"_tag":"None"}"#);
    assert_eq!(serde_json::from_str::<EffectOption<i32>>(r#"{"_tag":"Some","value":7}"#)?, some);
    assert_eq!(serde_json::from_str::<EffectOption<i32>>(r#"{"_tag":"None"}"#)?, none);
    assert_eq!(Option::<i32>::from(some), Some(7));
    assert_eq!(Option::<i32>::from(none), None);

    #[derive(Debug, PartialEq, Deserialize)]
    struct Item {
        id: String,
    }
    #[derive(Debug, PartialEq, Deserialize)]
    struct Wrapper {
        #[serde(deserialize_with = "deserialize_forward_compatible_vec")]
        items: Vec<Item>,
    }
    let decoded: Wrapper = serde_json::from_value(json!({
        "items": [
            { "id": "ok1" },
            null,
            { "wrong": 123 },
            "bad",
            { "id": "ok2" }
        ]
    }))?;
    assert_eq!(decoded.items, vec![Item { id: String::from("ok1") }, Item { id: String::from("ok2") }]);
    Ok(())
}

#[test]
fn socket_parts_preserve_utf8_at_exact_and_tiny_boundaries() {
    for (text, budget) in [("", 0), ("abc", 3), ("文件", 4), ("😀x", 1), ("a😀b", 5)] {
        let parts = split_socket_frame_parts(text, budget);
        let (last, chunks) = parts.split_last().unwrap_or_else(|| panic!("no final frame"));
        let mut joiner = FramePartJoiner::new();
        for chunk in chunks {
            assert!(chunk.starts_with(SOCKET_FRAME_PART_PREFIX));
            assert_eq!(joiner.push(chunk), SOCKET_HEARTBEAT_FRAME);
        }
        assert_eq!(joiner.push(last), text);
        assert!(!joiner.is_pending());
    }
}

#[test]
fn socket_frame_splitter_48kib_and_joiner_with_synthetic_pong() {
    let unit = "a🚀b";
    let frame = unit.repeat((SOCKET_FRAME_PART_BYTES / unit.len()) + 500);
    assert!(frame.len() > SOCKET_FRAME_PART_BYTES);
    let parts = split_socket_frame_parts(&frame, SOCKET_FRAME_PART_BYTES);
    assert!(parts.len() >= 2);
    for part in &parts[..parts.len() - 1] {
        assert!(part.starts_with(SOCKET_FRAME_PART_PREFIX));
        assert!(part.len() <= SOCKET_FRAME_PART_BYTES);
    }
    let Some(last) = parts.last() else {
        panic!("expected non-empty parts");
    };
    assert!(!last.starts_with(SOCKET_FRAME_PART_PREFIX));

    let mut joiner = FramePartJoiner::new();
    for part in &parts[..parts.len() - 1] {
        assert_eq!(joiner.push(part), SOCKET_HEARTBEAT_FRAME);
        assert!(joiner.is_pending());
    }
    assert_eq!(joiner.push(last), frame);
    assert!(!joiner.is_pending());
    assert_eq!(joiner.push(r#"{"_tag":"Ping"}"#), r#"{"_tag":"Ping"}"#);
}

#[test]
fn id_table_interns_strings_numbers_and_one_level_item() -> TestResult {
    let original = json!({
        "idTable": true,
        "projection": {
            "thread": { "id": "thr_1", "legacyId": 3, "otherId": "3", "nested": { "id": "keep_me" } },
            "turnItems": [
                {
                    "id": "row_1",
                    "sourceThreadId": "thr_1",
                    "attachmentIds": ["att_1", 3],
                    "item": { "id": "itm_1", "threadId": "thr_1", "deep": { "id": "untouched" } }
                }
            ]
        }
    });
    let mut encoded = encode_with_id_table(&original, Some("projection"));
    assert!(encoded.get("idTable").is_none());
    let ids_len = encoded["ids"].as_array().map(Vec::len).unwrap_or(0);
    assert!(ids_len >= 5);
    assert_eq!(encoded["projection"]["thread"]["nested"]["id"], "keep_me");
    assert_eq!(encoded["projection"]["turnItems"][0]["item"]["deep"]["id"], "untouched");

    decode_with_id_table(&mut encoded, Some("projection"))?;
    assert!(encoded.get("ids").is_none());
    assert_eq!(encoded["projection"], original["projection"]);

    // Top-level container mode (`HistoryPage`: container_key = None)
    let page = json!({
        "idTable": true,
        "rows": [{ "id": "r1", "threadId": "t1" }]
    });
    let mut page_enc = encode_with_id_table(&page, None);
    decode_with_id_table(&mut page_enc, None)?;
    assert_eq!(page_enc["rows"], page["rows"]);

    // Out-of-bounds, negative, and non-integer indices must error
    let Some(bad) = json!({ "rows": [{ "id": 99 }] }).as_object().cloned() else {
        panic!("expected object");
    };
    let mut bad_mut = bad;
    assert!(matches!(expand_record_ids(&mut bad_mut, &[json!("a")]), Err(ContractsError::IdTableOutOfBounds { .. })));
    let Some(neg) = json!({ "rows": [{ "id": -1 }] }).as_object().cloned() else {
        panic!("expected object");
    };
    let mut neg_mut = neg;
    assert!(matches!(expand_record_ids(&mut neg_mut, &[json!("a")]), Err(ContractsError::IdTableOutOfBounds { .. })));
    Ok(())
}

#[test]
fn turn_items_domain_events_commands_streams_and_mobile_requests() -> TestResult {
    for tag in TURN_ITEM_TYPES {
        let input = json!({
            "type": tag,
            "id": "i1",
            "textOmitted": true,
            "outputOmitted": false
        });
        let item: TurnItem = serde_json::from_value(input.clone())?;
        assert_eq!(item.type_tag(), *tag);
        assert_eq!(item.deduped_markers().text_omitted, Some(true));
        assert_eq!(serde_json::to_value(&item)?, input);
    }

    let ev_json = json!({
        "id": "ev1",
        "threadId": "t1",
        "occurredAt": "2026-12-20T00:00:00.000Z",
        "type": "turn-item.updated",
        "payload": { "id": "i1" }
    });
    let ev: OrchestrationDomainEvent = serde_json::from_value(ev_json.clone())?;
    assert!(ev.is_known_type());
    assert_eq!(serde_json::to_value(&ev)?, ev_json);

    let unknown_ev: OrchestrationDomainEvent = serde_json::from_value(json!({
        "id": "ev2",
        "threadId": "t1",
        "occurredAt": "2026-12-20T00:00:00.000Z",
        "type": "future.event",
        "payload": { "x": 1 }
    }))?;
    assert!(!unknown_ev.is_known_type());

    for cmd_type in PUBLIC_COMMAND_TYPES {
        let cmd: OrchestrationCommand = serde_json::from_value(json!({ "type": cmd_type, "commandId": "c1" }))?;
        assert!(cmd.is_public_ws_command());
        assert!(is_public_ws_command(cmd_type));
        assert!(is_known_server_command(cmd_type));
    }
    for cmd_type in INTERNAL_COMMAND_TYPES {
        let cmd: OrchestrationCommand = serde_json::from_value(json!({ "type": cmd_type, "commandId": "c1" }))?;
        assert!(!cmd.is_public_ws_command());
        assert!(cmd.is_internal_command());
        assert!(is_known_server_command(cmd_type));
    }

    for shell_json in [
        json!({ "kind": "synchronized" }),
        json!({ "kind": "snapshot-required" }),
        json!({ "kind": "snapshot", "snapshot": {}, "resolvedRepositoryIdentityRoots": ["/r"] }),
        json!({ "kind": "project.updated", "sequence": 1, "project": {} }),
        json!({ "kind": "project.removed", "sequence": 2, "projectId": "p1" }),
        json!({ "kind": "thread.updated", "sequence": 3, "location": "active", "thread": {} }),
        json!({ "kind": "thread.removed", "sequence": 4, "location": "archive", "threadId": "t1" }),
    ] {
        let item: ShellStreamItem = serde_json::from_value(shell_json.clone())?;
        assert_eq!(serde_json::to_value(&item)?, shell_json);
    }

    for ts_json in [
        json!({ "kind": "synchronized" }),
        json!({ "kind": "snapshot", "snapshotSequence": 5, "projection": {}, "turnItemsOmitLocalVisible": true }),
        json!({ "kind": "event", "sequence": 6, "event": ev_json }),
        json!({ "kind": "unknown-event", "sequence": 7, "eventType": "future.event" }),
    ] {
        let item: ThreadStreamItem = serde_json::from_value(ts_json.clone())?;
        assert_eq!(serde_json::to_value(&item)?, ts_json);
    }

    for req_json in [
        json!({ "action": "roots" }),
        json!({ "action": "locate", "path": "src/lib.rs" }),
        json!({ "action": "list", "root": "proj", "path": "." }),
        json!({ "action": "read", "root": "proj", "path": "a.txt" }),
        json!({ "action": "stat", "root": "proj", "path": "a.txt" }),
        json!({ "action": "chunk", "root": "proj", "path": "a.txt", "offset": 0, "length": 1_048_576, "revision": "rev1" }),
    ] {
        let req: MobileFileRequest = serde_json::from_value(req_json.clone())?;
        req.validate()?;
        assert_eq!(serde_json::to_value(&req)?, req_json);
    }
    let bad_zero: MobileFileRequest = serde_json::from_value(json!({ "action": "chunk", "offset": 0, "length": 0, "revision": "r1" }))?;
    assert!(matches!(bad_zero.validate(), Err(ContractsError::InvalidMobileFileRequest { .. })));
    let bad_over: MobileFileRequest = serde_json::from_value(json!({ "action": "chunk", "offset": 0, "length": 1_048_577, "revision": "r1" }))?;
    assert!(matches!(bad_over.validate(), Err(ContractsError::InvalidMobileFileRequest { .. })));
    Ok(())
}
