use super::*;
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_sqlite::SqliteKernel;

struct Home(std::path::PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn provider_batch(command: &str, ty: &str, rows: Vec<(&str, Value)>) -> crate::CommitCommandInput {
    let now = "2026-12-27T01:00:00Z";
    let events = rows
        .into_iter()
        .enumerate()
        .map(|(index, (kind, payload))| OrchestrationDomainEvent {
            base: EventBase {
                id: format!("{command}-{index}"),
                thread_id: "thread".into(),
                run_id: Some("run".into()),
                node_id: Some("node".into()),
                driver: Some("codex".into()),
                provider_instance_id: Some("work".into()),
                raw_event_id: None,
                occurred_at: now.into(),
            },
            event_type: kind.into(),
            payload,
        })
        .collect();
    crate::CommitCommandInput {
        command_id: command.into(),
        command_type: ty.into(),
        aggregate_kind: "thread".into(),
        aggregate_id: "thread".into(),
        occurred_at: now.into(),
        actor_kind: "provider".into(),
        events,
        effects: vec![],
        cancel_outbox: None,
        barrier_threads: vec![],
    }
}

#[tokio::test]
async fn queued_metering_preserves_newer_thread_fields_and_rejects_late_requests()
-> Result<(), Box<dyn std::error::Error>> {
    let home = Home(std::env::temp_dir().join(format!("usage-{:032x}", rand::random::<u128>())));
    std::fs::create_dir(&home.0)?;
    let kernel = std::sync::Arc::new(SqliteKernel::open(&home.0.join("state.sqlite"))?);
    let sink = crate::EventSink::new(kernel.clone());
    let turn = json!({"id":"turn","providerThreadId":"pt","nodeId":"node",
        "runAttemptId":"attempt","ordinal":1,"status":"running"});
    let mut measured = turn.clone();
    let context = json!({"model":"m","usedTokens":137,"inputTokens":120,"maxTokens":4096});
    measured["tokenUsage"] = context.clone();
    measured["tokenUsage"]["ttftMs"] = json!(0);
    measured["tokenUsage"]["outputDurationMs"] = json!(91);
    let usage = provider_batch(
        "meter",
        "provider.live-usage",
        vec![
            ("provider-turn.updated", measured.clone()),
            (
                "provider-thread.updated",
                json!({"id":"pt","status":"idle",
            "pendingBackgroundTasks":[],"contextUsage":context}),
            ),
        ],
    );
    let provider = json!({"id":"pt","driver":"codex","providerInstanceId":"work",
        "status":"active","firstRunOrdinal":1,"lastRunOrdinal":1,
        "nativeThreadRef":{"nativeId":"latest"},"pendingBackgroundTasks":[{"taskId":"child"}],
        "contextUsage":{"usedTokens":16,"maxTokens":4096,"ttftMs":40,"outputDurationMs":300}});
    sink.commit_command(provider_batch(
        "start",
        "provider.event",
        vec![
            (
                "run.created",
                json!({"id":"run","status":"running","ordinal":1,
            "providerInstanceId":"work","providerThreadId":"pt","activeAttemptId":"attempt"}),
            ),
            ("provider-thread.updated", provider.clone()),
            ("provider-turn.updated", turn.clone()),
        ],
    ))
    .await?;
    let mut rx = sink.subscribe_thread("thread");
    let commit = sink.commit_command(usage.clone()).await?;
    assert_eq!(commit.events.len(), 2);
    assert_eq!(rx.try_recv()?.event.payload, measured);
    let snapshot = &commit.events[1].event.payload;
    assert_eq!(rx.try_recv()?.event.payload, *snapshot);
    assert_eq!(snapshot["status"], "active");
    assert_eq!(snapshot["nativeThreadRef"], provider["nativeThreadRef"]);
    assert_eq!(
        snapshot["pendingBackgroundTasks"],
        provider["pendingBackgroundTasks"]
    );
    assert_eq!(snapshot["contextUsage"]["usedTokens"], 137);
    assert_eq!(snapshot["contextUsage"]["maxTokens"], 4096);
    assert_eq!(snapshot["contextUsage"], context);
    let saved: String = kernel.read(|db| {
        Ok(db.query_row(
            "SELECT payload_json FROM orchestration_v2_projection_provider_threads
         WHERE thread_id='thread' AND provider_thread_id='pt'",
            [],
            |row| row.get(0),
        )?)
    })?;
    assert_eq!(serde_json::from_str::<Value>(&saved)?, *snapshot);
    let mut refreshed = turn.clone();
    refreshed["tokenUsage"] = context.clone();
    let fresh = sink
        .commit_command(provider_batch(
            "refresh",
            "provider.event",
            vec![("provider-turn.updated", refreshed)],
        ))
        .await?;
    assert_eq!(fresh.events[0].event.payload, measured);
    let limit = sink
        .commit_command(provider_batch(
            "cap",
            "provider.live-usage",
            vec![
                ("provider-turn.updated", turn),
                (
                    "provider-thread.updated",
                    json!({"id":"pt","contextUsage":{"maxTokens":8192}}),
                ),
            ],
        ))
        .await?;
    assert_eq!(limit.events.len(), 2);
    assert_eq!(
        limit.events[0].event.payload["tokenUsage"],
        measured["tokenUsage"]
    );
    assert_eq!(
        limit.events[1].event.payload["contextUsage"]["usedTokens"],
        137
    );
    assert_eq!(
        limit.events[1].event.payload["contextUsage"]["maxTokens"],
        8192
    );
    let mut stale = measured.clone();
    let mut auxiliary = provider.clone();
    for (command, reading) in [
        (
            "zeros",
            json!({"usedTokens":0,"maxTokens":0,"inputTokens":0}),
        ),
        ("estimate", json!({"usedTokens":999,"estimated":true})),
    ] {
        stale["tokenUsage"] = reading.clone();
        auxiliary["contextUsage"] = reading;
        let result = sink
            .commit_command(provider_batch(
                command,
                "provider.event",
                vec![
                    ("provider-turn.updated", stale.clone()),
                    ("provider-thread.updated", auxiliary.clone()),
                ],
            ))
            .await?;
        assert_eq!(result.events.len(), 2);
        assert_eq!(
            result.events[0].event.payload["tokenUsage"],
            measured["tokenUsage"]
        );
        assert_eq!(
            result.events[1].event.payload["contextUsage"],
            limit.events[1].event.payload["contextUsage"]
        );
    }
    let mut compacted = measured;
    compacted["tokenUsage"] = json!({"usedTokens":31,"estimated":true});
    let after = sink
        .commit_command(provider_batch(
            "compacted",
            "provider.live-usage",
            vec![
                ("provider-turn.updated", compacted.clone()),
                (
                    "provider-thread.updated",
                    json!({"id":"pt","compacted":true,
            "contextUsage":compacted["tokenUsage"]}),
                ),
            ],
        ))
        .await?;
    assert_eq!(after.events.len(), 2);
    assert_eq!(
        after.events[0].event.payload["tokenUsage"],
        json!({"usedTokens":31,"estimated":true,"maxTokens":4096})
    );
    assert_eq!(
        after.events[1].event.payload["contextUsage"],
        json!({"usedTokens":31,"estimated":true,"maxTokens":8192})
    );
    assert!(after.events[1].event.payload.get("compacted").is_none());
    kernel.submit_write(|tx| {
        tx.execute(
            "UPDATE orchestration_v2_projection_runs SET status='completed'
                    WHERE thread_id='thread' AND run_id='run'",
            [],
        )?;
        Ok(())
    })?;
    let mut late = usage;
    late.command_id = "late-meter".into();
    for event in &mut late.events {
        event.base.id.push_str("-late");
    }
    assert!(sink.commit_command(late).await.is_err());
    let pending = provider_batch(
        "late-request",
        "provider.event",
        vec![(
            "runtime-request.updated",
            json!({"id":"request","nodeId":"node",
            "status":"pending","kind":"permission","createdAt":"2026-12-27T01:00:00Z"}),
        )],
    );
    let failure = sink
        .commit_command(pending)
        .await
        .err()
        .ok_or("request accepted")?;
    assert!(
        failure
            .to_string()
            .contains("provider request owner is no longer active")
    );
    let late_count: i64 = kernel.read(|db| Ok(db.query_row(
        "SELECT count(*) FROM orchestration_events WHERE command_id IN ('late-request','late-meter')",
        [], |row| row.get(0))?))?;
    assert_eq!(late_count, 0);
    kernel.shutdown()?;
    Ok(())
}

fn update(tx: &Transaction<'_>, seq: u32, payload: Value) -> Result<Value, SqliteError> {
    let event = OrchestrationDomainEvent {
        base: EventBase {
            id: format!("event-{seq}"),
            thread_id: "thread".into(),
            run_id: Some("run".into()),
            node_id: None,
            driver: Some("codex".into()),
            provider_instance_id: Some("work".into()),
            raw_event_id: None,
            occurred_at: "2026-12-27T00:00:00Z".into(),
        },
        event_type: "provider-thread.updated".into(),
        payload,
    };
    project(tx, &event)?;
    let raw: String = tx.query_row(
        "SELECT payload_json FROM orchestration_v2_projection_provider_threads
         WHERE thread_id='thread' AND provider_thread_id=?1",
        [event.payload["id"].as_str()],
        |r| r.get(0),
    )?;
    serde_json::from_str(&raw).map_err(reject)
}

#[test]
fn context_usage_survives_auxiliary_updates_but_not_compaction_or_clear()
-> Result<(), Box<dyn std::error::Error>> {
    let home = Home(std::env::temp_dir().join(format!("usage-{:032x}", rand::random::<u128>())));
    std::fs::create_dir(&home.0)?;
    let kernel = SqliteKernel::open(&home.0.join("state.sqlite"))?;
    kernel.submit_write(|tx| {
        let usage = json!({"usedTokens":1200,"maxTokens":8192,"cachedInputTokens":90});
        let mut frame = json!({"id":"pt","driver":"codex","providerInstanceId":"work",
            "status":"active","firstRunOrdinal":1,"lastRunOrdinal":1});
        let mut reading = frame.clone();
        reading["contextUsage"] = usage.clone();
        assert_eq!(update(tx, 1, reading)?["contextUsage"], usage);
        frame["status"] = json!("idle");
        assert_eq!(update(tx, 2, frame.clone())?["contextUsage"], usage);
        frame["contextUsage"] = Value::Null;
        frame["pendingBackgroundTasks"] = json!([{"taskId":"task","runId":"run"}]);
        let auxiliary = update(tx, 3, frame.clone())?;
        assert_eq!(auxiliary["contextUsage"], usage);
        assert_eq!(
            auxiliary["pendingBackgroundTasks"],
            frame["pendingBackgroundTasks"]
        );
        assert_eq!(auxiliary["status"], "idle");
        let mut compact = frame.clone();
        compact["postCompactionPending"] = json!(true);
        assert_eq!(update(tx, 4, compact.clone())?["contextUsage"], Value::Null);
        assert_eq!(update(tx, 5, frame.clone())?["postCompactionPending"], true);
        compact["contextUsage"] = json!({"usedTokens":43});
        let renewed = update(tx, 6, compact)?;
        assert_eq!(renewed["contextUsage"]["usedTokens"], 43);
        assert!(renewed.get("postCompactionPending").is_none());
        assert_eq!(
            update(tx, 7, frame.clone())?["contextUsage"]["usedTokens"],
            43
        );
        frame["id"] = json!("pt-after-clear");
        assert_eq!(update(tx, 8, frame)?["contextUsage"], Value::Null);
        Ok(())
    })?;
    kernel.shutdown()?;
    Ok(())
}
