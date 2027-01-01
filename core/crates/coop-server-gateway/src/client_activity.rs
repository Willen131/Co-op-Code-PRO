use crate::{
    AuthenticatedSession, GatewayError, WsRpcOutcome, ws_rpc_settings::SettingsStore,
    ws_rpc_shell_store::ShellStore,
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};
use tokio::sync::Notify;
mod streams;
#[cfg(test)]
mod tests;
mod triage;

type Result<T> = std::result::Result<T, GatewayError>;
fn bad(reason: &str) -> GatewayError {
    GatewayError::BadRequest {
        reason: reason.into(),
    }
}
fn fail() -> GatewayError {
    GatewayError::Internal {
        reason: "Client service unavailable.".into(),
    }
}
fn field<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .filter(|s| !s.is_empty() && *s == s.trim() && !s.chars().any(char::is_control))
        .ok_or_else(|| bad("Invalid client request."))
}

struct Lease {
    session: String,
    client: String,
    until: Instant,
    foreground: bool,
    scopes: Vec<Value>,
}

struct GlobalLeaseState {
    seen_any: bool,
    leases: VecDeque<(String, String, Instant, bool)>,
}

static GLOBAL_ACTIVITY: LazyLock<Mutex<GlobalLeaseState>> = LazyLock::new(|| {
    Mutex::new(GlobalLeaseState {
        seen_any: false,
        leases: VecDeque::new(),
    })
});
static GLOBAL_FOREGROUND_NOTIFY: LazyLock<Notify> = LazyLock::new(Notify::new);

pub(crate) fn any_foreground_active() -> bool {
    let now = Instant::now();
    let mut state = GLOBAL_ACTIVITY.lock();
    if !state.seen_any {
        return true;
    }
    state.leases.retain(|(_, _, until, _)| *until > now);
    state.leases.iter().any(|(_, _, _, fg)| *fg)
}

pub(crate) fn foreground_notified() -> tokio::sync::futures::Notified<'static> {
    GLOBAL_FOREGROUND_NOTIFY.notified()
}

#[derive(Default)]
pub(crate) struct Activity {
    leases: Mutex<VecDeque<Lease>>,
}
pub(crate) fn supports(method: &str) -> bool {
    matches!(
        method,
        "server.reportClientActivity"
            | "server.prepareTriage"
            | "server.checkSecretSource"
            | "orchestration.subscribeCommandOutput"
            | "orchestration.subscribePromptSuggestion"
    )
}
impl Activity {
    fn report(&self, input: &Value, session: &str, env: &str, now: Instant) -> Result<()> {
        let id = field(input, "clientId")?;
        let scopes = input["scopes"]
            .as_array()
            .filter(|v| v.len() <= 256)
            .ok_or_else(|| bad("Invalid scopes."))?;
        if id.encode_utf16().count() > 128
            || input.get("environmentId").is_some_and(|v| v != env)
            || !matches!(
                field(input, "clientKind")?,
                "web" | "desktop-renderer" | "mobile" | "unknown"
            )
            || !["focused", "visible", "recentlyInteracted"]
                .iter()
                .all(|k| input[*k].is_boolean())
            || input.get("ttlMs").is_some_and(|v| !v.is_number())
            || input.get("appState").is_some_and(|v| {
                !matches!(
                    v.as_str(),
                    Some("active" | "inactive" | "background" | "unknown")
                )
            })
            || input
                .get("lowPowerMode")
                .is_some_and(|v| !matches!(v.as_str(), Some("true" | "false" | "unknown")))
            || !field(input, "observedAt")?.contains('T')
        {
            return Err(bad("Invalid activity report."));
        }
        let mut copied = Vec::new();
        for scope in scopes {
            let ty = field(scope, "type")?;
            let mut record = json!({"type":ty});
            match ty {
                "provider-status" => {
                    if scope.get("instanceId").is_some() {
                        record["instanceId"] = json!(field(scope, "instanceId")?);
                    }
                }
                "server-config" | "diagnostics" => {}
                "thread" => record["threadId"] = json!(field(scope, "threadId")?),
                "git-refs" | "vcs-status" => {
                    record["cwd"] = json!(
                        scope["cwd"]
                            .as_str()
                            .ok_or_else(|| bad("Invalid activity path."))?
                    )
                }
                _ => return Err(bad("Invalid activity scope.")),
            }
            if record.to_string().len() > 8192 {
                return Err(bad("Invalid activity scope."));
            }
            copied.push(record);
        }
        let ttl = input["ttlMs"]
            .as_f64()
            .unwrap_or(45000.)
            .clamp(1000., 120000.) as u64;
        let mut entries = self.leases.lock();
        entries.retain(|v| v.until > now && (v.session != session || v.client != id));
        if entries.iter().filter(|v| v.session == session).count() >= 16
            && let Some(index) = entries.iter().position(|v| v.session == session)
        {
            entries.remove(index);
        }
        if entries.len() >= 1024 {
            entries.pop_front();
        }
        let foreground = input["visible"] == true
            && (input["focused"] == true || input["recentlyInteracted"] == true)
            && input["lowPowerMode"] != "true";
        let until = now + Duration::from_millis(ttl);
        entries.push_back(Lease {
            session: session.into(),
            client: id.into(),
            until,
            foreground,
            scopes: copied,
        });
        Ok(())
    }

    fn foreground(&self, session: &str, tid: &str, now: Instant) -> bool {
        let mut entries = self.leases.lock();
        entries.retain(|v| v.until > now);
        entries.iter().any(|v| {
            v.session == session
                && v.foreground
                && v.scopes
                    .iter()
                    .any(|s| s["type"] == "thread" && s["threadId"] == tid)
        })
    }

    pub(crate) async fn dispatch(
        &self,
        method: &str,
        payload: Value,
        session: &AuthenticatedSession,
        shell: &Arc<ShellStore>,
        settings: &Arc<SettingsStore>,
        env: &str,
    ) -> Result<WsRpcOutcome> {
        crate::check_rpc_permission(method, session)?;
        match method {
            "server.reportClientActivity" => {
                let now = Instant::now();
                self.report(&payload, &session.session_id, env, now)?;
                let ttl = payload["ttlMs"]
                    .as_f64()
                    .unwrap_or(45000.)
                    .clamp(1000., 120000.) as u64;
                let foreground = payload["visible"] == true
                    && (payload["focused"] == true || payload["recentlyInteracted"] == true)
                    && payload["lowPowerMode"] != "true";
                let client_id = payload["clientId"].as_str().unwrap_or("");
                {
                    let mut global = GLOBAL_ACTIVITY.lock();
                    global.seen_any = true;
                    global.leases.retain(|(s, c, u, _)| {
                        *u > now && (s != &session.session_id || c != client_id)
                    });
                    if global.leases.len() >= 1024 {
                        global.leases.pop_front();
                    }
                    global.leases.push_back((
                        session.session_id.clone(),
                        client_id.to_owned(),
                        now + Duration::from_millis(ttl),
                        foreground,
                    ));
                }
                if foreground {
                    GLOBAL_FOREGROUND_NOTIFY.notify_waiters();
                }
                Ok(WsRpcOutcome::UnaryVoid)
            }
            "server.prepareTriage" => {
                if session.is_mobile_access {
                    return Err(GatewayError::Forbidden {
                        reason: "server.prepareTriage is unavailable to mobile sessions".into(),
                    });
                }
                triage::prepare(shell.home_dir(), &payload)
                    .await
                    .map(WsRpcOutcome::Unary)
            }
            "server.checkSecretSource" => check_secret(shell, settings, &payload["source"])
                .await
                .map(WsRpcOutcome::Unary),
            "orchestration.subscribeCommandOutput" => {
                let tid = field(&payload, "threadId")?;
                streams::output(
                    shell,
                    tid,
                    field(&payload, "itemId")?,
                    self.foreground(&session.session_id, tid, Instant::now()),
                )
                .await
            }
            "orchestration.subscribePromptSuggestion" => {
                streams::suggestion(shell, settings, field(&payload, "threadId")?).await
            }
            _ => Err(GatewayError::UnknownMethod {
                method: method.into(),
            }),
        }
    }
}

async fn check_secret(
    shell: &ShellStore,
    settings: &SettingsStore,
    input: &Value,
) -> Result<Value> {
    let id = field(input, "provider")?;
    let reference = field(input, "reference")?;
    if id.len() > 64
        || !id.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric())
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        || reference.encode_utf16().count() > 1024
    {
        return Err(bad("Invalid secret reference."));
    }
    let settings = settings.snapshot();
    let provider = &settings["secretProviders"][id];
    if provider["kind"] == "one_password"
        && coop_server_runtime::is_op_reference(reference)
        && let Some(account) = provider["config"]["account"]
            .as_str()
            .filter(|v| !v.is_empty() && !v.starts_with('-'))
    {
        let resolver = coop_server_runtime::OnePasswordSecretInjector::new(
            shell.home_dir().join("userdata/tmp"),
            Some(account.to_owned()),
        );
        if let Ok(values) = resolver.resolve_batch(&[reference.to_owned()]).await
            && values
                .get(reference)
                .is_some_and(|v| !v.expose_secret().trim_ascii().is_empty())
        {
            return Ok(json!({"_tag":"Resolved"}));
        }
    }
    Ok(
        json!({"_tag":"Failed","detail":format!("Could not read this secret from \"{id}\". Check the provider's settings and that its store is unlocked.")}),
    )
}
