use super::*;
use tokio::sync::{broadcast, mpsc};

fn frame(item: &Value) -> Result<Value> {
    if item["type"] != "command_execution" {
        return Err(bad("Command output is unavailable for this item."));
    }
    let running = matches!(
        item["status"].as_str(),
        Some("pending" | "waiting" | "running" | "starting" | "queued" | "in_progress")
    );
    let text = item["output"].as_str().unwrap_or_default();
    let mut start = text
        .len()
        .saturating_sub(coop_server_runtime::output_hub::TERMINAL_OUTPUT_TAIL_BYTES);
    if start != 0 {
        while !text.is_char_boundary(start) {
            start += 1;
        }
        if let Some(index) = text[start..].find('\n')
            && start + index + 1 < text.len()
        {
            start += index + 1;
        }
    }
    Ok(json!({"kind":"replace","text":&text[start..],"truncated":start>0,"running":running}))
}

async fn current(shell: Arc<ShellStore>, thread: String, item: String) -> Result<Value> {
    tokio::task::spawn_blocking(move || frame(&shell.turn_item(&thread, &item)?["item"]))
        .await
        .map_err(|_| fail())?
}

pub(super) async fn output(
    shell: &Arc<ShellStore>,
    thread: &str,
    item: &str,
    foreground: bool,
) -> Result<WsRpcOutcome> {
    let mut events = shell.subscribe_thread(thread);
    let mut previous = current(shell.clone(), thread.into(), item.into()).await?;
    let initial_chunks = vec![previous.clone()];
    if previous["running"] == false {
        return Ok(WsRpcOutcome::Stream {
            chunks: initial_chunks,
            is_terminal: false,
        });
    }
    let (tx, rx) = mpsc::channel(if foreground { 4 } else { 1 });
    let shell = shell.clone();
    let (thread, item) = (thread.to_owned(), item.to_owned());
    tokio::spawn(async move {
        loop {
            let event = tokio::select! {_=tx.closed()=>return,event=events.recv()=>event};
            match event {
                Err(broadcast::error::RecvError::Closed) => return,
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Ok(row) if row.event.event_type == "thread.deleted" => return,
                Ok(row)
                    if row.event.event_type == "turn-item.updated"
                        && row.event.payload["id"] == item => {}
                Ok(_) => continue,
            }
            let Ok(permit) = tx.reserve().await else {
                return;
            };
            let Ok(value) = current(shell.clone(), thread.clone(), item.clone()).await else {
                return;
            };
            if value == previous {
                continue;
            }
            let mut update = value.clone();
            if value["running"] == true
                && value["truncated"] == false
                && previous["truncated"] == false
                && let Some(delta) = value["text"]
                    .as_str()
                    .and_then(|s| s.strip_prefix(previous["text"].as_str()?))
                && delta.len() <= coop_server_runtime::output_hub::COMMAND_OUTPUT_OVERFLOW_BYTES
            {
                update["kind"] = json!("append");
                update["text"] = json!(delta);
            }
            permit.send(update);
            if value["running"] == false {
                return;
            }
            previous = value;
        }
    });
    Ok(WsRpcOutcome::LiveStream {
        initial_chunks,
        rx,
        is_terminal: false,
    })
}

async fn visible(shell: Arc<ShellStore>, thread: String, suggestion: Value) -> Result<Value> {
    tokio::task::spawn_blocking(move||{
        let latest=shell.sqlite().read(|db|Ok(db.query_row(
            "SELECT (SELECT r.run_id FROM orchestration_v2_projection_runs r WHERE r.thread_id=t.thread_id
             AND r.status='completed' AND r.ordinal=(SELECT max(ordinal) FROM orchestration_v2_projection_runs WHERE thread_id=t.thread_id))
             FROM orchestration_v2_projection_threads t WHERE t.thread_id=? AND t.deleted_at IS NULL AND t.archived_at IS NULL",
            [&thread],|r|r.get::<_,Option<String>>(0))?)).map_err(|_|bad("Thread unavailable."))?;
        Ok(if latest.is_some_and(|run|suggestion["runId"]==run){suggestion}else{Value::Null})
    }).await.map_err(|_|fail())?
}

pub(super) async fn suggestion(
    shell: &Arc<ShellStore>,
    settings: &Arc<SettingsStore>,
    thread: &str,
) -> Result<WsRpcOutcome> {
    let mut events = shell.subscribe_thread(thread);
    let mut changed = shell.claude_tasks.suggestions(thread);
    let shell = shell.clone();
    let settings = settings.clone();
    let thread = thread.to_owned();
    let latest = changed.borrow_and_update().clone();
    let mut previous = visible(shell.clone(), thread.clone(), latest).await?;
    if settings.snapshot()["promptSuggestionsEnabled"] != true {
        previous = Value::Null;
    }
    let initial_chunks = vec![previous.clone()];
    let (tx, rx) = mpsc::channel(1);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _=tx.closed()=>return,
                result=changed.changed()=>if result.is_err(){return;},
                event=events.recv()=>match event{
                    Err(broadcast::error::RecvError::Closed)=>return,
                    Ok(row) if !matches!(row.event.event_type.as_str(),"run.updated"|"run.created"|"thread.deleted"|"thread.archived")=>continue,
                    _=>{}
                }
            }
            let raw = changed.borrow_and_update().clone();
            let Ok(mut next) = visible(shell.clone(), thread.clone(), raw).await else {
                if !previous.is_null() {
                    let _ = tx.send(Value::Null).await;
                }
                return;
            };
            if settings.snapshot()["promptSuggestionsEnabled"] != true {
                next = Value::Null;
            }
            if next != previous {
                previous = next.clone();
                if tx.send(next).await.is_err() {
                    return;
                }
            }
        }
    });
    Ok(WsRpcOutcome::LiveStream {
        initial_chunks,
        rx,
        is_terminal: false,
    })
}
