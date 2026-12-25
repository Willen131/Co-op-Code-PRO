use super::*;
use std::{collections::HashMap, process::Stdio, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
pub(super) struct Flows(Mutex<HashMap<String, Arc<Flow>>>);
struct Flow {
    callback: chat::login::Slot,
    state: watch::Sender<Value>,
    owner: Mutex<Option<(String, String, CancellationToken)>>,
    consent: Mutex<Option<(String, tokio::sync::oneshot::Sender<bool>)>>,
}
pub(super) fn authorization_url(line: &str) -> Option<&str> {
    line.split_whitespace().find(|s| {
        s.len() <= 16384
            && reqwest::Url::parse(s).is_ok_and(|u| {
                u.scheme() == "https"
                    && u.host_str() == Some("auth.openai.com")
                    && u.username().is_empty()
                    && u.password().is_none()
            })
    })
}
fn idle(id: &str) -> Value {
    json!({"instanceId":id,"phase":"idle","flowId":null,"authorizationUrl":null,"expiresAt":null,"message":null,"interaction":null,"credentialOwner":"provider"})
}

impl Flows {
    pub(super) fn busy(&self) -> bool {
        self.0
            .lock()
            .values()
            .any(|flow| flow.owner.lock().is_some())
    }
    pub(super) fn dispatch(
        &self,
        service: &ProviderRpc,
        shell: &Arc<crate::ws_rpc_shell_store::ShellStore>,
        method: &str,
        input: &Value,
        session: &AuthenticatedSession,
    ) -> Result<WsRpcOutcome> {
        let home = service.home.as_path();
        let settings = service.settings.clone();
        let config = service.config.clone();
        let id = field(input, "instanceId")?;
        if session.session_id.is_empty()
            || id.len() > 64
            || !id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        {
            return Err(denied());
        }
        let flow = self
            .0
            .lock()
            .entry(id.into())
            .or_insert_with(|| {
                Arc::new(Flow {
                    callback: Default::default(),
                    state: watch::channel(idle(id)).0,
                    owner: Mutex::new(None),
                    consent: Default::default(),
                })
            })
            .clone();
        if method == "provider.auth.subscribe" {
            // Never share future authorization URLs with a different client.
            let owner = session.session_id.clone();
            let mut source = flow.state.subscribe();
            let state = source.borrow_and_update().clone();
            let initial = redacted(&flow, &owner, &state);
            let (sender, rx) = mpsc::channel(16);
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _=sender.closed()=>break,
                        changed=source.changed()=>{
                            if changed.is_err(){break;}
                            let state=source.borrow_and_update().clone();
                            let packet=redacted(&flow,&owner,&state);
                            if sender.send(packet).await.is_err(){break;}
                        }
                    }
                }
            });
            return Ok(WsRpcOutcome::LiveStream {
                initial_chunks: vec![initial],
                rx,
                is_terminal: false,
            });
        }
        let mut guard = flow.owner.lock();
        if method == "provider.auth.complete" {
            if !guard.as_ref().is_some_and(|(owner, key, token)| {
                owner == &session.session_id && input["flowId"] == *key && !token.is_cancelled()
            }) {
                return Err(denied());
            }
            chat::login::complete(&flow.callback, field(input, "callbackUrl")?)?;
            flow.state
                .send_modify(|s| chat::login::interaction(s, None, true));
            return Ok(WsRpcOutcome::Unary(flow.state.borrow().clone()));
        }
        if matches!(
            method,
            "server.acceptAcpRegistryUrlAuth" | "provider.auth.respond"
        ) {
            let legacy = method == "server.acceptAcpRegistryUrlAuth";
            let interaction = field(
                input,
                if legacy {
                    "elicitationId"
                } else {
                    "interactionId"
                },
            )?;
            let accept = if legacy {
                true
            } else {
                if input["response"]["type"] != "browser" {
                    return Err(denied());
                }
                match input["response"]["action"].as_str() {
                    Some("accept") => true,
                    Some("decline") => false,
                    _ => return Err(denied()),
                }
            };
            let authorized = guard.as_ref().is_some_and(|(owner, key, token)| {
                !token.is_cancelled()
                    && owner == &session.session_id
                    && (legacy || input["flowId"] == *key)
            });
            let mut pending = flow.consent.lock();
            let accepted = authorized
                && pending.as_ref().is_some_and(|(key, _)| key == interaction)
                && pending
                    .take()
                    .is_some_and(|(_, sender)| sender.send(accept).is_ok());
            if legacy {
                return Ok(WsRpcOutcome::Unary(json!({"accepted":accepted})));
            }
            if !accepted {
                return Err(denied());
            }
            return Ok(WsRpcOutcome::Unary(flow.state.borrow().clone()));
        }
        if method == "provider.auth.cancel" {
            let key = field(input, "flowId")?;
            let (_, _, token) = guard
                .as_ref()
                .filter(|(owner, flow, _)| owner == &session.session_id && key == flow)
                .ok_or_else(denied)?;
            token.cancel();
            return Ok(WsRpcOutcome::Unary(flow.state.borrow().clone()));
        }
        if guard.is_some() {
            return Err(bad("Sign-in already in progress."));
        }
        if method == "provider.auth.removeMethod" {
            let _gate = service.profile_gate.lock();
            let state = profile::remove(home, id, field(input, "methodId")?)?;
            flow.state.send_replace(state.clone());
            return Ok(WsRpcOutcome::Unary(state));
        }
        if method == "provider.chatgpt.import-profile" {
            let _gate = service.profile_gate.lock();
            profile::adopt(home, id, shell, &input["profile"])?;
            let mut state = idle(id);
            state["phase"] = json!("succeeded");
            state["credentialOwner"] = json!("coop");
            flow.state.send_replace(state.clone());
            let _ = config.send(
                json!({"version":1,"type":"providerStatuses","payload":snapshot(home,&settings)}),
            );
            return Ok(WsRpcOutcome::Unary(state));
        }
        let entry = settings.snapshot()["providerInstances"][id].clone();
        if entry["driver"] == "acpRegistry" {
            let key = crate::random_hex(16);
            let token = CancellationToken::new();
            let logout = method == "provider.auth.logout";
            let selected = input["methodId"].as_str().map(str::to_owned);
            let mut initial = idle(id);
            initial["flowId"] = json!(key);
            initial["phase"] = json!("starting");
            *guard = Some((session.session_id.clone(), key, token.clone()));
            flow.state.send_replace(initial.clone());
            drop(guard);
            let home = home.to_owned();
            tokio::spawn(async move {
                let phase = tokio::select! {
                    biased;
                    _=token.cancelled()=>"cancelled",
                    result=tokio::time::timeout(Duration::from_secs(300),acp_login(&flow,&home,&entry,selected.as_deref(),logout))=>if matches!(result,Ok(Ok(()))){"succeeded"}else{"failed"}
                };
                let mut owner = flow.owner.lock();
                flow.consent.lock().take();
                flow.state.send_modify(|s| {
                    s["phase"] = json!(phase);
                    s["authorizationUrl"] = Value::Null;
                    s["interaction"] = Value::Null;
                    if phase == "failed" {
                        s["message"] = json!("ACP authentication failed.");
                    }
                });
                *owner = None;
                drop(owner);
                let _=config.send(json!({"version":1,"type":"providerStatuses","payload":snapshot(&home,&settings)}));
            });
            return Ok(WsRpcOutcome::Unary(initial));
        }
        let saved_session = {
            let _gate = service.profile_gate.lock();
            profile::active_session(home, id, method == "provider.auth.logout")?
        };
        if method == "provider.auth.logout"
            && let Some(credentials) = saved_session.as_ref()
        {
            let token = CancellationToken::new();
            let key = crate::random_hex(16);
            let mut initial = idle(id);
            initial["flowId"] = json!(key);
            initial["phase"] = json!("verifying");
            initial["credentialOwner"] = json!("coop");
            *guard = Some((session.session_id.clone(), key, token.clone()));
            flow.state.send_replace(initial.clone());
            drop(guard);
            let credentials = credentials.clone();
            let home = home.to_owned();
            tokio::spawn(async move {
                let confirmed = tokio::select! {
                    _=token.cancelled()=>false,
                    result=chat::revoke(&credentials)=>result.is_ok(),
                };
                let mut owner = flow.owner.lock();
                flow.state.send_modify(|s| {
                    s["phase"] = json!("succeeded");
                    if !confirmed {
                        s["message"] =
                            json!("Signed out locally. Remote revocation could not be confirmed.");
                    }
                });
                *owner = None;
                let _=config.send(json!({"version":1,"type":"providerStatuses","payload":snapshot(&home,&settings)}));
            });
            return Ok(WsRpcOutcome::Unary(initial));
        }
        let selected = input["methodId"].as_str().unwrap_or("chatgpt");
        if method == "provider.auth.start"
            && (saved_session.is_some()
                || input["callbackMode"] == "client"
                || input.get("methodId").is_some()
                || input.get("returnUrl").is_some())
        {
            if !matches!(selected, "chatgpt" | "chatgpt-change-account")
                && !selected.starts_with("chatgpt-profile:")
            {
                return Err(denied());
            }
            let gate = service.profile_gate.clone();
            let saved = {
                let _gate = gate.lock();
                profile::reconnect(home, id, selected)?
            };
            let key = crate::random_hex(16);
            let token = CancellationToken::new();
            let mut initial = idle(id);
            initial["phase"] = json!("starting");
            initial["flowId"] = json!(key);
            initial["credentialOwner"] = json!("coop");
            *guard = Some((session.session_id.clone(), key, token.clone()));
            flow.state.send_replace(initial.clone());
            drop(guard);
            let id = id.to_owned();
            let manual = input["callbackMode"] == "client";
            let environment = service.environment_id.clone();
            let home = home.to_owned();
            let shell = shell.clone();
            tokio::spawn(async move {
                let run = chat::login::sign_in(
                    &environment,
                    &saved,
                    manual,
                    Some(&flow.callback),
                    |url| {
                        flow.state
                            .send_modify(|v| chat::login::interaction(v, url, true));
                    },
                );
                let result = tokio::select! {
                    biased;
                    _=token.cancelled()=>None,
                    result=tokio::time::timeout(Duration::from_secs(600),run)=>result.ok().and_then(|v|v.ok()),
                };
                let mut owner = flow.owner.lock();
                flow.callback.lock().take();
                let _gate = gate.lock();
                let phase = if token.is_cancelled() {
                    "cancelled"
                } else if result
                    .is_some_and(|verified| profile::adopt(&home, &id, &shell, &verified).is_ok())
                {
                    "succeeded"
                } else {
                    "failed"
                };
                flow.state.send_modify(|v| {
                    v["phase"] = json!(phase);
                    v["interaction"] = Value::Null;
                    v["authorizationUrl"] = Value::Null;
                    if phase == "failed" {
                        v["message"] = json!("ChatGPT sign-in failed.");
                    }
                });
                *owner = None;
                let _=config.send(json!({"version":1,"type":"providerStatuses","payload":snapshot(&home,&settings)}));
            });
            return Ok(WsRpcOutcome::Unary(initial));
        }
        if input.get("methodId").is_some()
            || input.get("returnUrl").is_some()
            || input["callbackMode"] == "client"
        {
            return Err(unavailable(
                "This managed login requires the default browser method.",
            ));
        }
        let binary =
            install::executable(home).ok_or_else(|| unavailable("Install managed Codex first."))?;
        let mut profile = home.to_owned();
        for part in ["userdata", "providers", "codex", id, "shadow"] {
            profile.push(part);
            if !profile.exists() {
                std::fs::create_dir(&profile).map_err(|_| denied())?;
            }
            if !install::plain(&profile, true) {
                return Err(denied());
            }
        }
        let key = crate::random_hex(16);
        let token = CancellationToken::new();
        *guard = Some((session.session_id.clone(), key.clone(), token.clone()));
        let mut initial = idle(id);
        initial["flowId"] = json!(key);
        initial["phase"] = json!("starting");
        flow.state.send_replace(initial.clone());
        drop(guard);
        let logout = method == "provider.auth.logout";
        let job = flow.clone();
        let home = home.to_owned();
        tokio::spawn(async move {
            let mut command = coop_process_guard::silent_tokio_command(binary);
            command
                .current_dir(&profile)
                .env("CODEX_HOME", &profile)
                .env_remove("OPENAI_API_KEY")
                .env_remove("CODEX_API_KEY")
                .arg(if logout { "logout" } else { "login" })
                .args(["-c", "cli_auth_credentials_store=\"file\""])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            let run = async {
                let mut child = command.spawn().map_err(|_| denied())?;
                let mut lines =
                    BufReader::new(child.stderr.take().ok_or_else(denied)?.take(64 * 1024)).lines();
                while let Some(line) = lines.next_line().await.map_err(|_| denied())? {
                    if !logout && let Some(url) = authorization_url(&line) {
                        job.state.send_modify(|s|{
                            s["phase"]=json!("waiting");s["authorizationUrl"]=json!(url);
                            s["interaction"]=json!({"type":"browser","requiresConsent":false,"id":key,"url":url});
                        });
                    }
                }
                let status = child.wait().await.map_err(|_| denied())?;
                Ok::<bool, GatewayError>(
                    status.success()
                        && crate::provider_hydration::has_managed_profile(&profile) != logout,
                )
            };
            let phase = tokio::select! {
                biased;
                _=token.cancelled()=>"cancelled",
                result=tokio::time::timeout(Duration::from_secs(600),run)=>if matches!(result,Ok(Ok(true))){"succeeded"}else{"failed"}
            };
            let mut guard = job.owner.lock();
            job.state.send_modify(|s| {
                s["phase"] = json!(phase);
                s["authorizationUrl"] = Value::Null;
                s["interaction"] = Value::Null;
                if phase == "failed" {
                    s["message"] = json!("Managed Codex authentication failed.");
                }
            });
            *guard = None;
            drop(guard);
            let _ = config.send(
                json!({"version":1,"type":"providerStatuses","payload":snapshot(&home,&settings)}),
            );
        });
        Ok(WsRpcOutcome::Unary(initial))
    }
}
async fn acp_login(
    flow: &Flow,
    home: &Path,
    entry: &Value,
    selected: Option<&str>,
    logout: bool,
) -> Result<()> {
    let mut agent = acp::Agent::open(home, entry, home, true).await?;
    if logout {
        if !agent.capabilities["auth"]["logout"].is_object() {
            return Err(denied());
        }
        agent
            .call(if agent.v2 { "auth/logout" } else { "logout" }, json!({}))
            .await?;
        return Ok(());
    }
    let id = agent
        .auth
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| v["type"].is_null() || v["type"] == "agent")
        .filter_map(|v| v["id"].as_str())
        .find(|s| selected.is_none_or(|wanted| wanted == *s))
        .ok_or_else(denied)?
        .to_owned();
    agent
        .request(
            if agent.v2 {
                "auth/login"
            } else {
                "authenticate"
            },
            json!({"methodId":id}),
        )
        .await?;
    loop {
        let msg = agent.read().await?;
        if msg.get("id").is_none() {
            continue;
        }
        if msg["method"] != "elicitation/create" {
            agent.result(msg)?;
            break;
        }
        let params = &msg["params"];
        let link = field(params, "url")?;
        let key = field(params, "elicitationId")?;
        if params["mode"] != "url" || key.len() > 128 || !acp::url(link) {
            return Err(denied());
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        *flow.consent.lock() = Some((key.into(), tx));
        flow.state.send_modify(|v| {
            v["phase"] = json!("waiting");
            v["authorizationUrl"] = json!(link);
            v["interaction"] = json!({"type":"browser","requiresConsent":true,"id":key,"url":link});
        });
        let accepted = rx.await.unwrap_or(false);
        agent.send(json!({"jsonrpc":"2.0","id":msg["id"],"result":{"action":if accepted{"accept"}else{"decline"}}})).await?;
        if !accepted {
            return Err(denied());
        }
    }
    flow.state.send_modify(|v| {
        v["phase"] = json!("verifying");
        v["authorizationUrl"] = Value::Null;
        v["interaction"] = Value::Null;
    });
    let result = agent
        .call("session/new", json!({"cwd":home,"mcpServers":[]}))
        .await?;
    field(&result, "sessionId")?;
    Ok(())
}
fn redacted(flow: &Flow, owner: &str, state: &Value) -> Value {
    if state["authorizationUrl"].is_string()
        && !flow
            .owner
            .lock()
            .as_ref()
            .is_some_and(|(sid, id, _)| sid == owner && state["flowId"] == *id)
    {
        return idle(state["instanceId"].as_str().unwrap_or_default());
    }
    state.clone()
}

#[test]
fn authorization_link_is_bound_to_the_session_and_current_flow() {
    let mut state = idle("codex");
    state["authorizationUrl"] = json!("https://auth.openai.com/oauth/authorize?state=fixture");
    state["flowId"] = json!("current");
    state["phase"] = json!("waiting");
    state["interaction"] = json!({"url":state["authorizationUrl"]});
    let flow = Flow {
        callback: Default::default(),
        consent: Default::default(),
        state: watch::channel(state.clone()).0,
        owner: Mutex::new(Some((
            "owner".into(),
            "current".into(),
            CancellationToken::new(),
        ))),
    };
    assert_eq!(redacted(&flow, "owner", &state), state);
    assert_eq!(redacted(&flow, "other", &state), idle("codex"));
    state["flowId"] = json!("stale");
    assert_eq!(redacted(&flow, "owner", &state), idle("codex"));
}
