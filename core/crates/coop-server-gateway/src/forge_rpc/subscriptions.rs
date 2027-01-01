use super::*;
use tokio::sync::{broadcast, mpsc, watch};

pub(super) fn refresh(sender: &watch::Sender<u64>) -> WsRpcOutcome {
    let mut updates = sender.subscribe();
    let current = *updates.borrow_and_update();
    let initial_chunks = (current > 0).then(|| json!(current)).into_iter().collect();
    let (tx, rx) = mpsc::channel(1);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _=tx.closed()=>break,
                changed=updates.changed()=>{
                    if changed.is_err(){break;}
                    let revision=*updates.borrow_and_update();
                    if tx.send(json!(revision)).await.is_err(){break;}
                }
            }
        }
    });
    WsRpcOutcome::LiveStream {
        initial_chunks,
        rx,
        is_terminal: false,
    }
}

pub(super) fn linked(shell: &crate::ws_rpc_shell_store::ShellStore) -> WsRpcOutcome {
    let mut events = shell.event_sink().subscribe_all();
    let (tx, rx) = mpsc::channel(1);
    tokio::spawn(async move {
        let mut revision = 0i64;
        loop {
            let event = tokio::select! {
                _=tx.closed()=>break,
                value=events.recv()=>value,
            };
            let seq = match event {
                Ok(event)
                    if matches!(
                        event.event.event_type.as_str(),
                        "thread.pull-request-synced"
                            | "thread.pull-request-link-updated"
                            | "thread.deleted"
                            | "thread.archived"
                            | "thread.unarchived"
                            | "thread.metadata-updated"
                            | "thread.settled"
                            | "thread.unsettled"
                    ) =>
                {
                    event.sequence.as_i64()
                }
                Ok(_) => continue,
                Err(broadcast::error::RecvError::Lagged(_)) => revision.saturating_add(1),
                Err(broadcast::error::RecvError::Closed) => break,
            };
            revision = revision.saturating_add(1).max(seq);
            if tx.send(json!(revision)).await.is_err() {
                break;
            }
        }
    });
    WsRpcOutcome::LiveStream {
        initial_chunks: Vec::new(),
        rx,
        is_terminal: false,
    }
}
