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

#[tokio::test]
async fn command_stream_replaces_then_appends_and_finishes_on_the_matching_item() -> TestResult {
    use coop_contracts::{EventBase, OrchestrationDomainEvent};
    use coop_server_runtime::CommitCommandInput;
    let home = Home(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.tmp")
            .join(format!("output-{}", crate::random_hex(12))),
    );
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
    let event = |id: &str, text: &str, status: &str| {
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
    };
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
