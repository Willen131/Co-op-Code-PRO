use super::*;
use coop_server_runtime::{CommandOutputFrame, CommandOutputKey, CommandOutputSubscription};
use tokio::sync::{broadcast, mpsc};

fn cached(
    shell: &ShellStore,
    key: &CommandOutputKey,
) -> Option<(CommandOutputFrame, CommandOutputSubscription)> {
    let mut sub = shell
        .event_sink()
        .command_output_hub()
        .subscribe(key.clone(), Instant::now());
    sub.try_recv().map(|initial| (initial, sub))
}

async fn subscribe(
    shell: &Arc<ShellStore>,
    key: CommandOutputKey,
) -> Result<(CommandOutputFrame, CommandOutputSubscription)> {
    if let Some(hit) = cached(shell, &key) {
        return Ok(hit);
    }
    let shell = shell.clone();
    tokio::task::spawn_blocking(move || {
        // The writer takes this lane before COMMIT. Recheck after waiting, then
        // install the cold baseline and its receiver before the next commit.
        let sink = shell.event_sink();
        let _lane = sink.publish_lane().acquire_blocking();
        if let Some(hit) = cached(&shell, &key) {
            return Ok(hit);
        }
        let row = shell.turn_item(&key.thread_id, &key.item_id)?;
        let mut sub = sink
            .command_output_hub()
            .subscribe_projected(key, &row["item"])
            .ok_or_else(|| bad("Command output is unavailable for this item."))?;
        let initial = sub.try_recv().ok_or_else(fail)?;
        Ok((initial, sub))
    })
    .await
    .map_err(|_| fail())?
}

pub(super) async fn output(
    shell: &Arc<ShellStore>,
    thread: &str,
    item: &str,
    foreground: bool,
) -> Result<WsRpcOutcome> {
    let (initial, mut sub) = subscribe(shell, CommandOutputKey::new(thread, item)).await?;
    let initial_chunks = vec![json!(initial)];
    if !initial.running {
        return Ok(WsRpcOutcome::Stream {
            chunks: initial_chunks,
            is_terminal: false,
        });
    }
    let (tx, rx) = mpsc::channel(if foreground { 4 } else { 1 });
    tokio::spawn(async move {
        loop {
            let Ok(permit) = tx.reserve().await else {
                return;
            };
            let frame = tokio::select! {
                _ = tx.closed() => return,
                frame = sub.recv() => frame,
            };
            let Some(frame) = frame else { return };
            permit.send(json!(frame));
            if !frame.running {
                return;
            }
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
