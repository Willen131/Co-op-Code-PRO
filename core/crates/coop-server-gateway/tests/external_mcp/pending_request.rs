use super::TestResult;
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_server_gateway::ws_rpc_shell_store::ShellStore;
use coop_server_gateway::{format_unix_secs_rfc3339, random_hex, unix_now_secs};
use coop_server_runtime::CommitCommandInput;
use serde_json::{Value, json};
pub(super) async fn seed_pending_request(
    shell: &ShellStore,
    thread_id: &str,
    node_id: &str,
    request_id: &str,
    kind: &str,
    ordinal: i64,
) -> TestResult {
    let stamp = format_unix_secs_rfc3339(unix_now_secs());
    let nonce = format!("fixture:{}", random_hex(12));
    let is_question = kind == "user_input";
    let capability = if is_question {
        json!({ "type": "message" })
    } else {
        json!({ "type": "local_approval" })
    };
    let req = json!({
        "id": request_id, "nodeId": node_id, "providerTurnId": null, "nativeRequestRef": null,
        "kind": kind, "status": "pending", "responseCapability": capability,
        "createdAt": stamp, "resolvedAt": null
    });
    let item = if is_question {
        json!({
            "id": format!("item:{request_id}"), "threadId": thread_id, "runId": null,
            "nodeId": node_id, "providerThreadId": null, "providerTurnId": null,
            "nativeItemRef": null, "parentItemId": null, "title": null, "ordinal": ordinal,
            "type": "user_input_request", "status": "waiting", "requestId": request_id,
            "prompt": "Confirm next step",
            "questions": [{ "id": "q1", "header": "Confirm", "question": "Proceed?", "options": [], "required": true }],
            "startedAt": stamp, "completedAt": null, "updatedAt": stamp
        })
    } else {
        json!({
            "id": format!("item:{request_id}"), "threadId": thread_id, "runId": null,
            "nodeId": node_id, "providerThreadId": null, "providerTurnId": null,
            "nativeItemRef": null, "parentItemId": null, "title": null, "ordinal": ordinal,
            "type": "approval_request", "status": "waiting", "requestId": request_id,
            "requestKind": kind, "prompt": format!("Approve {kind}"),
            "startedAt": stamp, "completedAt": null, "updatedAt": stamp
        })
    };
    let make_ev = |idx: usize, ty: &str, payload: Value| OrchestrationDomainEvent {
        base: EventBase {
            id: format!("{nonce}:{idx}"),
            thread_id: thread_id.to_owned(),
            run_id: None,
            node_id: Some(node_id.to_owned()),
            driver: Some("codex".into()),
            provider_instance_id: Some("codex".into()),
            raw_event_id: None,
            occurred_at: stamp.clone(),
        },
        event_type: ty.into(),
        payload,
    };
    shell
        .event_sink()
        .commit_command(CommitCommandInput {
            command_id: nonce.clone(),
            command_type: "provider.event".into(),
            aggregate_kind: "thread".into(),
            aggregate_id: thread_id.to_owned(),
            occurred_at: stamp.clone(),
            actor_kind: "provider".into(),
            events: vec![
                make_ev(0, "runtime-request.updated", req),
                make_ev(1, "turn-item.updated", item),
            ],
            effects: vec![],
            cancel_outbox: None,
            barrier_threads: vec![],
        })
        .await?;
    Ok(())
}
