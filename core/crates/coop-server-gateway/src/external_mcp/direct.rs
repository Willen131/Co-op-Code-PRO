use super::*;
use coop_primitives::RuntimeMode;
use std::collections::{BTreeSet, HashMap, hash_map::Entry};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
pub(crate) struct DirectSessionRegistry {
    sessions: parking_lot::Mutex<HashMap<String, Registration>>,
    pub(super) edits: tokio::sync::Mutex<()>,
    pub(super) starts: tokio::sync::RwLock<()>,
}

struct Registration {
    session: Arc<Session>,
    in_flight: usize,
    // Revocation cancels before its durable interrupt, which may still need a retry.
    terminal: bool,
}

// Reserve before spawn so a concurrent stop cannot miss a child that has not
// reached Session::commands yet. A failed spawn releases the same reservation.
pub(super) struct CommandGuard {
    shell: std::sync::Weak<ShellStore>,
    session: Arc<Session>,
}

impl CommandGuard {
    pub(super) fn acquire(
        shell: &Arc<ShellStore>,
        session: &Arc<Session>,
    ) -> Result<Self, McpError> {
        let mut sessions = shell.direct.sessions.lock();
        let entry = sessions.get_mut(&session.thread).ok_or_else(denied)?;
        if !Arc::ptr_eq(&entry.session, session) || session.cancel.is_cancelled() {
            return Err(denied());
        }
        entry.in_flight += 1;
        Ok(Self {
            shell: Arc::downgrade(shell),
            session: session.clone(),
        })
    }
}

impl Drop for CommandGuard {
    fn drop(&mut self) {
        let Some(shell) = self.shell.upgrade() else {
            return;
        };
        let mut sessions = shell.direct.sessions.lock();
        let thread = &self.session.thread;
        if let Some(entry) = sessions.get_mut(thread)
            && Arc::ptr_eq(&entry.session, &self.session)
        {
            entry.in_flight -= 1;
            if entry.terminal && entry.in_flight == 0 {
                sessions.remove(thread);
            }
        }
    }
}

pub(super) struct Session {
    pub thread: String,
    pub run: String,
    pub node: String,
    pub owner: String,
    pub root: PathBuf,
    pub mode: RuntimeMode,
    pub(super) read_sequence: std::sync::atomic::AtomicI64,
    pub cancel: CancellationToken,
    pub gate: tokio::sync::Mutex<()>,
    #[cfg(test)]
    pub(super) before_verify: std::sync::OnceLock<tokio::sync::Barrier>,
    publish: tokio::sync::Mutex<()>,
    approvals: parking_lot::Mutex<HashMap<String, [u8; 32]>>,
    pub commands: parking_lot::Mutex<HashMap<String, Arc<tools_direct_exec::CommandState>>>,
}

use crate::auth::random_hex;
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_server_runtime::event_sink::CommitCommandResult;

pub(super) fn now() -> String {
    crate::auth_schema::format_unix_secs_rfc3339(crate::auth::unix_now_secs())
}

pub(super) fn denied() -> McpError {
    McpError::Forbidden {
        reason: "Direct session unavailable or outside client permissions".into(),
    }
}

impl DirectSessionRegistry {
    pub(super) async fn shutdown(&self, shell: &ShellStore) -> Result<(), crate::GatewayError> {
        let _starts = self.starts.write().await;
        self.stop_matching(shell, None).await
    }

    // Caller holds starts.write() through the durable revoke and session teardown.
    pub(super) async fn stop_matching(
        &self,
        shell: &ShellStore,
        owners: Option<&BTreeSet<String>>,
    ) -> Result<(), crate::GatewayError> {
        let active: Vec<_> = self
            .sessions
            .lock()
            .values()
            .map(|entry| &entry.session)
            // A previous revoke may have persisted the grant removal and killed
            // the job, but failed to commit the run interrupt. Retry that write.
            .filter(|s| s.cancel.is_cancelled() || owners.is_none_or(|set| set.contains(&s.owner)))
            .cloned()
            .collect();
        for session in &active {
            session.cancel.cancel();
        }
        let mut result = Ok(());
        for session in active {
            let _gate = session.gate.lock().await;
            tools_direct_exec::shutdown(&session).await;
            let _publish = session.publish.lock().await;
            // An external stop may already have committed while commands drained.
            if !self
                .sessions
                .lock()
                .get(&session.thread)
                .is_some_and(|entry| Arc::ptr_eq(&entry.session, &session) && !entry.terminal)
            {
                continue;
            }
            // force_stop supplies holdQueue for run.interrupt, so the runtime
            // stops the subtree atomically while guarding against a resumed run.
            if let Err(e) =
                shell.force_stop(&json!({"threadId":session.thread,"runId":session.run}))
            {
                result = Err(e);
            } else {
                self.stop_session(&session);
            }
        }
        result
    }

    fn occupied() -> McpError {
        error("Previous Direct session is still registered. Retry later.")
    }

    pub(super) fn check_vacant(&self, thread: &str) -> Result<(), McpError> {
        if self.sessions.lock().contains_key(thread) {
            return Err(Self::occupied());
        }
        Ok(())
    }

    pub(super) fn try_insert(&self, session: Arc<Session>) -> Result<(), McpError> {
        // Resume holds edits. Waiting for the incumbent's gate here would invert
        // the gate -> edits order used by finish and rollback.
        let mut sessions = self.sessions.lock();
        let Entry::Vacant(slot) = sessions.entry(session.thread.clone()) else {
            return Err(Self::occupied());
        };
        slot.insert(Registration {
            session,
            in_flight: 0,
            terminal: false,
        });
        Ok(())
    }

    pub(super) fn owned_session(&self, thread: &str, owner: &str) -> Option<Arc<Session>> {
        self.sessions
            .lock()
            .get(thread)
            .map(|entry| &entry.session)
            .filter(|session| session.owner == owner)
            .cloned()
    }

    pub(super) fn stop_session(&self, session: &Session) {
        self.stop_if(&session.thread, |s| std::ptr::eq(s, session));
    }

    fn stop_if(&self, thread: &str, matches: impl FnOnce(&Session) -> bool) {
        let mut sessions = self.sessions.lock();
        if let Some(entry) = sessions.get_mut(thread)
            && matches(&entry.session)
        {
            entry.terminal = true;
            entry.session.cancel.cancel();
            if entry.in_flight == 0 {
                sessions.remove(thread);
            }
        }
    }

    pub(crate) fn observe(&self, result: &CommitCommandResult) {
        if self.sessions.lock().is_empty() {
            return;
        }
        for entry in &result.events {
            let e = &entry.event;
            let tid = &e.base.thread_id;
            if matches!(e.event_type.as_str(), "thread.deleted" | "thread.archived") {
                self.stop_if(tid, |_| true);
            } else if e.event_type == "run.updated"
                && !matches!(e.payload["status"].as_str(), Some("running" | "waiting"))
                && let Some(run) = e.payload["id"].as_str()
            {
                self.stop_if(tid, |s| s.run == run);
            }
        }
    }
}

impl Drop for DirectSessionRegistry {
    fn drop(&mut self) {
        for entry in self.sessions.get_mut().values() {
            entry.session.cancel.cancel();
        }
    }
}

impl Session {
    pub(super) fn new(
        thread: String,
        run: String,
        node: String,
        owner: String,
        root: PathBuf,
        mode: RuntimeMode,
    ) -> Self {
        Self {
            thread,
            run,
            node,
            owner,
            root,
            mode,
            read_sequence: Default::default(),
            cancel: CancellationToken::new(),
            gate: Default::default(),
            #[cfg(test)]
            before_verify: Default::default(),
            commands: Default::default(),
            approvals: Default::default(),
            publish: Default::default(),
        }
    }
}

pub(super) fn active(
    ctx: &ExternalMcpContext,
    scope: &McpInvocationScope,
    id: &str,
) -> Result<Arc<Session>, McpError> {
    let s = ctx
        .shell
        .direct
        .sessions
        .lock()
        .get(id)
        .map(|entry| entry.session.clone())
        .ok_or_else(denied)?;
    let client = scope.client.as_ref().ok_or_else(denied)?;
    let ceiling: RuntimeMode =
        serde_json::from_value(json!(client.narrowed_runtime_mode)).map_err(|_| denied())?;
    if !can_operate(scope)
        || s.owner != scope.request_namespace
        || !grants::active_namespace(ctx, &s.owner)
        || s.mode > ceiling
        || s.cancel.is_cancelled()
    {
        return Err(denied());
    }
    let p = thread(ctx, id)?;
    let t = &p["thread"];
    if !t["archivedAt"].is_null()
        || t["runtimeMode"] != s.mode.as_str()
        || t["interactionMode"] != "default"
    {
        return Err(denied());
    }
    let project = tools_workspace::project(ctx, &json!({"projectId":t["projectId"]}), false)?;
    let root = t["worktreePath"]
        .as_str()
        .or_else(|| project["workspaceRoot"].as_str())
        .ok_or_else(denied)?;
    let root = std::path::Path::new(root);
    tools_workspace::workspace_access::check_no_symlink_ancestors(root)?;
    if root.canonicalize().map_err(|_| denied())? != s.root {
        return Err(denied());
    }
    let live: bool = ctx.shell.sqlite().read(|db|Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2 AND status='running')",
        (&s.thread,&s.run), |r|r.get(0))?)).map_err(error)?;
    if !live {
        return Err(denied());
    }
    Ok(s)
}

pub(super) async fn commit(
    ctx: &ExternalMcpContext,
    s: &Session,
    rows: Vec<(&str, Value)>,
) -> Result<i64, McpError> {
    let _publish = s.publish.lock().await;
    if s.cancel.is_cancelled() || !grants::active_namespace(ctx, &s.owner) {
        return Err(denied());
    }
    let stamp = now();
    let nonce = format!("direct:{}", random_hex(16));
    let events = rows
        .into_iter()
        .enumerate()
        .map(|(i, (ty, payload))| OrchestrationDomainEvent {
            base: EventBase {
                id: format!("{nonce}:{i}"),
                thread_id: s.thread.clone(),
                run_id: (ty != "thread.created").then(|| s.run.clone()),
                node_id: (ty != "thread.created").then(|| {
                    let key = if ty == "node.updated" { "id" } else { "nodeId" };
                    payload[key].as_str().unwrap_or(&s.node).to_owned()
                }),
                driver: Some("antigravity".into()),
                provider_instance_id: Some("antigravity".into()),
                raw_event_id: None,
                occurred_at: stamp.clone(),
            },
            event_type: ty.into(),
            payload,
        })
        .collect();
    let result = ctx
        .shell
        .event_sink()
        .commit_command(coop_server_runtime::CommitCommandInput {
            command_id: nonce,
            command_type: "provider.event".into(),
            aggregate_kind: "thread".into(),
            aggregate_id: s.thread.clone(),
            occurred_at: stamp,
            actor_kind: "provider".into(),
            events,
            effects: vec![],
            cancel_outbox: None,
            barrier_threads: vec![],
        })
        .await
        .map_err(error)?;
    ctx.shell.publish_direct(&result, &s.thread);
    Ok(result.result_sequence.as_i64())
}

pub(super) fn item(s: &Session, fields: Value) -> Value {
    let stamp = now();
    let mut v = json!({"id":format!("direct-item:{}",random_hex(16)), "threadId":s.thread,
        "runId":s.run,"nodeId":s.node,"providerThreadId":null,"providerTurnId":null,
        "nativeItemRef":null,"parentItemId":null,"status":"completed","title":null,
        "startedAt":stamp,"completedAt":stamp,"updatedAt":stamp});
    if let (Some(dest), Some(fields)) = (v.as_object_mut(), fields.as_object()) {
        dest.extend(fields.clone());
    }
    v
}

pub(super) async fn activity(
    ctx: &ExternalMcpContext,
    s: &Session,
    fields: Value,
) -> Result<(), McpError> {
    let v = item(s, fields);
    commit(ctx, s, vec![("turn-item.updated", v)]).await?;
    Ok(())
}

pub(super) fn wait_ms(args: &Value) -> std::time::Duration {
    std::time::Duration::from_millis(args["waitMs"].as_u64().unwrap_or(15000).min(25000))
}

// A desktop decision authorizes one exact operation, including retries after an HTTP timeout.
pub(super) async fn approve(
    ctx: &ExternalMcpContext,
    s: &Session,
    args: &Value,
    kind: &str,
    prompt: &str,
) -> Result<Option<Value>, McpError> {
    use sha2::{Digest, Sha256};
    if s.mode >= RuntimeMode::Auto
        || (kind == "file-change" && s.mode == RuntimeMode::AutoAcceptEdits)
    {
        return Ok(None);
    }
    if prompt.trim().is_empty() || prompt.len() > 8192 {
        return Err(error("Invalid approval description"));
    }
    let op = args
        .as_object()
        .ok_or_else(denied)?
        .iter()
        .filter(|(key, _)| !matches!(key.as_str(), "waitMs" | "requestId"))
        .collect::<std::collections::BTreeMap<_, _>>();
    let mut digest = Sha256::new();
    serde_json::to_writer(&mut digest, &(kind, op))?;
    let fingerprint: [u8; 32] = digest.finalize().into();
    let mut rx = ctx.shell.subscribe_thread(&s.thread);
    let id = if let Some(id) = args.get("requestId") {
        let id = id.as_str().ok_or_else(denied)?;
        if s.approvals.lock().get(id) != Some(&fingerprint) {
            return Err(denied());
        }
        id.to_owned()
    } else {
        let id = format!("direct-approval:{}", random_hex(16));
        {
            let mut map = s.approvals.lock();
            if map.len() >= 32 {
                return Err(error("Too many pending approvals"));
            }
            map.insert(id.clone(), fingerprint);
        }
        let req = json!({"id":id,"nodeId":s.node,"providerTurnId":null,"nativeRequestRef":null,
            "kind":kind,"status":"pending","responseCapability":{"type":"local_approval"},
            "createdAt":now(),"resolvedAt":null});
        let card = item(
            s,
            json!({"type":"approval_request","status":"waiting","completedAt":null,
            "requestId":id,"requestKind":kind,"prompt":prompt,"options":[
                {"decision":"cancel","label":"Cancel"},
                {"decision":"decline","label":"Decline"},
                {"decision":"accept","label":"Allow once"}
            ]}),
        );
        if let Err(e) = commit(
            ctx,
            s,
            vec![
                ("runtime-request.updated", req),
                ("turn-item.updated", card),
            ],
        )
        .await
        {
            s.approvals.lock().remove(&id);
            return Err(e);
        }
        id
    };
    let deadline = tokio::time::Instant::now() + wait_ms(args);
    loop {
        let (status,decision):(String,Option<String>)=ctx.shell.sqlite().read(|db|Ok(db.query_row(
            "SELECT status,json_extract(payload_json,'$.decision') FROM orchestration_v2_projection_runtime_requests
             WHERE thread_id=?1 AND runtime_request_id=?2 AND node_id=?3 AND kind=?4",
            (&s.thread,&id,&s.node,kind),|r|Ok((r.get(0)?,r.get(1)?)))?)).map_err(error)?;
        if status != "pending" {
            if s.approvals.lock().remove(&id) == Some(fingerprint)
                && status == "resolved"
                && decision.as_deref() == Some("accept")
                && !s.cancel.is_cancelled()
            {
                return Ok(None);
            }
            return Err(denied());
        }
        tokio::select! {
            biased;
            ()=s.cancel.cancelled()=>return Err(denied()),
            ()=tokio::time::sleep_until(deadline)=>return Ok(Some(json!({"status":"approval_pending","requestId":id,"threadId":s.thread}))),
            msg=rx.recv()=>if matches!(msg,Err(tokio::sync::broadcast::error::RecvError::Closed)){return Err(denied());}
        }
    }
}

#[cfg(test)]
#[path = "direct_registry_tests.rs"]
mod registry_tests;

#[cfg(test)]
#[path = "direct_race_tests.rs"]
mod race_tests;
