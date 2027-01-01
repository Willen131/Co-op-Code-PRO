//! Persist scheduled tasks and accept authenticated webhook deliveries.
//! Publish only committed mutations. Never expose signing secrets.

mod execute;
mod presets;
pub(crate) use presets::requested_preset;
mod schedule;
pub(crate) mod store;
#[cfg(test)]
mod tests;
mod webhook;
mod worker;
pub(crate) mod worktree;

use crate::{
    GatewayError, WsRpcOutcome,
    auth::{AuthenticatedSession, random_b64url, random_hex},
};
use coop_sqlite::{SqliteError, SqliteKernel};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::{mpsc, watch};

type Db<T> = Result<T, SqliteError>;

fn invalid(reason: &str) -> SqliteError {
    SqliteError::WriteRejected {
        reason: reason.into(),
    }
}

fn required<'a>(value: &'a Value, field: &str) -> Db<&'a str> {
    value[field]
        .as_str()
        .filter(|s| !s.trim().is_empty() && *s == s.trim())
        .ok_or_else(|| invalid(&format!("Invalid {field}.")))
}

fn internal(_: impl std::fmt::Display) -> GatewayError {
    GatewayError::Internal {
        reason: "Scheduled task storage failed.".into(),
    }
}

fn gateway(e: SqliteError) -> GatewayError {
    match e {
        SqliteError::WriteRejected { reason } => GatewayError::BadRequest { reason },
        other => internal(other),
    }
}

pub struct ScheduledTasks {
    sqlite: Arc<SqliteKernel>,
    updates: watch::Sender<()>,
    shell: Option<Arc<crate::ws_rpc_shell_store::ShellStore>>,
    worker: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for ScheduledTasks {
    fn drop(&mut self) {
        if let Some(task) = self.worker.take() {
            task.abort();
        }
    }
}

impl ScheduledTasks {
    pub(crate) fn notify_changed(&self) {
        self.updates.send_replace(());
    }
    pub fn new(sqlite: Arc<SqliteKernel>) -> Self {
        Self {
            sqlite,
            updates: watch::channel(()).0,
            shell: None,
            worker: None,
        }
    }

    pub(crate) fn with_shell(mut self, shell: Arc<crate::ws_rpc_shell_store::ShellStore>) -> Self {
        if worker::recover(&self.sqlite).is_err() {
            tracing::warn!("Failed to recover interrupted scheduled tasks");
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            self.worker =
                Some(handle.spawn(worker::run(Arc::downgrade(&shell), self.updates.clone())));
        }
        self.shell = Some(shell);
        self
    }

    pub async fn dispatch(
        &self,
        method: &str,
        payload: Value,
        session: &AuthenticatedSession,
    ) -> Result<WsRpcOutcome, GatewayError> {
        crate::check_rpc_permission(method, session)?;
        let can_operate = session.has_scope("orchestration:operate");
        let scope = if method == "scheduledTasks.subscribe" {
            "orchestration:read"
        } else {
            "orchestration:operate"
        };
        if !session.has_scope(scope) {
            return Err(GatewayError::Forbidden {
                reason: format!("Missing {scope}."),
            });
        }
        let sqlite = self.sqlite.clone();
        match method {
            "scheduledTasks.subscribe" => {
                let mut updates = self.updates.subscribe();
                let initial = list(sqlite.clone(), can_operate).await?;
                let (tx, rx) = mpsc::channel(1);
                tokio::spawn(async move {
                    loop {
                        tokio::select! {
                            _=tx.closed()=>break,
                            result=updates.changed()=>if result.is_err(){break},
                        }
                        let Ok(permit) = tx.reserve().await else {
                            break;
                        };
                        updates.borrow_and_update();
                        let Ok(snapshot) = list(sqlite.clone(), can_operate).await else {
                            break;
                        };
                        permit.send(snapshot);
                    }
                });
                return Ok(WsRpcOutcome::LiveStream {
                    initial_chunks: vec![initial],
                    rx,
                    is_terminal: false,
                });
            }
            "scheduledTasks.listWebhookDeliveries" | "scheduledTasks.getWebhookDelivery" => {
                let detail = method == "scheduledTasks.getWebhookDelivery";
                return tokio::task::spawn_blocking(move || {
                    sqlite.read(|db| store::deliveries(db, &payload, detail))
                })
                .await
                .map_err(internal)?
                .map(WsRpcOutcome::Unary)
                .map_err(gateway);
            }
            "scheduledTasks.runNow" => {
                return self
                    .run_now(required(&payload, "id").map_err(gateway)?.to_owned())
                    .await
                    .map(WsRpcOutcome::Unary);
            }
            "scheduledTasks.upsert"
            | "scheduledTasks.delete"
            | "scheduledTasks.rotateWebhookToken"
            | "scheduledTasks.setEnabled" => {}
            _ => {
                return Err(GatewayError::UnknownMethod {
                    method: method.into(),
                });
            }
        }
        let shell = self.shell.clone();
        let method = method.to_owned();
        let updates = self.updates.clone();
        tokio::task::spawn_blocking(move || {
            let settings = shell
                .filter(|_| method == "scheduledTasks.upsert")
                .map(|s| crate::provider_option_sanitizer::selection_settings(s.home_dir()));
            let result = sqlite
                .submit_write(move |db| {
                    store::mutate(
                        db,
                        &method,
                        &payload,
                        settings.as_deref().unwrap_or(&Value::Null),
                    )
                })
                .map_err(gateway)?;
            updates.send_replace(());
            Ok(WsRpcOutcome::Unary(result))
        })
        .await
        .map_err(internal)?
    }
}

async fn list(sqlite: Arc<SqliteKernel>, visible: bool) -> Result<Value, GatewayError> {
    tokio::task::spawn_blocking(move || sqlite.read(|db| store::list(db, visible)))
        .await
        .map_err(internal)?
        .map_err(gateway)
}
