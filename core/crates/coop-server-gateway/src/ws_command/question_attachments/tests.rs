use crate::attachments::{AttachmentStore, attachment_upload};
use crate::ws_rpc_shell_store::ShellStore;
use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_server_runtime::CommitCommandInput;
use coop_sqlite::SqliteKernel;
use serde_json::{Value, json};
use std::{fs, path::PathBuf, sync::Arc};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

struct Home(PathBuf);

impl Home {
    fn create() -> TestResult<Self> {
        let path = std::env::temp_dir().join(format!("qa-upload-{}", crate::auth::random_hex(12)));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }

    fn files(&self) -> TestResult<usize> {
        Ok(fs::read_dir(self.0.join("userdata/attachments"))?.count())
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

async fn upload(store: &Arc<AttachmentStore>, name: &str, body: &'static str) -> TestResult<Value> {
    let mut record =
        json!({"type":"file","name":name,"mimeType":"text/plain","sizeBytes":body.len()});
    let url = store.create_upload_url(&record)?;
    let token = url["relativeUrl"]
        .as_str()
        .and_then(|s| s.rsplit('/').next())
        .ok_or("missing upload token")?;
    let response = attachment_upload(
        State(store.clone()),
        Path(token.to_owned()),
        HeaderMap::new(),
        Body::from(body),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    record["id"] = url["attachmentId"].clone();
    Ok(record)
}

async fn publish_question(shell: &ShellStore, capability: Value) -> TestResult {
    let now = "2026-12-22T00:00:00.000Z";
    let run = &shell.thread_projection("t")?["runs"][0];
    let rid = run["id"].as_str().ok_or("run")?;
    let node = run["rootNodeId"].as_str().ok_or("node")?;
    let event = |kind: &str, payload: Value| OrchestrationDomainEvent {
        base: EventBase {
            id: format!("evt:{kind}"),
            thread_id: "t".into(),
            run_id: Some(rid.into()),
            node_id: Some(node.into()),
            driver: Some("codex".into()),
            provider_instance_id: Some("codex".into()),
            raw_event_id: None,
            occurred_at: now.into(),
        },
        event_type: kind.into(),
        payload,
    };
    let request = event(
        "runtime-request.updated",
        json!({
            "id":"native-input:attach","nodeId":node,"kind":"user_input","status":"pending","createdAt":now,
            "responseCapability":capability
        }),
    );
    let item = event(
        "turn-item.updated",
        json!({
            "id":"item:attach","threadId":"t","nodeId":node,"runId":rid,"ordinal":11,
            "type":"user_input_request","requestId":"native-input:attach","status":"waiting",
            "questions":[{"id":"left","question":"First","options":[]},{"id":"right","question":"Second","options":[]}]
        }),
    );
    let provider_update = |id: &str, events| CommitCommandInput {
        command_id: id.into(),
        command_type: "provider.event".into(),
        aggregate_kind: "thread".into(),
        aggregate_id: "t".into(),
        actor_kind: "provider".into(),
        occurred_at: now.into(),
        events,
        effects: vec![],
        cancel_outbox: None,
        barrier_threads: vec![],
    };
    let mut active = run.clone();
    active["status"] = json!("running");
    let started = shell
        .event_sink()
        .commit_command(provider_update(
            "running",
            vec![event("run.updated", active)],
        ))
        .await?;
    assert!(started.committed);
    let result = shell
        .event_sink()
        .commit_command(provider_update("publish", vec![request, item]))
        .await?;
    assert!(result.committed);
    Ok(())
}

async fn setup(home: &Home, capability: Value) -> TestResult<(Arc<AttachmentStore>, ShellStore)> {
    let store = Arc::new(AttachmentStore::open(&home.0)?);
    let shell = ShellStore::new(
        Arc::new(SqliteKernel::open(&home.0.join("db.sqlite"))?),
        home.0.clone(),
    );
    shell.attach_attachments(store.clone());
    shell.allow_unattached_runs();
    shell.mutate_project(
        &json!({"type":"project.create","projectId":"p","title":"Test","workspaceRoot":home.0}),
    )?;
    shell.dispatch_command(&json!({"type":"thread.create","projectId":"p","threadId":"t",
        "title":"Upload","commandId":"create","initialMessage":{"messageId":"start","text":"Start","attachments":[]}}))?;
    publish_question(&shell, capability).await?;
    Ok((store, shell))
}

#[tokio::test]
async fn question_uploads_are_atomic_private_and_replay_safe() -> TestResult {
    let home = Home::create()?;
    let (store, shell) = setup(
        &home,
        json!({"type":"live","providerSessionId":"live:native-input:attach"}),
    )
    .await?;
    let mut first = upload(&store, "first.txt", "first").await?;
    let second = upload(&store, "second.txt", "second").await?;
    first["path"] = json!("forged-private-path");
    let answer = json!({"type":"runtime-request.respond","commandId":"respond","threadId":"t",
        "requestId":"native-input:attach","answers":{"left":[],"right":[]},
        "attachmentsByQuestionId":{"left":[first],"right":[second]},
        "questionAttachmentReferences":{"left":"forged-private-path"}});
    assert_eq!(home.files()?, 2);
    let forged = json!({"type":"runtime-request.respond","commandId":"forged","threadId":"t",
        "requestId":"native-input:attach","answers":{"left":[],"right":"ok"},
        "questionAttachmentReferences":{"left":"forged-private-path"}});
    assert!(shell.dispatch_command(&forged).is_err());
    let mut invalid = answer.clone();
    invalid["attachmentsByQuestionId"]["right"] = json!([first]);
    assert!(shell.dispatch_command(&invalid).is_err());
    assert_eq!(home.files()?, 2);
    invalid["attachmentsByQuestionId"]["right"] = json!([]);
    assert!(shell.dispatch_command(&invalid).is_err());
    assert_eq!(home.files()?, 2);
    invalid["attachmentsByQuestionId"] = json!({"left":[first],"missing":[second]});
    assert!(shell.dispatch_command(&invalid).is_err());
    assert_eq!(home.files()?, 2);
    let result = shell.dispatch_command(&answer)?;
    assert_eq!(home.files()?, 4);
    for metadata in [&first, &second] {
        store.delete_pending(metadata["id"].as_str().ok_or("upload id")?)?;
    }
    assert_eq!(shell.dispatch_command(&answer)?, result);
    assert_eq!(home.files()?, 2);
    let snapshot = shell.thread_projection("t")?;
    let item = snapshot["turnItems"]
        .as_array()
        .ok_or("turn items")?
        .iter()
        .find(|row| row["id"] == "item:attach")
        .ok_or("missing question item")?;
    assert_eq!(item["status"], "completed");
    let outbox: String = shell.sqlite().read(|db| {
        Ok(db.query_row(
            "SELECT payload_json FROM orchestration_v2_effect_outbox
         WHERE thread_id='t' AND effect_type='runtime-request.respond'",
            [],
            |r| r.get(0),
        )?)
    })?;
    let private: Value = serde_json::from_str(&outbox)?;
    for (key, body) in [("left", "first"), ("right", "second")] {
        let id = item["questionAnswer"]["attachmentsByQuestionId"][key][0]["id"]
            .as_str()
            .ok_or("permanent ID")?;
        assert!(!id.starts_with("pending-"));
        let path = store.locate(id).ok_or("missing permanent file")?;
        assert_eq!(fs::read_to_string(&path)?, body);
        assert_eq!(private["answers"][key], json!([path]));
    }
    assert!(!snapshot.to_string().contains("forged-private-path"));
    assert!(!item.to_string().contains("qa-upload-"));
    assert!(
        !snapshot["runtimeRequests"]
            .to_string()
            .contains("qa-upload-")
    );
    assert!(!outbox.contains("forged-private-path"));
    let referenced = shell.live_attachment_ids().ok_or("attachment references")?;
    assert_eq!(referenced.len(), 2);
    store.cleanup_deleted_thread_verified("t", &referenced);
    assert_eq!(home.files()?, 2);
    shell.dispatch_command(&json!({"type":"thread.delete","threadId":"t","commandId":"remove"}))?;
    let after_delete = shell
        .live_attachment_ids()
        .ok_or("post-deletion references")?;
    assert!(after_delete.is_empty());
    store.cleanup_deleted_thread_verified("t", &after_delete);
    assert_eq!(home.files()?, 0);
    Ok(())
}

#[tokio::test]
async fn all_questions_share_one_attachment_limit() -> TestResult {
    let home = Home::create()?;
    let (store, shell) = setup(
        &home,
        json!({"type":"live","providerSessionId":"live:native-input:attach"}),
    )
    .await?;
    let mut uploads = Vec::new();
    for i in 0..101 {
        uploads.push(upload(&store, &format!("item-{i}.txt"), "body").await?);
    }
    let mut answer = json!({"type":"runtime-request.respond","commandId":"respond","threadId":"t",
        "requestId":"native-input:attach","answers":{"left":[],"right":[]},
        "attachmentsByQuestionId":{"left":&uploads[..51],"right":&uploads[51..]}});
    let limit = shell.dispatch_command(&answer);
    assert!(
        matches!(limit,Err(crate::GatewayError::BadRequest{ref reason}) if reason == "Invalid attachment parameters.")
    );
    assert_eq!(home.files()?, 101);
    answer["attachmentsByQuestionId"]["left"] = json!(&uploads[..50]);
    shell.dispatch_command(&answer)?;
    assert_eq!(home.files()?, 201);
    Ok(())
}

#[tokio::test]
async fn attachment_only_follow_up_queues_one_durable_message_on_concurrent_replies() -> TestResult
{
    let home = Home::create()?;
    let (store, shell) = setup(&home, json!({"type":"message"})).await?;
    let file = upload(&store, "look.txt", "body").await?;
    let answer = json!({"type":"runtime-request.respond","commandId":"respond","threadId":"t",
        "requestId":"native-input:attach","answers":{"left":[],"right":"ok"},
        "attachmentsByQuestionId":{"left":[file],"right":[]}});
    let start = std::sync::Barrier::new(2);
    std::thread::scope(|scope| -> TestResult {
        let submit = || {
            start.wait();
            shell.dispatch_with_receipt(&answer)
        };
        let other = scope.spawn(submit);
        let (a, first_committed) = submit()?;
        let (b, second_committed) = other.join().map_err(|_| "submit thread failed")??;
        assert_ne!(first_committed, second_committed);
        assert_eq!(a, b);
        Ok(())
    })?;
    store.delete_pending(file["id"].as_str().ok_or("missing upload")?)?;
    assert_eq!(home.files()?, 1);
    let projection = shell.thread_projection("t")?;
    let messages = projection["messages"].as_array().ok_or("messages")?;
    assert_eq!(messages.len(), 2);
    let message = messages
        .iter()
        .find(|message| message["id"] == "async-answer:native-input:attach")
        .ok_or("missing async answer")?;
    assert_eq!(message["text"], "First\nlook.txt\n\nSecond\nok");
    let permanent = message["attachments"][0]["id"]
        .as_str()
        .ok_or("missing attachment")?;
    assert!(!permanent.starts_with("pending-"));
    assert_eq!(
        fs::read_to_string(store.locate(permanent).ok_or("not found")?)?,
        "body"
    );
    assert!(!message.to_string().contains("qa-upload-"));
    Ok(())
}
