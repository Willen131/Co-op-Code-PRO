use super::*;
use coop_sqlite::SqliteKernel;
use std::{fs, path::PathBuf};

struct Home(PathBuf);
impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

fn command_fixture() -> std::result::Result<(Home, Arc<ShellStore>), Box<dyn std::error::Error>> {
    let home = Home(std::env::temp_dir().join(format!("output-{}", crate::random_hex(12))));
    fs::create_dir_all(&home.0)?;
    let shell = Arc::new(ShellStore::new(
        Arc::new(SqliteKernel::open(&home.0.join("test.sqlite"))?),
        home.0.clone(),
    ));
    shell.mutate_project(
        &json!({"type":"project.create","projectId":"p","title":"Test","workspaceRoot":home.0}),
    )?;
    shell.launch_thread(
        &json!({"threadId":"t","projectId":"p","title":"Tool output","commandId":"create"}),
    )?;
    Ok((home, shell))
}

fn event(id: &str, text: &str, status: &str) -> coop_server_runtime::CommitCommandInput {
    use coop_contracts::{EventBase, OrchestrationDomainEvent};
    use coop_server_runtime::CommitCommandInput;
    let occurred = "2026-12-22T00:00:00.000Z";
    let evt = OrchestrationDomainEvent {
        base: EventBase {
            id: id.into(),
            thread_id: "t".into(),
            run_id: None,
            node_id: None,
            driver: None,
            provider_instance_id: None,
            raw_event_id: None,
            occurred_at: occurred.into(),
        },
        event_type: "turn-item.updated".into(),
        payload: json!({"type":"command_execution","input":"test","output":text,"status":status,"id":"item","threadId":"t","ordinal":3}),
    };
    CommitCommandInput {
        command_id: id.into(),
        command_type: "provider.event".into(),
        aggregate_kind: "thread".into(),
        aggregate_id: "t".into(),
        occurred_at: occurred.into(),
        actor_kind: "provider".into(),
        events: vec![evt],
        effects: vec![],
        cancel_outbox: None,
        barrier_threads: vec![],
    }
}

#[tokio::test]
async fn command_stream_replaces_then_appends_and_finishes_on_the_matching_item() -> TestResult {
    let (_home, shell) = command_fixture()?;
    shell
        .event_sink()
        .commit_command(event("first", "a", "running"))
        .await?;
    assert!(streams::output(&shell, "t", "other", true).await.is_err());
    let WsRpcOutcome::LiveStream {
        initial_chunks,
        mut rx,
        ..
    } = streams::output(&shell, "t", "item", true).await?
    else {
        return Err("stream".into());
    };
    assert_eq!(initial_chunks[0]["text"], "a");
    shell
        .event_sink()
        .commit_command(event("more", "abc", "running"))
        .await?;
    assert_eq!(
        rx.recv().await,
        Some(json!({"kind":"append","text":"bc","running":true,"truncated":false}))
    );
    shell
        .event_sink()
        .commit_command(event("done", "all done", "completed"))
        .await?;
    assert_eq!(
        rx.recv().await,
        Some(json!({"kind":"replace","text":"all done","running":false,"truncated":false}))
    );
    assert_eq!(rx.recv().await, None);
    Ok(())
}

#[tokio::test]
async fn command_stream_burst_overflow_replay_and_final_projection() -> TestResult {
    use coop_server_runtime::{
        COMMAND_OUTPUT_OVERFLOW_BYTES, CommandOutputKey, ProviderSnapshotUnit,
    };
    let (_home, shell) = command_fixture()?;
    let sink = shell.event_sink();
    let key = CommandOutputKey::new("t", "item");
    sink.commit_command(event("start", "", "running")).await?;
    let WsRpcOutcome::LiveStream {
        initial_chunks,
        mut rx,
        ..
    } = streams::output(&shell, "t", "item", false).await?
    else {
        return Err("expected running command".into());
    };
    assert_eq!(
        initial_chunks[0],
        json!({"kind":"replace","text":"","running":true,"truncated":false})
    );
    assert_eq!(sink.thread_channel_count(), 0);
    let mut text = String::new();
    for index in 0..48 {
        text.push_str(&format!("line {index}\n"));
        sink.commit_command(event(&format!("line-{index}"), &text, "running"))
            .await?;
    }
    let mut received = String::new();
    while received.len() < text.len() {
        let frame = next_output(&mut rx).await?.ok_or("lost stdout")?;
        assert_eq!(frame["kind"], "append");
        assert_eq!(frame["running"], true);
        let delta = frame["text"].as_str().ok_or("missing delta")?;
        assert!(!delta.is_empty());
        received.push_str(delta);
    }
    assert_eq!(received, text);
    let mut failed = ProviderSnapshotUnit::new(
        "t",
        "item",
        event("failed", "rollback", "completed").events.remove(0),
    );
    failed.fail_savepoint_reason = Some("reject command snapshot".into());
    sink.enqueue_provider_snapshot(failed)?;
    let outcomes = sink.flush_provider_batch().await?;
    assert!(matches!(
        &outcomes[..],
        [coop_server_runtime::ProviderBatchUnitOutcome::RolledBack(_)]
    ));
    let replay = sink
        .commit_command(event("start", "replay", "completed"))
        .await?;
    assert!(!replay.committed);
    assert_eq!(
        sink.command_output_hub()
            .snapshot(&key)
            .ok_or("lost snapshot")?
            .text,
        text
    );

    text.push_str(&"z".repeat(COMMAND_OUTPUT_OVERFLOW_BYTES + 1));
    let snapshot = event("burst", &text, "running").events.remove(0);
    sink.enqueue_provider_snapshot(ProviderSnapshotUnit::new("t", "item", snapshot))?;
    sink.flush_provider_batch().await?;
    assert_eq!(
        next_output(&mut rx).await?,
        Some(json!({
            "kind":"replace","text":text,"running":true,"truncated":false
        }))
    );
    sink.commit_command(event("pending", "transient", "running"))
        .await?;
    sink.commit_command(event("done", "corrected", "failed"))
        .await?;
    let final_row = shell.turn_item("t", "item")?;
    assert_eq!(final_row["item"]["output"], "corrected");
    let mut last = next_output(&mut rx).await?.ok_or("lost terminal frame")?;
    if last["running"] == true {
        assert_eq!(last["text"], "transient");
        last = next_output(&mut rx).await?.ok_or("lost terminal frame")?;
    }
    assert_eq!(
        last,
        json!({"kind":"replace","text":final_row["item"]["output"],"running":false,"truncated":false})
    );
    assert_eq!(next_output(&mut rx).await?, None);
    Ok(())
}

#[tokio::test]
async fn command_stream_cold_reconnect_eviction_and_deletion() -> TestResult {
    use coop_server_runtime::{CommandOutputKey, MAX_LIVE_COMMANDS, TERMINAL_OUTPUT_TAIL_BYTES};
    let (_home, shell) = command_fixture()?;
    let key = CommandOutputKey::new("t", "item");
    shell
        .event_sink()
        .commit_command(event("start", "base", "running"))
        .await?;
    let WsRpcOutcome::LiveStream { mut rx, .. } =
        streams::output(&shell, "t", "item", true).await?
    else {
        return Err("expected live stream".into());
    };
    let mut others = event("others", "unrelated", "running");
    let template = others.events.remove(0);
    for index in 0..MAX_LIVE_COMMANDS {
        let mut row = template.clone();
        row.base.id = format!("event-{index}");
        row.payload["id"] = json!(format!("other-{index}"));
        others.events.push(row);
    }
    let sink = shell.event_sink();
    sink.commit_command(others).await?;
    assert!(sink.command_output_hub().snapshot(&key).is_none());
    assert!(rx.try_recv().is_err());
    assert!(
        streams::output(&shell, "different", "item", true)
            .await
            .is_err()
    );
    let WsRpcOutcome::LiveStream {
        initial_chunks,
        rx: mut resumed,
        ..
    } = streams::output(&shell, "t", "item", true).await?
    else {
        return Err("expected cold resume".into());
    };
    assert_eq!(initial_chunks[0]["text"], "base");
    sink.commit_command(event("more", "base+more", "running"))
        .await?;
    assert_eq!(
        next_output(&mut resumed).await?,
        Some(json!({
            "kind":"append","text":"+more","running":true,"truncated":false
        }))
    );
    let mut first = next_output(&mut rx).await?.ok_or("lost evicted reader")?;
    if first["text"] == "base" {
        first = next_output(&mut rx)
            .await?
            .ok_or("lost update after eviction")?;
        assert_eq!(first["text"], "+more");
    } else {
        assert_eq!(first["text"], "base+more");
    }
    let final_text = format!("{}\nlast line\n", "x".repeat(TERMINAL_OUTPUT_TAIL_BYTES));
    sink.commit_command(event("done", &final_text, "completed"))
        .await?;
    let expected = json!({"kind":"replace","text":"last line\n","running":false,"truncated":true});
    for reader in [&mut rx, &mut resumed] {
        assert_eq!(next_output(reader).await?, Some(expected.clone()));
        assert_eq!(next_output(reader).await?, None);
    }
    let cold = Arc::new(ShellStore::new(
        shell.sqlite().clone(),
        shell.home_dir().to_owned(),
    ));
    let WsRpcOutcome::Stream { chunks, .. } = streams::output(&cold, "t", "item", true).await?
    else {
        return Err("expected completed command after restart".into());
    };
    assert_eq!(chunks, [expected]);
    drop(cold);
    let WsRpcOutcome::LiveStream { mut rx, .. } =
        streams::output(&shell, "t", "other-1", true).await?
    else {
        return Err("expected second command".into());
    };
    shell.dispatch_command(&json!({"type":"thread.delete","threadId":"t","commandId":"delete"}))?;
    assert!(sink.command_output_hub().snapshot(&key).is_none());
    assert!(
        sink.command_output_hub()
            .snapshot(&CommandOutputKey::new("t", "other-1"))
            .is_none()
    );
    assert_eq!(next_output(&mut rx).await?, None);
    assert!(streams::output(&shell, "t", "item", true).await.is_err());
    Ok(())
}

#[tokio::test]
async fn command_stream_subscribe_racing_a_cold_commit_has_one_baseline() -> TestResult {
    let (_home, shell) = command_fixture()?;
    shell
        .event_sink()
        .commit_command(event("before", "a", "running"))
        .await?;
    let reopened = Arc::new(ShellStore::new(
        shell.sqlite().clone(),
        shell.home_dir().to_owned(),
    ));
    drop(shell);
    let sink = reopened.event_sink();
    let (stream, update) = tokio::join!(
        streams::output(&reopened, "t", "item", true),
        sink.commit_command(event("concurrent", "ab", "running")),
    );
    assert!(update?.committed);
    let WsRpcOutcome::LiveStream {
        initial_chunks,
        mut rx,
        ..
    } = stream?
    else {
        return Err("expected live subscription".into());
    };
    assert_eq!(initial_chunks.len(), 1);
    assert_eq!(initial_chunks[0]["kind"], "replace");
    if initial_chunks[0]["text"] == "a" {
        assert_eq!(
            next_output(&mut rx).await?,
            Some(json!({
                "kind":"append","text":"b","running":true,"truncated":false
            }))
        );
    } else {
        assert_eq!(initial_chunks[0]["text"], "ab");
    }
    sink.commit_command(event("after", "abc", "running"))
        .await?;
    assert_eq!(
        next_output(&mut rx).await?,
        Some(json!({
            "kind":"append","text":"c","running":true,"truncated":false
        }))
    );
    Ok(())
}

async fn next_output(
    rx: &mut tokio::sync::mpsc::Receiver<Value>,
) -> std::result::Result<Option<Value>, tokio::time::error::Elapsed> {
    tokio::time::timeout(Duration::from_secs(5), rx.recv()).await
}

#[test]
fn lease_expiration_and_session_isolation() -> TestResult {
    let activity = Activity::default();
    let input = json!({"clientId":"web","clientKind":"web","focused":true,"visible":true,"recentlyInteracted":false,
        "scopes":[{"type":"thread","threadId":"t"}],"ttlMs":10,"observedAt":"2026-12-22T00:00:00.000Z"});
    let now = Instant::now();
    activity.report(&input, "s", "local", now)?;
    assert!(activity.foreground("s", "t", now + Duration::from_millis(900)));
    assert!(!activity.foreground("other", "t", now));
    assert!(!activity.foreground("s", "t", now + Duration::from_secs(1)));
    Ok(())
}

#[tokio::test]
async fn triage_files_and_secret_check_keep_values_off_the_wire() -> TestResult {
    let home = Home(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.tmp")
            .join(format!("triage #({})", crate::random_hex(8))),
    );
    fs::create_dir_all(&home.0)?;
    let shell = ShellStore::new(
        Arc::new(SqliteKernel::open(&home.0.join("test.sqlite"))?),
        home.0.clone(),
    );
    let prompt = triage::write(&home.0, "web", None)?;
    assert!(
        prompt["prompt"]
            .as_str()
            .ok_or("prompt")?
            .contains("%23%28")
    );
    let dir = fs::read_dir(home.0.join("userdata/triage"))?
        .next()
        .ok_or("session")??
        .path();
    assert!(fs::read_to_string(dir.join("triage-playbook.md"))?.contains("context.md"));
    assert!(fs::read_to_string(dir.join("context.md"))?.contains("statev2.sqlite"));
    let settings = SettingsStore::open(&home.0);
    let failure = check_secret(
        &shell,
        &settings,
        &json!({"provider":"missing","reference":"op://demo/item/private-field"}),
    )
    .await?;
    assert_eq!(failure["_tag"], "Failed");
    assert!(!failure.to_string().contains("private-field"));
    Ok(())
}
