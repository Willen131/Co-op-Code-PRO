//! MCP tools use the verified session for every lookup. No caller-supplied RPC method is forwarded.
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::ws_rpc_shell_store::ShellStore;
use crate::{
    AuthenticatedSession, GatewayState,
    attachments::AttachmentStore,
    ws_rpc::{WsRpcDispatcher, WsRpcOutcome},
};
use coop_mcp::{
    McpCapability, McpClientAuthenticator, McpClientScope, McpError, McpInvocationScope,
    McpOAuthEngine, McpServerRouter, McpToolContext, McpToolHandler, McpToolSpec,
    registry::{BoxFuture, sha256_hex},
};
use parking_lot::Mutex;
use serde_json::{Value, json};

mod access;
mod message;
mod reads;
mod result_diet;
mod schema;
#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) mod tk_orchestrator;
#[cfg(not(test))]
mod tk_orchestrator;
mod tk_scm;
pub(crate) use tk_expert::generate_guide;
pub(crate) use tk_orchestrator::plan_durations;
pub(crate) use tk_scm::guides::guide as normalize_review_guide;
pub(crate) mod tk_expert;
mod tk_agent;
mod tk_preview;
mod tk_workflow;
pub(crate) use tk_workflow::stop_workflow;
mod tk_surface;
mod tk_thread_project;

pub(crate) type ResultValue = Result<Value, McpError>;

struct OAuth {
    env: String,
    engine: Arc<McpOAuthEngine>,
    services: Option<std::sync::Weak<Services>>,
}

fn host_tool_availability(services: &Services) -> (bool, bool) {
    if services.shell.is_none() {
        return (false, false);
    }
    let links = services
        .dispatcher
        .settings()
        .is_some_and(|s| s.snapshot()["linkedEnvironmentsEnabled"] == true);
    (links, services.dispatcher.projects().is_some())
}

impl McpClientAuthenticator for OAuth {
    fn authenticate(&self, token: &str, resource: &str) -> Option<McpInvocationScope> {
        use coop_mcp::oauth::McpAccess;
        let claims = self.engine.verify_bearer_token(token, resource)?;
        let access = claims.rtc.unwrap_or(McpAccess::ReadOnly);
        let is_peer_link = match claims.plk {
            None => false,
            Some(1) => true,
            Some(_) => return None,
        };
        let expected_method = if is_peer_link { "peer-link" } else { "mcp-oauth" };
        if claims.v != 1
            || claims.method != expected_method
            || claims.sub.trim().is_empty()
            || !claims.scopes.iter().any(|s| s == "orchestration:read")
            || claims
                .scopes
                .iter()
                .any(|s| !access.scopes().contains(&s.as_str()))
        {
            return None;
        }
        let ceiling = match access {
            McpAccess::ReadOnly | McpAccess::ApprovalRequired => "approval-required",
            McpAccess::AutoAcceptEdits => "auto-accept-edits",
            McpAccess::Auto => "auto",
            McpAccess::FullAccess => "full-access",
        };
        let (linked_environments, forge_available) = self
            .services
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .map_or((false, false), |host| host_tool_availability(&host));
        Some(McpInvocationScope {
            environment_id: self.env.clone(),
            request_namespace: format!("oauth:{}", sha256_hex(token)),
            thread: None,
            client: Some(McpClientScope {
                subject: claims.sub,
                scopes: claims.scopes,
                linked: is_peer_link,
                link_expires_at: is_peer_link
                    .then(|| crate::auth_schema::format_unix_secs_rfc3339(claims.exp as i64)),
                narrowed_runtime_mode: Some(ceiling.into()),
                narrowed_interaction_mode: Some("default".into()),
                sender_thread: None,
            }),
            capabilities: BTreeSet::from([McpCapability::Orchestration]),
            linked_environments,
            forge_available,
            issued_at_ms: claims.iat.saturating_mul(1000),
        })
    }
}

#[cfg(test)]
pub(crate) fn authenticate_oauth_for_test(
    env: &str,
    engine: Arc<McpOAuthEngine>,
    token: &str,
    resource: &str,
) -> Option<McpInvocationScope> {
    OAuth {
        env: env.to_owned(),
        engine,
        services: None,
    }
    .authenticate(token, resource)
}

struct Services {
    env: String,
    shell: Option<Arc<ShellStore>>,
    dispatcher: Arc<dyn WsRpcDispatcher>,
    attachments: Option<Arc<AttachmentStore>>,
    expert: tk_expert::Broker,
    guides: tk_scm::Guides,
    diet: coop_server_runtime::provider_execution::OutputDietStore,
    device_hub: Option<Arc<crate::DeviceHubProxy>>,
    owners: Mutex<HashMap<String, (String, Instant)>>,
}

#[derive(Clone, Copy)]
enum Route {
    Core,
    Thread,
    Scm,
    Orchestrator,
    Expert,
    Agent,
    Preview,
    Workflow,
    Surface,
}

struct Tool {
    route: Route,
    spec: &'static McpToolSpec,
    services: Arc<Services>,
    schema: Value,
}

pub fn register(router: &Arc<McpServerRouter>, state: &Arc<GatewayState>) {
    install_tools(router, state, None);
}

pub fn register_services(
    router: &Arc<McpServerRouter>,
    state: &Arc<GatewayState>,
    shell: Option<Arc<ShellStore>>,
) {
    match shell {
        Some(shell) => install_tools(router, state, Some(shell)),
        None => register(router, state),
    }
}

fn install_tools(
    router: &Arc<McpServerRouter>,
    state: &Arc<GatewayState>,
    shell: Option<Arc<ShellStore>>,
) {
    let dispatcher = &state.ws_rpc.dispatcher;
    let services = Arc::new(Services {
        env: state.environment_id.clone(),
        shell,
        dispatcher: Arc::clone(dispatcher),
        attachments: dispatcher.attachments(),
        expert: Default::default(),
        guides: Default::default(),
        diet: Default::default(),
        device_hub: Some(Arc::clone(&state.device_hub)),
        owners: Mutex::default(),
    });
    if !router.set_client_authenticator(Arc::new(OAuth {
        env: services.env.clone(),
        engine: Arc::clone(&state.mcp_oauth),
        services: Some(Arc::downgrade(&services)),
    })) {
        return;
    }
    let host = Arc::downgrade(&services);
    router.sessions().set_tool_availability(move || {
        host.upgrade()
            .map_or((false, false), |host| host_tool_availability(&host))
    });
    router.enable_tool_discovery();
    let services = &services;
    let installer = |route| {
        move |name: &str, mut properties: Value, required: &[&str]| {
            if let Some(spec) = coop_mcp::find_builtin_tool(name) {
                if spec.readonly
                    || name == "coop_thread_update"
                    || name.starts_with("coop_project_")
                {
                    properties["environmentId"] = json!({"type":"string","const":services.env});
                }
                router.register_tool(Arc::new(Tool {
                    spec,
                    route,
                    services: Arc::clone(services),
                    schema: json!({
                        "type":"object","properties":properties,
                        "required":required,"additionalProperties":false
                    }),
                }));
            }
        }
    };
    let install = installer(Route::Core);
    if dispatcher.projects().is_some() {
        reads::register(&install);
        if services.shell.is_some() {
            install("send_to_user",json!({"message":{"type":"string","minLength":1,"maxLength":4000}}), &["message"]);
            install(
                "coop_project_create",
                json!({"title":{"type":"string","minLength":1,"maxLength":128}}),
                &["title"],
            );
            install(
                "coop_project_update",
                json!({"projectId":{"type":"string","minLength":1},"title":{"type":"string","minLength":1,"maxLength":128}}),
                &["projectId", "title"],
            );
        }
        install(
            "coop_thread_update",
            json!({
                "threadId":{"type":"string","minLength":1}, "action":{"type":"string","enum":["rename"]},
                "title":{"type":"string","minLength":1,"maxLength":512},"clientRequestId":{"type":"string","minLength":1,"maxLength":256}
            }),
            &["threadId", "action", "title"],
        );
    }
    if services.attachments.is_some() {
        install(
            "coop_attachment_prepare_upload",
            json!({"upload":{
                "type":"object","required":["name","mimeType","sizeBytes"],"additionalProperties":false,
                "properties":{"type":{"enum":["image","file"]},"name":{"type":"string","minLength":1},"mimeType":{"type":"string","minLength":1},"sizeBytes":{"type":"integer","minimum":1}}
            }}),
            &["upload"],
        );
        install(
            "coop_attachment_discard",
            json!({"attachmentId":{"type":"string","minLength":1}}),
            &["attachmentId"],
        );
    }
    tk_thread_project::register(services, &installer(Route::Thread));
    tk_scm::register(services, &installer(Route::Scm));
    tk_orchestrator::register(services, &installer(Route::Orchestrator));
    tk_expert::register(services, &installer(Route::Expert));
    tk_agent::register(services, &installer(Route::Agent));
    tk_preview::register(services, &installer(Route::Preview));
    tk_workflow::register(services, &installer(Route::Workflow));
    tk_surface::register(services, &installer(Route::Surface));
}

pub(crate) fn invalid(reason: &str) -> McpError {
    McpError::InvalidRequest {
        reason: reason.into(),
    }
}

pub(crate) fn denied() -> McpError {
    McpError::Forbidden {
        reason: "Caller is not authorized for this operation.".into(),
    }
}

impl McpToolHandler for Tool {
    fn name(&self) -> &str {
        self.spec.name
    }
    fn description(&self) -> &str {
        self.spec.description
    }
    fn input_schema(&self) -> Value {
        self.schema.clone()
    }
    fn compact_signature(&self) -> Option<String> {
        Some(coop_server_runtime::provider_execution::OutputDietStore::compact_signature(
            self.name(), self.description(), self.input_schema(),
        ))
    }
    fn available(&self, scope: &McpInvocationScope) -> bool {
        scope.environment_id == self.services.env
            && (scope.thread.is_none() || self.services.dispatcher.projects().is_some())
    }
    fn call<'a>(&'a self, ctx: &'a McpToolContext, args: Value) -> BoxFuture<'a, ResultValue> {
        Box::pin(async move {
            let scope = &ctx.scope;
            if scope.environment_id != self.services.env
                || ctx.tool_name != self.name()
                || scope.authorize_tool_call(self.name()).is_err()
                || (!matches!(self.name(), "coop_environment_link" | "coop_environment_unlink")
                    && args.get("environmentId").is_some_and(|v| v != &scope.environment_id))
            {
                return Err(denied());
            }
            schema::validate_tool_args(&self.schema, &args)?;
            let services = &self.services;
            let name = self.spec.name;
            let data = match name {
                "coop_project_list" | "coop_project_read" | "coop_thread_list"
                | "coop_thread_search" | "coop_thread_read" => {
                    services.read(scope, name, &args).await?
                }
                "send_to_user" => message::send(services,scope,&args).await?,
                "coop_thread_update" => services.rename(scope, &args).await?,
                "coop_project_create" | "coop_project_update" => {
                    services.require_writes_environment(scope).await?;
                    let shell = services.shell.clone().ok_or_else(denied)?;
                    tokio::task::spawn_blocking(move || project(&shell, name, &args))
                        .await
                        .map_err(|_| invalid("Project service unavailable."))??
                }
                "coop_attachment_prepare_upload" | "coop_attachment_discard" => {
                    services.attachment(scope, name, &args).await?
                }
                _ => {
                    let result = match self.route {
                        Route::Thread => {
                            tk_thread_project::call(services, scope, name, &args).await
                        }
                        Route::Scm => tk_scm::call(services, scope, name, &args).await,
                        Route::Orchestrator => {
                            tk_orchestrator::call(services, scope, name, &args).await
                        }
                        Route::Expert => tk_expert::call(services, scope, name, &args).await,
                        Route::Agent => tk_agent::call(services, scope, name, &args).await,
                        Route::Preview => tk_preview::call(services, scope, name, &args).await,
                        Route::Workflow => tk_workflow::call(services, scope, name, &args).await,
                        Route::Surface => tk_surface::call(services, scope, name, &args).await,
                        Route::Core => None,
                    };
                    result.ok_or_else(denied)??
                }
            };
            result_diet::render(&services.diet, scope, name, data)
        })
    }
}

fn project(shell: &ShellStore, name: &str, args: &Value) -> ResultValue {
    let title = args["title"].as_str().ok_or_else(denied)?.trim();
    if title.chars().any(char::is_control) {
        return Err(invalid("Invalid title."));
    }
    if name == "coop_project_create" {
        let created = shell
            .create_new_project(title)
            .map_err(|_| invalid("Could not create project."))?;
        let snapshot = shell
            .shell_snapshot()
            .map_err(|_| invalid("Project unavailable."))?;
        return snapshot["projects"]
            .as_array()
            .and_then(|projects| projects.iter().find(|p| p["id"] == created["projectId"]))
            .cloned()
            .ok_or_else(|| invalid("Created project unavailable."));
    }
    shell
        .mutate_project(
            &json!({"type":"project.update","projectId":args["projectId"],
        "title":title,"commandId":format!("mcp:project:{}",crate::random_hex(16))}),
        )
        .map_err(|_| invalid("Could not update project."))
}

impl Services {
    async fn rpc(&self, scope: &McpInvocationScope, method: &str, payload: Value) -> ResultValue {
        let write = match method {
            "orchestration.subscribeShell"
            | "orchestration.searchThreads"
            | "orchestration.getThreadProjection" => false,
            "orchestration.dispatchCommand" if payload["type"] == "thread.metadata.update" => true,
            _ => return Err(denied()),
        };
        let permission = if write {
            "orchestration:operate"
        } else {
            "orchestration:read"
        };
        let (subject, auth_method, expires_at) = match (&scope.thread, &scope.client) {
            (None, Some(client))
                if !client.linked
                    && client.scopes.iter().any(|s| s == permission)
                    && (!write || scope.authorize_tool_call("coop_thread_update").is_ok()) =>
            {
                (
                    client.subject.clone(),
                    "mcp-oauth",
                    (scope.issued_at_ms / 1000 + coop_mcp::CLIENT_SESSION_TTL_SECS) as i64,
                )
            }
            (Some(thread), None)
                if !write
                    && scope.capabilities.contains(&McpCapability::Orchestration)
                    && !scope.is_read_only_leaf()
                    && !thread.thread_id.trim().is_empty()
                    && !thread.provider_instance_id.trim().is_empty() =>
            {
                (
                    thread.thread_id.clone(),
                    "mcp-provider",
                    crate::unix_now_secs() + 1,
                )
            }
            _ => return Err(denied()),
        };
        // This identity is local to one checked RPC. Never hand it to a WS connection.
        let session = AuthenticatedSession {
            session_id: scope.session_key().to_owned(),
            subject,
            method: auth_method.into(),
            scopes: vec![permission.into()],
            is_mcp_client: true,
            is_mobile_access: false,
            renewable: false,
            jkt: None,
            expires_at,
        };
        match self.dispatcher.dispatch(method, payload, &session).await {
            Ok(WsRpcOutcome::Unary(data)) => Ok(data),
            Ok(WsRpcOutcome::LiveStream {
                mut initial_chunks, ..
            }) if method == "orchestration.subscribeShell" => initial_chunks
                .iter_mut()
                .find_map(|v| v.get_mut("snapshot"))
                .map(Value::take)
                .ok_or_else(denied),
            _ => Err(invalid("Operation unavailable.")),
        }
    }

    async fn snapshot(&self, scope: &McpInvocationScope) -> ResultValue {
        self.rpc(scope, "orchestration.subscribeShell", json!({}))
            .await
    }

    async fn rename(&self, scope: &McpInvocationScope, args: &Value) -> ResultValue {
        let client = scope.client.as_ref().ok_or_else(denied)?;
        if !client.scopes.iter().any(|s| s == "settings:write") || args["action"] != "rename" {
            return Err(denied());
        }
        let tid = &args["threadId"];
        let title = args["title"].as_str().ok_or_else(denied)?.trim();
        let request = args["clientRequestId"]
            .as_str()
            .map_or_else(|| crate::random_hex(16), str::to_owned);
        let command_id = format!(
            "mcp:rename:{}",
            sha256_hex(&json!([scope.session_key(), tid, title, request]).to_string())
        );
        let payload = json!({"type":"thread.metadata.update","commandId":command_id,"threadId":tid,"title":title});
        let receipt = self
            .rpc(scope, "orchestration.dispatchCommand", payload)
            .await?;
        let projection = self
            .rpc(
                scope,
                "orchestration.getThreadProjection",
                json!({"threadId":tid}),
            )
            .await?;
        let thread = &projection["thread"];
        if thread["id"] != *tid || !receipt["sequence"].is_number() {
            return Err(invalid("Thread unavailable."));
        }
        Ok(
            json!({"threadId":tid,"action":"rename","commandId":command_id,"sequence":receipt["sequence"],
            "title":thread["title"],"titleRegeneration":thread["titleRegeneration"],
            "linkedPullRequest":thread["linkedPullRequest"],"updatedAt":thread["updatedAt"]}),
        )
    }

    async fn attachment(
        &self,
        scope: &McpInvocationScope,
        name: &str,
        args: &Value,
    ) -> ResultValue {
        let store = self.attachments.as_ref().ok_or_else(denied)?;
        if scope.thread.is_some() {
            self.require_live_caller_thread(scope).await?;
        }
        let mut owners = self.owners.lock();
        owners.retain(|_, (_, at)| at.elapsed() < Duration::from_secs(86400 + 600));
        match name {
            "coop_attachment_prepare_upload" => {
                let result = store
                    .create_upload_url(&args["upload"])
                    .map_err(|_| invalid("Invalid upload."))?;
                let id = result["attachmentId"].as_str().ok_or_else(denied)?;
                owners.insert(id.into(), (scope.session_key().into(), Instant::now()));
                Ok(result)
            }
            "coop_attachment_discard" => {
                let id = args["attachmentId"].as_str().ok_or_else(denied)?;
                if !owners
                    .get(id)
                    .is_some_and(|(key, _)| key == scope.session_key())
                {
                    return Err(denied());
                }
                store
                    .delete_pending(id)
                    .map_err(|_| invalid("Could not discard pending attachment."))?;
                owners.remove(id);
                Ok(json!({}))
            }
            _ => Err(denied()),
        }
    }
}
