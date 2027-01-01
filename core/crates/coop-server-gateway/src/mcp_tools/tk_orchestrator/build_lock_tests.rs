use super::*;
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_server_runtime::{CommandOutputKey, CommitCommandInput};
use std::time::Instant;

#[tokio::test]
async fn delegated_build_lock_is_live_scoped_and_redacted() -> TestResult {
    let (_home, services, scope) = fixture_in(".tmp/output")?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    let child = spawn(shell, "parent", "building")?;
    let run = &shell.thread_projection(&child)?["runs"][0];
    let sink = shell.event_sink();
    let hub = sink.command_output_hub();
    let args = json!({"taskId":"node:delegated-task:building","timeoutMs":1});
    let publish = |id: &str, status: &str, time: &str| {
        let event = OrchestrationDomainEvent {
            base: EventBase {
                id: id.into(),
                thread_id: child.clone(),
                run_id: run["id"].as_str().map(String::from),
                node_id: run["rootNodeId"].as_str().map(String::from),
                driver: None,
                provider_instance_id: None,
                raw_event_id: None,
                occurred_at: time.into(),
            },
            event_type: "turn-item.updated".into(),
            payload: json!({
                "type":"command_execution", "id":"build", "threadId":child, "runId":run["id"],
                "nodeId":run["rootNodeId"], "status":status, "ordinal":3, "updatedAt":time,
                "input":"SECRET_COMMAND", "output":"Blocking waiting for fi"
            }),
        };
        sink.commit_command(CommitCommandInput {
            command_id: id.into(),
            command_type: "provider.event".into(),
            aggregate_kind: "thread".into(),
            aggregate_id: child.clone(),
            occurred_at: time.into(),
            actor_kind: "provider".into(),
            events: vec![event],
            effects: vec![],
            cancel_outbox: None,
            barrier_threads: vec![],
        })
    };
    let earlier = "2001-01-01T00:00:00Z";
    publish("started", "running", earlier).await?;
    let key = CommandOutputKey::new(&child, "build");
    hub.push_delta(
        key.clone(),
        "le lock on build directory token=SECRET_TOKEN\n",
        Instant::now(),
    );
    for operation in ["task_status", "task_wait"] {
        let state = execute(&services, &scope, operation, &args).await?;
        let progress = &state["progress"];
        assert_eq!(progress["activeToolCalls"], 1);
        assert!(required(progress, "lastActivityAt")? > earlier);
        assert_eq!(progress["waitingReason"], "build_lock");
        assert!(required(progress, "waitingDetail")?.len() <= 200);
        assert!(!state.to_string().contains("SECRET_"));
        assert!(required(&state, "next")?.contains("Wait for the lock"));
        assert!(required(&state, "next")?.contains("Do not cancel"));
    }
    for other in [
        CommandOutputKey::new("parent", "build"),
        CommandOutputKey::new(&child, "unrelated"),
    ] {
        hub.push_delta(other, ".cargo-lock", Instant::now());
    }
    hub.push_delta(key, "\rCompiling", Instant::now());
    let state = execute(&services, &scope, "task_status", &args).await?;
    assert!(state["progress"].get("waitingReason").is_none());
    assert!(state["progress"].get("waitingDetail").is_none());
    let later = "2099-01-01T00:00:00Z";
    publish("rewrite", "running", later).await?;
    let state = execute(&services, &scope, "task_status", &args).await?;
    assert_eq!(state["progress"]["lastActivityAt"], later);
    publish("done", "completed", later).await?;
    let state = execute(&services, &scope, "task_status", &args).await?;
    assert_eq!(state["progress"]["activeToolCalls"], 0);
    assert_eq!(state["progress"]["completedToolCalls"], 1);
    assert!(state["progress"].get("waitingReason").is_none());
    Ok(())
}
