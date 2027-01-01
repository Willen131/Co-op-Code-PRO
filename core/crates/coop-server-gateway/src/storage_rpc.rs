//! Local storage measurements, manual retention sweeps and report subscriptions.
//! Only fixed, managed directories and verified regular files are eligible for removal.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use coop_sqlite::SqliteKernel;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::{GatewayError, ws_rpc::WsRpcOutcome};

mod cache;
mod cargo_targets;
mod cleanup;
mod files;
#[cfg(test)]
mod tests;
mod worktree_cleanup;

pub struct StorageRpc {
    home: PathBuf,
    sqlite: Arc<SqliteKernel>,
    sweep: Mutex<()>,
    reports: Mutex<Latest>,
    database: Arc<Mutex<Latest>>,
}

#[derive(Default)]
struct Latest {
    value: Value,
    running: bool,
    subscribers: Vec<mpsc::Sender<Value>>,
}

impl Latest {
    fn subscribe(&mut self) -> WsRpcOutcome {
        let (tx, rx) = mpsc::channel(16);
        self.subscribers.retain(|tx| !tx.is_closed());
        self.subscribers.push(tx);
        WsRpcOutcome::LiveStream {
            initial_chunks: vec![self.value.clone()],
            rx,
            is_terminal: false,
        }
    }

    fn publish(&mut self, value: Value) {
        self.subscribers
            .retain(|tx| tx.try_send(value.clone()).is_ok());
        self.value = value;
    }
}

fn invalid(reason: &str) -> GatewayError {
    GatewayError::BadRequest {
        reason: reason.into(),
    }
}

fn unavailable(reason: &str) -> GatewayError {
    GatewayError::ServiceUnavailable {
        reason: reason.into(),
    }
}

impl StorageRpc {
    pub fn new(home: PathBuf, sqlite: Arc<SqliteKernel>) -> Self {
        Self {
            home,
            sqlite,
            sweep: Mutex::new(()),
            reports: Mutex::default(),
            database: Arc::default(),
        }
    }

    pub fn dispatch(&self, method: &str, payload: &Value) -> Result<WsRpcOutcome, GatewayError> {
        let dry_run = match payload.get("dryRun") {
            None => false,
            Some(Value::Bool(value)) => *value,
            _ => return Err(invalid("dryRun must be a boolean")),
        };
        match method {
            "server.listCaches" => Ok(WsRpcOutcome::Unary(cache::list(&self.home, &self.sqlite))),
            "server.clearCache" | "server.runStorageCleanup" => {
                let clear = method == "server.clearCache";
                if !payload.as_object().is_some_and(|fields| {
                    fields.keys().all(|k| k == "dryRun" || (clear && k == "id"))
                }) {
                    return Err(invalid("Unexpected storage cleanup parameters"));
                }
                let _guard = self.sweep.lock();
                if clear {
                    return cache::clear(&self.home, &payload["id"], dry_run)
                        .map(WsRpcOutcome::Unary);
                }
                let report = cleanup::run(&self.home, &self.sqlite, dry_run)?;
                if !dry_run {
                    self.reports.lock().publish(report.clone());
                }
                Ok(WsRpcOutcome::Unary(report))
            }
            "server.getStorageCleanupReport" => Ok(self.reports.lock().subscribe()),
            "server.getDatabaseStorage" => self.database_stream(),
            "server.reclaimDatabaseSpace" => {
                if !payload.as_object().is_some_and(|obj| obj.is_empty()) {
                    return Err(invalid("Unexpected database maintenance parameters"));
                }
                let _guard = self
                    .sweep
                    .try_lock()
                    .ok_or_else(|| unavailable("Storage maintenance already running"))?;
                if database_status(&self.home, &self.sqlite)?["canReclaim"] != true {
                    return Err(invalid(
                        "Database is unavailable or has no reclaimable pages",
                    ));
                }
                self.sqlite.reclaim_database_space().map_err(|err| {
                    GatewayError::ServiceUnavailable {
                        reason: format!("DatabaseReclaimError: {err}"),
                    }
                })?;
                self.database
                    .lock()
                    .publish(database_status(&self.home, &self.sqlite)?);
                Ok(WsRpcOutcome::Unary(Value::Null))
            }
            _ => Err(GatewayError::UnknownMethod {
                method: method.into(),
            }),
        }
    }

    fn database_stream(&self) -> Result<WsRpcOutcome, GatewayError> {
        let mut current = self.database.lock();
        let status = database_status(&self.home, &self.sqlite)?;
        if status != current.value {
            current.publish(status);
        }
        let start = !current.running;
        let stream = current.subscribe();
        if start && let Ok(runtime) = tokio::runtime::Handle::try_current() {
            current.running = true;
            let database = Arc::downgrade(&self.database);
            let sqlite = Arc::downgrade(&self.sqlite);
            let home = self.home.clone();
            runtime.spawn(async move {
                loop {
                    let Some(state) = database.upgrade() else {
                        break;
                    };
                    let clients = {
                        let mut current = state.lock();
                        current.subscribers.retain(|tx| !tx.is_closed());
                        if current.subscribers.is_empty() {
                            current.running = false;
                            return;
                        }
                        current.subscribers.clone()
                    };
                    drop(state);
                    let closed =
                        futures_util::future::join_all(clients.iter().map(|tx| tx.closed()));
                    tokio::select! {
                        _ = closed => continue,
                        _ = tokio::time::sleep(Duration::from_secs(60)) => {}
                    }
                    let (Some(state), Some(sqlite)) = (database.upgrade(), sqlite.upgrade()) else {
                        break;
                    };
                    let home = home.clone();
                    let result =
                        tokio::task::spawn_blocking(move || database_status(&home, &sqlite)).await;
                    if let Ok(Ok(status)) = result {
                        let mut current = state.lock();
                        if status != current.value {
                            current.publish(status);
                        }
                    }
                }
            });
        }
        Ok(stream)
    }
}

fn database_status(home: &Path, sqlite: &SqliteKernel) -> Result<Value, GatewayError> {
    let (path, size, pages, free, mode) = sqlite
        .read(|conn| {
            let path = conn.path().map(PathBuf::from);
            let stat = |sql| conn.query_row(sql, [], |row| row.get::<_, u64>(0));
            Ok((
                path,
                stat("PRAGMA page_size")?,
                stat("PRAGMA page_count")?,
                stat("PRAGMA freelist_count")?,
                stat("PRAGMA auto_vacuum")?,
            ))
        })
        .map_err(|_| unavailable("Could not inspect SQLite storage"))?;
    let Some(actual) = path.and_then(|p| p.canonicalize().ok()) else {
        return Ok(Value::Null);
    };
    if home
        .join("userdata/statev2.sqlite")
        .canonicalize()
        .ok()
        .as_ref()
        != Some(&actual)
    {
        return Ok(Value::Null);
    }
    let quoted = home
        .to_string_lossy()
        .replace('\'', if cfg!(windows) { "''" } else { "'\\''" });
    let command = format!("coop-server doctor --home-dir '{quoted}' --fix");
    Ok(json!({
        "databaseBytes": size * pages,
        "reclaimableBytes": size * free,
        "incrementalVacuumEnabled": mode == 2,
        "compactCommand": command,
        "canReclaim": mode == 0 || (mode == 2 && free > 0),
    }))
}
