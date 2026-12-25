//! Session-scoped setup streams and managed Codex installation.
use crate::{
    GatewayError, auth::AuthenticatedSession, ws_rpc_settings::SettingsStore,
    ws_rpc_window::WsRpcOutcome,
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::{broadcast, mpsc, watch};

mod acp;
mod acp_catalog;
mod acp_import;
mod auth;
mod chat;
mod credit;
pub(crate) mod install;
mod profile;
#[cfg(test)]
mod tests;

type Result<T> = std::result::Result<T, GatewayError>;
fn bad(reason: &str) -> GatewayError {
    GatewayError::BadRequest {
        reason: reason.into(),
    }
}
fn denied() -> GatewayError {
    GatewayError::Forbidden {
        reason: "Provider setup unavailable for this caller.".into(),
    }
}
fn unavailable(reason: &str) -> GatewayError {
    GatewayError::ServiceUnavailable {
        reason: reason.into(),
    }
}
fn field<'a>(input: &'a Value, key: &str) -> Result<&'a str> {
    input[key]
        .as_str()
        .filter(|s| !s.is_empty() && s.trim() == *s)
        .ok_or_else(|| bad("Missing provider field."))
}

pub(crate) fn handles(method: &str) -> bool {
    matches!(
        method,
        "provider.skills.detail"
            | "provider.uploadFeedback"
            | "provider.consumeResetCredit"
            | "provider.auth.complete"
            | "provider.chatgpt.handoff.subscribe"
            | "provider.chatgpt.import-profile"
            | "server.listAcpRegistryProviders"
            | "server.setAcpRegistryProvider"
            | "server.disableAcpRegistryProvider"
            | "server.listAcpRegistrySessions"
            | "server.deleteAcpRegistrySession"
            | "server.importAcpRegistrySession"
            | "server.logoutAcpRegistry"
            | "server.acceptAcpRegistryUrlAuth"
            | "provider.auth.respond"
            | "provider.auth.removeMethod"
            | "provider.chatgpt.reconnect-profile"
            | "provider.resetContextCalibration"
            | "server.searchAcpRegistry"
            | "server.prepareAcpRegistryAgent"
            | "server.uninstallAcpRegistryManagedBinary"
            | "provider.skills.readBundledFile"
            | "provider.install.subscribe"
            | "provider.install.start"
            | "provider.install.cancel"
            | "provider.install.remove"
            | "server.updateProvider"
            | "provider.auth.subscribe"
            | "provider.auth.start"
            | "provider.auth.cancel"
            | "provider.auth.logout"
    )
}

fn stream(tx: &watch::Sender<Value>) -> WsRpcOutcome {
    let mut source = tx.subscribe();
    let initial = source.borrow_and_update().clone();
    let (sender, rx) = mpsc::channel(16);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _=sender.closed()=>break,
                changed=source.changed()=>{
                    if changed.is_err(){break;}
                    let state=source.borrow_and_update().clone();
                    if sender.send(state).await.is_err(){break;}
                }
            }
        }
    });
    WsRpcOutcome::LiveStream {
        initial_chunks: vec![initial],
        rx,
        is_terminal: false,
    }
}

pub(crate) struct ProviderRpc {
    environment_id: String,
    redemption: Mutex<std::collections::HashMap<PathBuf, Arc<tokio::sync::Mutex<Option<String>>>>>,
    home: PathBuf,
    settings: Arc<SettingsStore>,
    config: broadcast::Sender<Value>,
    installation: Arc<install::Installation>,
    auth: auth::Flows,
    profile_gate: Arc<Mutex<()>>,
    reservations: acp_catalog::Reservations,
    acp_gate: tokio::sync::Mutex<()>,
}

impl ProviderRpc {
    pub(crate) fn new(
        home: PathBuf,
        settings: Arc<SettingsStore>,
        config: broadcast::Sender<Value>,
        environment_id: String,
    ) -> Self {
        Self {
            environment_id,
            redemption: Default::default(),
            installation: Arc::new(install::Installation::new(&home)),
            home,
            settings,
            config,
            auth: Default::default(),
            profile_gate: Default::default(),
            reservations: Default::default(),
            acp_gate: Default::default(),
        }
    }

    pub(crate) async fn dispatch(
        &self,
        method: &str,
        input: &Value,
        session: &AuthenticatedSession,
        shell: &Arc<crate::ws_rpc_shell_store::ShellStore>,
    ) -> Result<WsRpcOutcome> {
        if session.is_mobile_access || session.is_mcp_client {
            return Err(denied());
        }
        if method == "provider.resetContextCalibration" {
            if !session.has_scope("settings:write") {
                return Err(denied());
            }
            let _guard = self.profile_gate.lock();
            return profile::reset(&self.home, input).map(WsRpcOutcome::Unary);
        }
        if method.starts_with("provider.skills.") {
            if !session.has_scope("orchestration:read") {
                return Err(denied());
            }
            let home = self.home.clone();
            let request = input.clone();
            let bundle = method == "provider.skills.readBundledFile";
            return tokio::task::spawn_blocking(move || {
                crate::provider_skills::detail(&home, &request, bundle)
            })
            .await
            .map_err(|_| unavailable("Skill service unavailable."))?
            .map(WsRpcOutcome::Unary);
        }
        let scope = if matches!(
            method,
            "provider.install.subscribe"
                | "server.searchAcpRegistry"
                | "server.listAcpRegistryProviders"
                | "server.listAcpRegistrySessions"
        ) {
            "orchestration:read"
        } else if matches!(
            method,
            "server.deleteAcpRegistrySession"
                | "server.importAcpRegistrySession"
                | "provider.uploadFeedback"
        ) {
            "orchestration:operate"
        } else {
            "providers:manage"
        };
        if !session.has_scope(scope) {
            return Err(denied());
        }
        if method == "provider.consumeResetCredit" {
            return credit::redeem(self, input).await.map(WsRpcOutcome::Unary);
        }
        if method == "provider.uploadFeedback" {
            let mut params = json!({"classification":"bug","includeLogs":true});
            if input.get("reason").is_some() {
                params["reason"] = json!(field(input, "reason")?);
            }
            let result = shell
                .upload_feedback(field(input, "threadId")?, params)
                .await?;
            return Ok(WsRpcOutcome::Unary(
                json!({"feedbackId":field(&result,"threadId")?}),
            ));
        }
        if method == "server.searchAcpRegistry" {
            return acp_catalog::search(&self.home, input)
                .await
                .map(WsRpcOutcome::Unary);
        }
        if method == "server.prepareAcpRegistryAgent" {
            return self
                .reservations
                .prepare(&self.home, field(input, "agentId")?)
                .map(WsRpcOutcome::Unary);
        }
        if method == "server.uninstallAcpRegistryManagedBinary" {
            return self
                .reservations
                .uninstall(&self.home, field(input, "agentId")?, &self.settings)
                .map(WsRpcOutcome::Unary);
        }
        if method.contains("AcpRegistry") && method != "server.acceptAcpRegistryUrlAuth" {
            let res = acp::dispatch(self, shell, method, input)
                .await
                .map(WsRpcOutcome::Unary)?;
            if matches!(
                method,
                "server.setAcpRegistryProvider"
                    | "server.disableAcpRegistryProvider"
                    | "server.logoutAcpRegistry"
            ) {
                shell.refresh_providers_from_settings(&self.settings.snapshot());
            }
            return Ok(res);
        }
        let settings = self.settings.snapshot();
        let update = method == "server.updateProvider";
        let id = if update && input.get("instanceId").is_none() {
            field(input, "provider")?
        } else {
            field(input, "instanceId")?
        };
        let entry = &settings["providerInstances"][id];
        if method == "provider.chatgpt.handoff.subscribe" {
            return chat::login::handoff(input);
        }
            if method == "provider.chatgpt.reconnect-profile" {
                if entry["driver"].as_str().unwrap_or(id) != "codex" {
                    return Err(denied());
                }
                let _guard = self.profile_gate.lock();
                let res = profile::reconnect(&self.home, id, field(input, "methodId")?)
                    .map(WsRpcOutcome::Unary)?;
                shell.refresh_providers_from_settings(&self.settings.snapshot());
                return Ok(res);
            }
        if matches!(
            method,
            "provider.auth.removeMethod"
                | "provider.auth.complete"
                | "provider.chatgpt.import-profile"
        ) {
            if entry["driver"].as_str().unwrap_or(id) != "codex" || entry["enabled"] == false {
                return Err(denied());
            }
            if method == "provider.chatgpt.import-profile" {
                if entry["config"]["setupMode"] != "managed" {
                    return Err(denied());
                }
                chat::verify_transfer(&input["profile"]).await?;
            }
            return self.auth.dispatch(self, shell, method, input, session);
        }
        if entry["driver"] == "acpRegistry"
            && (method.starts_with("provider.auth.") || method == "server.acceptAcpRegistryUrlAuth")
        {
            return self.auth.dispatch(self, shell, method, input, session);
        }
        if matches!(
            method,
            "server.acceptAcpRegistryUrlAuth" | "provider.auth.respond"
        ) {
            return Err(denied());
        }
        if entry["driver"].as_str().unwrap_or(id) != "codex"
            || update && input["provider"] != "codex"
        {
            return Err(unavailable("This setup operation only supports Codex."));
        }
        let config = &entry["config"];
        if config["setupMode"] != "managed"
            || config["binaryPath"]
                .as_str()
                .is_some_and(|s| !s.is_empty() && s != "codex")
        {
            return Err(bad("Choose managed Codex without a custom executable."));
        }
        if method.starts_with("provider.auth.") {
            return self.auth.dispatch(self, shell, method, input, session);
        }
        if method == "provider.install.subscribe" {
            return Ok(stream(&self.installation.state));
        }
        if method == "provider.install.cancel" {
            return self
                .installation
                .cancel(field(input, "operationId")?)
                .map(WsRpcOutcome::Unary);
        }
        if method == "provider.install.remove" {
            if self.auth.busy() {
                return Err(bad("Stop authentication before removing Codex."));
            }
            let root = self
                .home
                .join("tools/codex")
                .canonicalize()
                .map_err(|_| unavailable("Managed Codex unavailable."))?;
            if settings["providerInstances"]
                .as_object()
                .is_some_and(|instances| {
                    instances.values().any(|v| {
                        v["config"]["binaryPath"]
                            .as_str()
                            .and_then(|s| Path::new(s).canonicalize().ok())
                            .is_some_and(|p| p.starts_with(&root))
                    })
                })
            {
                return Err(bad("A provider uses a custom path inside managed Codex."));
            }
            let result = self.installation.remove()?;
            let _=self.config.send(json!({"version":1,"type":"providerStatuses","payload":snapshot(&self.home,&self.settings)}));
            return Ok(WsRpcOutcome::Unary(result));
        }
        if update
            && input
                .get("targetVersion")
                .is_some_and(|v| v != install::VERSION)
        {
            return Err(bad("Requested version is not an approved managed release."));
        }
        let (initial, mut changes) = self
            .installation
            .start(self.settings.clone(), self.config.clone())?;
        if !update {
            return Ok(WsRpcOutcome::Unary(initial));
        }
        loop {
            let state = changes.borrow_and_update().clone();
            if state["operationId"] != initial["operationId"] {
                return Err(unavailable("Provider update superseded."));
            }
            match state["phase"].as_str() {
                Some("succeeded") => {
                    return Ok(WsRpcOutcome::Unary(snapshot(&self.home, &self.settings)));
                }
                Some("cancelled" | "failed") => {
                    return Err(unavailable("Managed Codex update failed or cancelled."));
                }
                _ => changes
                    .changed()
                    .await
                    .map_err(|_| unavailable("Update worker stopped."))?,
            }
        }
    }
}

fn snapshot(home: &Path, settings: &SettingsStore) -> Value {
    json!({"providers":crate::provider_hydration::build_providers_snapshot_for_home(home,&settings.snapshot())})
}
