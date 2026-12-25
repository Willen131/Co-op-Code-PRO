//! Host account reads use only the configured environment's own stored credentials.
use crate::{
    AuthenticatedSession, GatewayError, ws_rpc::WsRpcOutcome, ws_rpc_settings::SettingsStore,
    ws_rpc_shell_store::ShellStore,
};
use coop_contracts::generated::ws_methods::client_guarded_rpc_scope;
use coop_server_runtime::ServerSecretStore;
use reqwest::{Client, RequestBuilder};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::sync::Mutex;

mod github;
pub(crate) mod pr_diff;
#[cfg(test)]
mod tests;
mod tracker;

type Result<T> = std::result::Result<T, GatewayError>;
type Output = Result<Value>;

pub(crate) fn supports(method: &str) -> bool {
    matches!(
        method,
        "issueTrackers.list"
            | "issueTrackers.connect"
            | "issueTrackers.bindProject"
            | "sourceControl.signInStart"
            | "sourceControl.signInWait"
            | "sourceControl.signInCancel"
            | "sourceControl.appAccess"
    )
}

fn invalid() -> GatewayError {
    GatewayError::BadRequest {
        reason: "Invalid tracker or source control account request".into(),
    }
}
fn failed() -> GatewayError {
    GatewayError::ServiceUnavailable {
        reason: "Could not verify or store the account".into(),
    }
}
fn text<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(invalid)
}

async fn response(request: RequestBuilder) -> Output {
    let mut res = request
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|_| failed())?;
    if !res.status().is_success() {
        return Err(failed());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(|_| failed())? {
        if bytes.len() + chunk.len() > 2 * 1024 * 1024 {
            return Err(failed());
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| failed())
}

struct Endpoints {
    login: String,
    api: String,
    linear: String,
    client_id: Option<String>,
}

pub(crate) struct ForgeAccess {
    urls: Endpoints,
    client: Option<Client>,
    pending: Mutex<Option<Arc<github::Pending>>>,
    tracker_lock: Mutex<()>,
}

impl Default for ForgeAccess {
    fn default() -> Self {
        let urls = Endpoints {
            login: "https://github.com".into(),
            api: "https://api.github.com".into(),
            linear: "https://api.linear.app/graphql".into(),
            client_id: std::env::var("COOP_CODE_GITHUB_APP_CLIENT_ID")
                .ok()
                .filter(|s| !s.trim().is_empty()),
        };
        let client = Client::builder()
            .user_agent("Co-op-Code")
            .https_only(true)
            .timeout(Duration::from_secs(25))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .ok();
        Self {
            urls,
            client,
            pending: Mutex::default(),
            tracker_lock: Mutex::default(),
        }
    }
}

impl ForgeAccess {
    fn http(&self) -> Result<&Client> {
        self.client.as_ref().ok_or_else(failed)
    }
    pub(crate) async fn dispatch(
        &self,
        method: &str,
        p: &Value,
        caller: &AuthenticatedSession,
        shell: &Arc<ShellStore>,
        settings: &Arc<SettingsStore>,
    ) -> Result<WsRpcOutcome> {
        let required = client_guarded_rpc_scope(method).unwrap_or("orchestration:read");
        if caller.is_mcp_client || !caller.has_scope(required) {
            return Err(GatewayError::Forbidden {
                reason: format!("{method} requires {required}"),
            });
        }
        let secrets = ServerSecretStore::new(shell.home_dir().join("userdata/secrets"))
            .map_err(|_| failed())?;
        let value = match method {
            "issueTrackers.list" | "issueTrackers.connect" | "issueTrackers.bindProject" => {
                let _lock = self.tracker_lock.lock().await;
                tracker::execute(self, method, p, &secrets, shell.sqlite()).await?
            }
            "sourceControl.appAccess"
            | "sourceControl.signInStart"
            | "sourceControl.signInCancel"
            | "sourceControl.signInWait" => {
                github::execute(self, method, p, &caller.session_id, &secrets, settings).await?
            }
            _ => return Err(invalid()),
        };
        if value.is_null() {
            Ok(WsRpcOutcome::UnaryVoid)
        } else {
            Ok(WsRpcOutcome::Unary(value))
        }
    }
}
