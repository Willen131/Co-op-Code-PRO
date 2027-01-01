use super::*;
use crate::ws_rpc_shell_store::ShellStore;
use std::path::PathBuf;

const TASK: &str = "scheduled-task:batch";
const COUNT: i64 = 256;

struct Home(PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn batch(db: &Connection) -> Db<(String, String)> {
    let input = json!({
        "commandId":"batch","title":"Batch","prompt":"Review {{body.id}}","enabled":true,
        "projectId":"project","workspaceStrategy":{"type":"root"},
        "modelSelection":{"instanceId":"codex","model":"test"},
        "runtimeMode":"approval-required","interactionMode":"default",
        "schedule":{"type":"webhook","dedupe":{"coalesceKey":"{{query.repo}}",
            "replayKey":"{{body.id}}","coalesceWindowSeconds":3600}}
    });
    store::mutate(db, "scheduledTasks.upsert", &input, &json!({}))?;
    let token: String = db.query_row(
        "SELECT webhook_token FROM scheduled_tasks WHERE task_id=?",
        [TASK],
        |row| row.get(0),
    )?;
    let deliver = |id: i64| {
        let raw = json!({"id":id}).to_string();
        let request = json!({"method":"POST","query":"repo=a","headers":{},"bodyText":raw});
        receive(db, TASK, &token, request, Bytes::from(raw))
    };
    let (status, owner) = deliver(1)?;
    assert_eq!(status, StatusCode::ACCEPTED);
    // A pending window from a previous server version can still have a long array.
    db.execute(
        "UPDATE scheduled_task_webhook_pending SET delivery_ids_json=? WHERE delivery_id=?",
        params![json!(vec![&owner; 512]).to_string(), owner],
    )?;
    let mut latest = String::new();
    for id in 2..=COUNT {
        let (status, delivery) = deliver(id)?;
        assert_eq!(status, StatusCode::ACCEPTED);
        latest = delivery;
    }
    assert_eq!(deliver(1)?.0, StatusCode::ACCEPTED);
    Ok((owner, latest))
}

#[tokio::test]
async fn coalesced_burst_retains_one_id_and_executes_latest_request_once()
-> Result<(), Box<dyn std::error::Error>> {
    let home = Home(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.tmp")
            .join(format!("webhook-{}", random_hex(12))),
    );
    std::fs::create_dir_all(&home.0)?;
    let db = Arc::new(SqliteKernel::open(&home.0.join("test.sqlite"))?);
    let writer = db.clone();
    let (owner, latest) =
        tokio::task::spawn_blocking(move || writer.submit_write(|tx| batch(tx))).await??;
    let (ids, body, keys, history): (String, i64, i64, i64) = db.read(|conn| {
        Ok(conn.query_row(
            "SELECT p.delivery_ids_json,json_extract(d.body,'$.id'),
                (SELECT count(*) FROM scheduled_task_webhook_replay_keys WHERE delivery_id=p.delivery_id),
                (SELECT count(*) FROM scheduled_task_webhook_deliveries WHERE task_id=p.task_id)
             FROM scheduled_task_webhook_pending p JOIN scheduled_task_webhook_deliveries d
             USING(delivery_id) WHERE p.delivery_id=? AND d.outcome='accepted'",
            [&owner],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?)
    })?;
    assert_eq!(ids, json!([latest]).to_string());
    assert_eq!((body, keys, history), (COUNT, COUNT, 21));
    let pending = db.submit_write(|tx| {
        Ok(tx.execute("UPDATE scheduled_task_webhook_pending SET due_at=0", [])?)
    })?;
    assert_eq!(pending, 1);
    let shell = ShellStore::new(db.clone(), home.0.clone());
    shell.allow_unattached_runs();
    shell.mutate_project(&json!({"type":"project.create","projectId":"project",
        "title":"Tasks","workspaceRoot":home.0,"commandId":"create-project"}))?;
    let updates = watch::channel(()).0;
    let run = || execute::execute(&shell, &updates, TASK.into(), Some(owner.clone()), None);
    let saved = run()?;
    assert_eq!(saved["task"]["lastRunStatus"], "succeeded");
    assert!(run().is_err());
    assert_eq!(db.read(|conn| store::load(conn, TASK))?["runCount"], 1);
    let projection = shell.thread_projection(saved["threadId"].as_str().ok_or("thread")?)?;
    let messages = projection["messages"].as_array().ok_or("messages")?;
    assert_eq!(messages.len(), 1);
    assert!(
        messages[0]["text"]
            .as_str()
            .is_some_and(|text| { text.contains(&format!(">{COUNT}</webhook-data-")) })
    );
    drop(shell);
    db.shutdown()?;
    Ok(())
}
