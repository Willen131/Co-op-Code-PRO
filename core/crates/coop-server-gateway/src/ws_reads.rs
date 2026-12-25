//! @layer L3
//! @purpose Keep independent filesystem reads off the socket's ordered command path.
//! @invariants Interrupts discard even completed results until handed to the stream window.
//! @public-surface PendingReads, Action
use super::*;
use tokio::task::{AbortHandle, JoinError, JoinSet};

type ReadResult = (String, Value, Result<WsRpcOutcome, GatewayError>);

pub(super) enum Action { Handled, Busy, Ordered }

#[derive(Default)]
pub(super) struct PendingReads {
    tasks: JoinSet<ReadResult>,
    active: HashMap<String, AbortHandle>,
}

impl PendingReads {
    pub(super) fn handle(&mut self, frame: &Value, dispatcher: &Arc<dyn WsRpcDispatcher>, session: &AuthenticatedSession) -> Action {
        if frame["_tag"] == "Interrupt"
            && let Some(key) = request_id_key(&frame["requestId"])
            && let Some(task) = self.active.remove(&key)
        {
            task.abort();
            return Action::Handled;
        }
        let Some(method) = frame["tag"].as_str() else { return Action::Ordered };
        if frame["_tag"] != "Request" || !matches!(method, "agentSessions.scan" | "subscribeVcsStatus" | "subscribeVcsBranch")
            || check_rpc_permission(method, session).is_err() {
            return Action::Ordered;
        }
        let Some(key) = request_id_key(&frame["id"]) else { return Action::Ordered };
        if self.tasks.len() >= 8 { return Action::Busy; }
        let (id, payload, method) = (frame["id"].clone(), frame["payload"].clone(), method.to_owned());
        let (dispatcher, session) = (dispatcher.clone(), session.clone());
        let task_key = key.clone();
        let task = self.tasks.spawn(async move {
            (task_key, id, dispatcher.dispatch(&method, payload, &session).await)
        });
        if let Some(old) = self.active.insert(key, task) { old.abort(); }
        Action::Handled
    }

    pub(super) async fn next(&mut self) -> Option<Result<ReadResult, JoinError>> {
        while let Some(result) = self.tasks.join_next_with_id().await {
            match result {
                Ok((id, row)) => {
                    if self.active.get(&row.0).is_some_and(|task| task.id() == id) {
                        self.active.remove(&row.0);
                        return Some(Ok(row));
                    }
                }
                Err(err) if err.is_cancelled() => continue,
                Err(err) => return Some(Err(err)),
            }
        }
        None
    }
}
