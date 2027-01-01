//! Driver-wide installation progress with instance-specific local executable discovery.
use super::*;
use crate::provider_hydration::refresh_antigravity_version;
use crate::ws_rpc_shell_store::ShellStore;
use coop_server_runtime::provider_execution::programs::antigravity_executable;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

mod archive;
mod package;
mod storage;
#[cfg(test)]
mod tests;

fn invalid() -> GatewayError {
    unavailable("Antigravity package unavailable or invalid.")
}

pub(super) fn capable(home: &Path, settings: &Value, id: &str, action: &str) -> bool {
    crate::provider_hydration::build_providers_snapshot_for_home(home, settings)
        .iter()
        .any(|p| {
            p["instanceId"] == id && p["driver"] == "antigravity" && p["setup"][action] == true
        })
}

fn custom(config: &Value) -> bool {
    config["binaryPath"]
        .as_str()
        .is_some_and(|s| !s.trim().is_empty())
}

fn idle() -> Value {
    json!({"driver":"antigravity","phase":"idle","operationId":null,
        "version":null,"installedVersion":null,"executablePath":null,"source":null,
        "downloadedBytes":0,"totalBytes":null,"message":null,"canRemove":false})
}

async fn discover(home: &Path, id: &str, config: &Value) -> Value {
    let mut state = idle();
    let version = refresh_antigravity_version(home, id, config).await;
    if let Some(path) = antigravity_executable(home, config) {
        let managed = !custom(config) && storage::managed(home, &path);
        state["source"] = json!(if managed { "managed" } else { "local" });
        state["executablePath"] = json!(path);
        state["installedVersion"] = json!(version);
        state["version"] = json!(version);
        state["canRemove"] = json!(managed);
    }
    state
}

struct Operation {
    id: String,
    // None after commit or during removal. No cancellation can undo a committed change.
    cancel: Option<CancellationToken>,
}
pub(super) struct Installation {
    state: watch::Sender<Value>,
    active: Mutex<Option<Operation>>,
}
impl Default for Installation {
    fn default() -> Self {
        Self {
            state: watch::channel(idle()).0,
            active: Default::default(),
        }
    }
}

struct Job {
    home: PathBuf,
    id: String,
    settings: Arc<SettingsStore>,
    shell: Arc<ShellStore>,
    config: broadcast::Sender<Value>,
    auth: Arc<auth::Flows>,
    setup_gate: Arc<Mutex<()>>,
}

impl Job {
    fn publish(&self) {
        self.shell
            .refresh_providers_from_settings(&self.settings.snapshot());
        let _=self.config.send(json!({"version":1,"type":"providerStatuses","payload":snapshot(&self.home,&self.settings)}));
    }
    fn check_unused(&self) -> Result<()> {
        let settings = self.settings.snapshot();
        let busy = self
            .shell
            .sqlite()
            .read(|db| {
                let mut stmt = db.prepare(
                    "SELECT DISTINCT coalesce(provider_instance_id,provider)
                FROM orchestration_v2_projection_runs
                WHERE status IN ('starting','preparing','running','waiting','awaiting_approval')",
                )?;
                for id in stmt.query_map([], |r| r.get::<_, String>(0))? {
                    let id = id?;
                    let entry = &settings["providerInstances"][&id];
                    if entry["driver"].as_str().unwrap_or(&id) == "antigravity" {
                        return Ok(true);
                    }
                }
                Ok(false)
            })
            .map_err(|_| denied())?;
        if busy {
            return Err(bad(
                "Stop active Antigravity sessions before removing the runtime.",
            ));
        }
        storage::check_references(&self.home, &settings)
    }
}

impl Installation {
    pub(super) async fn dispatch(
        self: &Arc<Self>,
        service: &ProviderRpc,
        shell: &Arc<ShellStore>,
        method: &str,
        input: &Value,
        id: &str,
        settings: &Value,
    ) -> Result<WsRpcOutcome> {
        let entry = &settings["providerInstances"][id];
        let config = &entry["config"];
        if method == "provider.install.subscribe" {
            let before = self.state.borrow()["operationId"].clone();
            let discovered = discover(&service.home, id, config).await;
            if custom(config) {
                return Ok(mapped_stream(&self.state, move |_| discovered.clone()));
            }
            let active = self.active.lock();
            if active.is_none() && self.state.borrow()["operationId"] == before {
                self.state.send_if_modified(|s| {
                    let old = s.clone();
                    for key in ["installedVersion", "source", "executablePath", "canRemove"] {
                        s[key] = discovered[key].clone();
                    }
                    if s["phase"] == "idle" {
                        s["version"] = discovered["version"].clone();
                    }
                    *s != old
                });
            }
            return Ok(stream(&self.state));
        }
        if method == "provider.install.cancel" {
            return self
                .cancel(field(input, "operationId")?)
                .map(WsRpcOutcome::Unary);
        }
        if custom(config) || !capable(&service.home, settings, id, "canInstall") {
            return Err(bad(
                "Select automatic Antigravity installation without a custom binary path.",
            ));
        }
        let job = Job {
            home: service.home.clone(),
            id: id.into(),
            settings: service.settings.clone(),
            shell: shell.clone(),
            config: service.config.clone(),
            auth: service.auth.clone(),
            setup_gate: service.setup_gate.clone(),
        };
        if method == "provider.install.remove" {
            {
                let _gate = service.setup_gate.lock();
                let mut active = self.active.lock();
                if active.is_some() || service.auth.busy() {
                    return Err(bad("Stop installation and authentication before removal."));
                }
                job.check_unused()?;
                storage::remove(&job.home)?;
                *active = Some(Operation {
                    id: crate::random_hex(16),
                    cancel: None,
                });
            }
            // Finish refreshing even when the requesting connection goes away.
            let installation = self.clone();
            return tokio::spawn(async move {
                let state = discover(
                    &job.home,
                    &job.id,
                    &job.settings.snapshot()["providerInstances"][&job.id]["config"],
                )
                .await;
                job.publish();
                installation.finish(state.clone());
                WsRpcOutcome::Unary(state)
            })
            .await
            .map_err(|_| invalid());
        }
        let target = input
            .get("targetVersion")
            .map(|_| field(input, "targetVersion").map(str::to_owned))
            .transpose()?;
        let (initial, mut changes) = self.start(job, target)?;
        if method == "server.updateProvider" {
            return await_update(&service.home, &service.settings, initial, &mut changes).await;
        }
        Ok(WsRpcOutcome::Unary(initial))
    }

    fn cancel(&self, id: &str) -> Result<Value> {
        let active = self.active.lock();
        let token = active
            .as_ref()
            .filter(|op| op.id == id)
            .and_then(|op| op.cancel.as_ref())
            .ok_or_else(|| bad("Unknown installation operation."))?;
        token.cancel();
        Ok(self.state.borrow().clone())
    }

    fn finish(&self, state: Value) {
        let mut active = self.active.lock();
        self.state.send_replace(state);
        *active = None;
    }

    fn start(
        self: &Arc<Self>,
        job: Job,
        target: Option<String>,
    ) -> Result<(Value, watch::Receiver<Value>)> {
        let mut active = self.active.lock();
        if active.is_some() {
            return Err(bad("Antigravity installation already running."));
        }
        let token = CancellationToken::new();
        let id = crate::random_hex(16);
        *active = Some(Operation {
            id: id.clone(),
            cancel: Some(token.clone()),
        });
        let mut state = idle();
        state["phase"] = json!("downloading");
        state["operationId"] = json!(id);
        state["version"] = json!(target);
        {
            let previous = self.state.borrow();
            for key in ["installedVersion", "source", "executablePath", "canRemove"] {
                state[key] = previous[key].clone();
            }
        }
        self.state.send_replace(state.clone());
        let rx = self.state.subscribe();
        let installation = self.clone();
        tokio::spawn(async move {
            let prepared = tokio::time::timeout(
                Duration::from_secs(600),
                package::prepare(&job.home, &installation.state, &token, target.as_deref()),
            )
            .await
            .unwrap_or_else(|_| Err(invalid()));
            let cancelled = {
                let mut guard = installation.active.lock();
                if let Some(op) = guard.as_mut() {
                    op.cancel = None;
                }
                token.is_cancelled()
            };
            let phase = if cancelled {
                drop(prepared);
                "cancelled"
            } else if let Ok(stage) = prepared {
                let home = job.home.clone();
                let id = job.id.clone();
                let store = job.settings.clone();
                let committed = tokio::task::spawn_blocking(move || {
                    let previous = storage::current(&home);
                    stage.activate(&store.snapshot(), &id)?;
                    Ok::<_, GatewayError>(previous)
                })
                .await;
                if let Ok(Ok(previous)) = committed {
                    let _gate = job.setup_gate.lock();
                    if let Some(path) = previous
                        && !job.auth.busy()
                        && job.check_unused().is_ok()
                    {
                        storage::retire(&job.home, &path);
                    }
                    "succeeded"
                } else {
                    "failed"
                }
            } else {
                "failed"
            };
            let settings = job.settings.snapshot();
            let mut result = discover(
                &job.home,
                &job.id,
                &settings["providerInstances"][&job.id]["config"],
            )
            .await;
            {
                let progress = installation.state.borrow();
                for key in ["operationId", "version", "downloadedBytes", "totalBytes"] {
                    result[key] = progress[key].clone();
                }
            }
            result["phase"] = json!(phase);
            if phase == "failed" {
                result["message"] =
                    json!("No verified Antigravity package available or installation failed.");
            }
            job.publish();
            installation.finish(result);
        });
        Ok((state, rx))
    }
}
