use crate::{
    AuthenticatedSession, GatewayError, WsRpcOutcome, auth_schema::format_unix_secs_rfc3339,
    settings_secrets::usage_monitor_slot, unix_now_secs, ws_rpc_settings::SettingsStore,
    ws_rpc_shell_store::ShellStore,
};
use coop_server_runtime::ServerSecretStore;
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};
use tokio::sync::{Mutex, mpsc, watch};
mod api;
mod history;
mod plans;
pub(crate) mod pricing;

const API: &[&str] = &[
    "openai",
    "anthropic",
    "deepseek",
    "openrouter",
    "kimi-cn",
    "kimi-global",
    "minimax-cn",
    "minimax-global",
    "xai",
    "vercel-ai-gateway",
    "aimlapi",
    "novita",
];
const PLANS: &[&str] = &[
    "minimax-plan-cn",
    "minimax-plan-global",
    "opencode-go",
    "glm-plan-cn",
    "glm-plan-global",
];
const LOCAL: &[&str] = &["codex", "claude", "antigravity"];
type Result<T> = std::result::Result<T, GatewayError>;
fn invalid(reason: &str) -> GatewayError {
    GatewayError::BadRequest {
        reason: reason.into(),
    }
}
fn failed() -> GatewayError {
    GatewayError::Internal {
        reason: "Usage monitor operation failed.".into(),
    }
}
pub(crate) fn supports(method: &str) -> bool {
    matches!(
        method,
        "server.getUsageSummary"
            | "server.usageMonitor"
            | "server.refreshUsageMonitor"
            | "server.refreshUsageRates"
            | "server.setUsageMonitorCredential"
            | "server.clearUsageMonitor"
    )
}
type Cache = BTreeMap<String, (Value, Value)>;
pub(crate) struct UsageRpc {
    lock: Mutex<()>,
    cache: watch::Sender<Cache>,
}
impl Default for UsageRpc {
    fn default() -> Self {
        Self {
            lock: Mutex::new(()),
            cache: watch::channel(BTreeMap::new()).0,
        }
    }
}
fn providers() -> impl Iterator<Item = &'static str> {
    API.iter().chain(LOCAL).chain(PLANS).copied()
}
fn source(settings: &Value, provider: &str) -> Option<Value> {
    let config = &settings["usageMonitoring"];
    let (tier, source, enabled, key) = if API.contains(&provider) {
        let enabled = config["api"][provider] == true;
        if !enabled && config["apiAdded"][provider] != true {
            return None;
        }
        (
            "api",
            "api",
            enabled,
            if provider == "xai" {
                config["xaiTeamId"].clone()
            } else {
                Value::Null
            },
        )
    } else {
        let group = &config["subscription"];
        let item = &group[provider];
        if item["added"] != true && item["enabled"] != true {
            return None;
        }
        let enabled = group["enabled"] == true
            && item["enabled"] == true
            && item["consentAt"].is_string()
            && group["consentAt"].is_string();
        let source = item["source"].as_str().unwrap_or(match provider {
            "codex" => "cli",
            "claude" | "antigravity" => "local",
            _ => "api",
        });
        (
            "subscription",
            source,
            enabled,
            json!([group["consentAt"], item["consentAt"]]),
        )
    };
    Some(
        json!({"provider":provider,"tier":tier,"source":source,"status":if enabled{"ready"}else{"disabled"},
        "checkedAt":null,"amounts":[],"accounts":[],"key":key}),
    )
}
fn snapshot(settings: &Value, cache: &Cache) -> Value {
    Value::Array(
        providers()
            .filter_map(|p| {
                let mut selected = source(settings, p)?;
                if let Some((key, value)) = cache.get(p)
                    && key == &selected
                {
                    return Some(value.clone());
                }
                selected.as_object_mut()?.remove("key");
                Some(selected)
            })
            .collect(),
    )
}
impl UsageRpc {
    pub(crate) fn settings_changed(&self) {
        self.cache.send_modify(|_| {});
    }
    pub(crate) async fn dispatch(
        &self,
        method: &str,
        payload: Value,
        session: &AuthenticatedSession,
        shell: &Arc<ShellStore>,
        settings: &Arc<SettingsStore>,
    ) -> Result<WsRpcOutcome> {
        crate::check_rpc_permission(method, session)?;
        let home = shell.home_dir().to_owned();
        match method {
            "server.usageMonitor" => {
                let mut changes = self.cache.subscribe();
                let initial = snapshot(&settings.snapshot(), &changes.borrow_and_update());
                let (tx, rx) = mpsc::channel(1);
                let settings = settings.clone();
                tokio::spawn(async move {
                    loop {
                        tokio::select! {
                            _=tx.closed()=>return,
                            result=changes.changed()=>if result.is_err(){return;}
                        }
                        let Ok(permit) = tx.reserve().await else {
                            return;
                        };
                        permit.send(snapshot(&settings.snapshot(), &changes.borrow_and_update()));
                    }
                });
                return Ok(WsRpcOutcome::LiveStream {
                    initial_chunks: vec![initial],
                    rx,
                    is_terminal: false,
                });
            }
            "server.getUsageSummary" => {
                let settings = settings.snapshot();
                return tokio::task::spawn_blocking(move || {
                    history::summary(&home, &payload, &settings)
                })
                .await
                .map_err(|_| failed())?
                .map(WsRpcOutcome::Unary);
            }
            "server.refreshUsageRates" => {
                return history::refresh(&home).await.map(WsRpcOutcome::Unary);
            }
            _ => {}
        }
        let _guard = self.lock.lock().await;
        let store = ServerSecretStore::new(home.join("userdata/secrets")).map_err(|_| failed())?;
        let current = settings.snapshot();
        match method {
            "server.setUsageMonitorCredential" => {
                let id = payload["provider"]
                    .as_str()
                    .filter(|s| API.contains(s) || PLANS.contains(s))
                    .ok_or_else(|| invalid("Invalid credential provider."))?;
                let slot = usage_monitor_slot(id);
                match payload.get("key") {
                    Some(Value::Null) => {
                        store.delete(&slot).map_err(|_| failed())?;
                    }
                    Some(Value::String(raw))
                        if (1..=1024).contains(&raw.len())
                            && raw.bytes().all(|b| b.is_ascii_graphic()) =>
                    {
                        store.set(&slot, raw.as_bytes()).map_err(|_| failed())?;
                    }
                    _ => return Err(invalid("Invalid usage credential.")),
                }
                self.cache.send_modify(|m| {
                    m.remove(id);
                });
            }
            "server.clearUsageMonitor" => {
                let mut patch = json!({"api":{},"apiAdded":{},"subscription":{"enabled":false,"consentAt":null}});
                for id in providers() {
                    let added = source(&current, id).is_some();
                    if API.contains(&id) {
                        patch["api"][id] = json!(false);
                        patch["apiAdded"][id] = json!(added);
                    } else {
                        patch["subscription"][id] =
                            json!({"added":added,"enabled":false,"consentAt":null});
                    }
                }
                settings.apply_patch(&json!({"usageMonitoring":patch}))?;
                self.cache.send_replace(BTreeMap::new());
                for id in API.iter().chain(PLANS) {
                    store
                        .delete(&usage_monitor_slot(id))
                        .map_err(|_| failed())?;
                }
            }
            "server.refreshUsageMonitor" => {
                let tier = payload["tier"]
                    .as_str()
                    .filter(|v| matches!(*v, "api" | "subscription"))
                    .ok_or_else(|| invalid("Invalid monitor tier."))?;
                for id in providers() {
                    let Some(selected) = source(&current, id)
                        .filter(|s| s["tier"] == tier && s["status"] == "ready")
                    else {
                        continue;
                    };
                    let mut next = selected.clone();
                    next.as_object_mut().ok_or_else(failed)?.remove("key");
                    let status = if id == "xai"
                        && current["usageMonitoring"]["xaiTeamId"]
                            .as_str()
                            .is_none_or(|s| s.is_empty())
                    {
                        "missingTeam"
                    } else if tier == "api" || (PLANS.contains(&id) && selected["source"] == "api")
                    {
                        if let Some(key) =
                            store.get(&usage_monitor_slot(id)).map_err(|_| failed())?
                        {
                            api::read(
                                id,
                                key.expose_secret(),
                                &current["usageMonitoring"],
                                &mut next,
                            )
                            .await
                        } else {
                            "missingKey"
                        }
                    } else {
                        "unsupported"
                    };
                    if source(&settings.snapshot(), id).as_ref() != Some(&selected) {
                        continue;
                    }
                    next["status"] = json!(status);
                    next["checkedAt"] = json!(format_unix_secs_rfc3339(unix_now_secs()));
                    self.cache.send_modify(|m| {
                        if status == "unavailable"
                            && m.get(id)
                                .is_some_and(|(k, v)| k == &selected && v["status"] == "ok")
                        {
                            return;
                        }
                        m.insert(id.into(), (selected, next));
                    });
                }
            }
            _ => {
                return Err(GatewayError::UnknownMethod {
                    method: method.into(),
                });
            }
        }
        Ok(WsRpcOutcome::UnaryVoid)
    }
}
