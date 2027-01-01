use super::*;
mod paths;
mod review;
use coop_contracts::{EventBase, OrchestrationDomainEvent};

pub(in crate::provider_execution) const ONCE: &[&str] = &["cancel", "decline", "accept"];
pub(in crate::provider_execution) const SESSION: &[&str] =
    &["cancel", "decline", "acceptForSession", "accept"];
pub(super) const PERSISTENT: &[&str] = &[
    "cancel",
    "decline",
    "acceptForSession",
    "acceptAlways",
    "accept",
];

fn approval_options(decisions: &[&str]) -> Result<Vec<Value>> {
    decisions
        .iter()
        .map(|&decision| {
            let label = match decision {
                "cancel" => "Cancel",
                "decline" => "Decline",
                "acceptForSession" => "Always allow this session",
                "acceptAlways" => "Always allow",
                "accept" => "Allow once",
                _ => return Err("unsupported approval decision".into()),
            };
            Ok(json!({"decision":decision,"label":label}))
        })
        .collect()
}

pub(in crate::provider_execution) async fn ask(
    job: &Job,
    state: &mut Turn<'_>,
    driver: &str,
    prompt: &str,
) -> Result<bool> {
    Ok(ask_decision(job, state, driver, prompt, ONCE)
        .await?
        .as_deref()
        == Some("accept"))
}

pub(in crate::provider_execution) async fn ask_decision(
    job: &Job,
    state: &mut Turn<'_>,
    driver: &str,
    prompt: &str,
    decisions: &[&str],
) -> Result<Option<String>> {
    if decisions.is_empty()
        || prompt.trim().is_empty()
        || prompt.len() > 8192
        || *job.cancel.borrow()
    {
        return Ok(None);
    }
    let options = approval_options(decisions)?;
    let sink = state.sink;
    state.mark_meaningful_progress();
    let rx = sink.subscribe_thread(&job.thread);
    let rid = job.run["id"].as_str().ok_or("missing run")?;
    let (now,ordinal):(String,i64)=sink.kernel().read(|db|Ok(db.query_row(
        "SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now'),
            (SELECT coalesce(max(ordinal),-1)+1 FROM orchestration_v2_projection_turn_items WHERE thread_id=?1)
         FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2 AND status='running'
         AND json_extract(payload_json,'$.activeAttemptId')=?3",
        (&job.thread,rid,job.attempt["id"].as_str()),|r|Ok((r.get(0)?,r.get(1)?)))?))
        .map_err(|_|"inactive permission request")?;
    let nonce = format!("native-approval:{:032x}", rand::random::<u128>());
    let node_id = format!("node:{nonce}");
    let node = json!({"id":node_id,"threadId":job.thread,"runId":rid,"parentNodeId":job.node["id"],
        "rootNodeId":job.node["id"],"kind":"approval_request","status":"waiting","countsForRun":true,
        "providerThreadId":job.run["providerThreadId"],"providerTurnId":state.local_turn_id(),
        "nativeItemRef":null,"runtimeRequestId":nonce,"checkpointScopeId":null,"startedAt":now,"completedAt":null});
    let mut req = json!({"id":nonce,"nodeId":node_id,"providerTurnId":state.local_turn_id(),
        "nativeRequestRef":null,"kind":"permission","status":"pending","responseCapability":{"type":"local_approval"},
        "createdAt":now,"resolvedAt":null});
    let parent = super::super::parent_wake::reviewer(sink, job)?;
    if let Some(parent) = &parent {
        req["parentReview"] = json!({"parentThreadId":parent,"status":"reviewing","updatedAt":now});
    }
    let item = json!({"id":format!("item:{nonce}"),"nodeId":node_id,"threadId":job.thread,"runId":rid,
        "type":"approval_request","requestId":nonce,"requestKind":"permission","prompt":prompt,"options":options,"status":"waiting",
        "providerThreadId":job.run["providerThreadId"],"providerTurnId":state.local_turn_id(),"nativeItemRef":null,"parentItemId":null,
        "ordinal":ordinal,"title":null,"startedAt":now,"updatedAt":now,"completedAt":null});
    state.pending_approval = Some(nonce.clone());
    let (waiting, barrier_threads) =
        super::super::parent_wake::waiting_events(sink, job, &nonce, &now)?;
    let mut events: Vec<OrchestrationDomainEvent> = [
        ("node.updated", node),
        ("runtime-request.updated", req),
        ("turn-item.updated", item),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (kind, payload))| OrchestrationDomainEvent {
        base: EventBase {
            id: format!("evt:{nonce}:{i}"),
            thread_id: job.thread.clone(),
            run_id: Some(rid.to_owned()),
            node_id: Some(node_id.clone()),
            driver: Some(driver.to_owned()),
            provider_instance_id: job.run["providerInstanceId"].as_str().map(str::to_owned),
            raw_event_id: None,
            occurred_at: now.clone(),
        },
        event_type: kind.into(),
        payload,
    })
    .collect();
    events.extend(waiting);
    sink.commit_command(crate::CommitCommandInput {
        command_id: nonce.clone(),
        command_type: "provider.event".into(),
        aggregate_kind: "thread".into(),
        aggregate_id: job.thread.clone(),
        occurred_at: now,
        actor_kind: "provider".into(),
        events,
        effects: vec![],
        cancel_outbox: None,
        barrier_threads,
    })
    .await
    .map_err(|_| "cannot record permission request")?;
    let p = super::super::parent_wake::wait_for_input(state, job, &nonce, rx).await?;
    state.pending_approval = None;
    Ok(resolved_decision(
        &p,
        &node_id,
        parent.as_deref(),
        decisions,
    ))
}

fn resolved_decision(
    p: &Value,
    node_id: &str,
    parent: Option<&str>,
    decisions: &[&str],
) -> Option<String> {
    let decision = p["decision"].as_str()?;
    let by_parent = matches!(p["resolvedBy"].as_str(), Some("parent_agent" | "parent"))
        && matches!(decision, "accept" | "decline")
        && parent.is_some()
        && p["parentReview"]["parentThreadId"].as_str() == parent
        && p["parentReview"]["status"] == "reviewing";
    (p["nodeId"] == node_id
        && p["kind"] == "permission"
        && p["responseCapability"]["type"] == "local_approval"
        && (p["resolvedBy"] == "user" || by_parent)
        && decisions.contains(&decision))
    .then(|| decision.to_owned())
}

fn option_id<'a>(options: &'a [Value], kind: &str) -> Option<&'a str> {
    let mut candidates = options.iter().filter(|v| v["kind"] == kind);
    let id = candidates.next()?["optionId"]
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 1024)?;
    (candidates.next().is_none() && options.iter().filter(|v| v["optionId"] == id).count() == 1)
        .then_some(id)
}

fn once(options: &[Value]) -> Option<&str> {
    option_id(options, "allow_once")
}

struct Grants<'a> {
    once: &'a str,
    session: Option<&'a str>,
    always: Option<&'a str>,
    decline: Option<&'a str>,
}

impl<'a> Grants<'a> {
    fn offered(options: &'a [Value], read_only: bool) -> Option<Self> {
        let once = once(options)?;
        let always = option_id(options, "allow_always").filter(|_| !read_only);
        // Some agents explicitly scope allow_always to this session. Never
        // describe an unqualified saved grant as temporary.
        let scoped = always.is_some_and(|id| {
            options.iter().any(|o| {
                o["optionId"] == id
                    && (o["scope"] == "session"
                        || o["_meta"]["scope"] == "session"
                        || o["name"]
                            .as_str()
                            .is_some_and(|s| s.to_ascii_lowercase().contains("this session")))
            })
        });
        let session = option_id(options, "allow_session")
            .filter(|_| !read_only)
            .or_else(|| always.filter(|_| scoped));
        Some(Self {
            once,
            session,
            always: always.filter(|_| !scoped),
            decline: option_id(options, "reject_once"),
        })
    }

    fn decisions(&self) -> &'static [&'static str] {
        match (self.session, self.always) {
            (Some(_), Some(_)) => PERSISTENT,
            (Some(_), None) => SESSION,
            (None, Some(_)) => &["cancel", "decline", "acceptAlways", "accept"],
            (None, None) => ONCE,
        }
    }

    fn selected(&self, decision: Option<&str>) -> Option<&'a str> {
        match decision {
            Some("accept") => Some(self.once),
            Some("acceptForSession") => self.session,
            Some("acceptAlways") => self.always,
            Some("decline") => self.decline,
            _ => None,
        }
    }
}

// An opaque choice has no safe automatic interpretation. Preserve the bridge's
// exact id and require an explicit selection, even in full-access mode.
fn custom_question(prompt: &str, options: &[Value]) -> Option<Value> {
    let mut ids = std::collections::HashSet::new();
    let mut labels = std::collections::HashSet::new();
    let mut choices = Vec::new();
    for option in options {
        let id = option["optionId"].as_str()?;
        if id.trim().is_empty() || id.len() > 1024 || !ids.insert(id) {
            return None;
        }
        let label = option["name"]
            .as_str()
            .or_else(|| option["label"].as_str())
            .filter(|s| !s.trim().is_empty())?;
        if !labels.insert(label.trim()) {
            return None;
        }
        choices.push(json!({"label":label,"value":id}));
    }
    Some(json!([{"id":"optionId","question":prompt,"allowCustomAnswer":false,"options":choices}]))
}

fn option_kinds(options: &[Value]) -> Vec<&'static str> {
    let mut kinds = Vec::new();
    for option in options.iter().take(128) {
        // Kinds are untrusted strings. Never log tool arguments, labels or arbitrary ids.
        let kind = match option["kind"].as_str() {
            Some("allow_once") => "allow_once",
            Some("allow_session") => "allow_session",
            Some("allow_always") => "allow_always",
            Some("reject_once") => "reject_once",
            Some("reject_always") => "reject_always",
            Some(_) => "unknown",
            None => "missing",
        };
        if !kinds.contains(&kind) {
            kinds.push(kind);
        }
    }
    kinds
}

// Only ACP display text may carry content. A rawInput.content argument can
// supply a file body, and a tool.content diff can describe an edit.
fn display_text(item: &Value) -> bool {
    item["type"] == "content"
        && item["content"]["type"] == "text"
        && item["content"]["text"].is_string()
        && item.as_object().is_some_and(|fields| {
            fields
                .keys()
                .all(|k| matches!(k.as_str(), "type" | "content"))
        })
        && !has_write_or_execution(&item["content"], 1)
}

fn has_write_or_execution(value: &Value, depth: usize) -> bool {
    if depth > 16 {
        return true;
    }
    match value {
        Value::Array(items) => items
            .iter()
            .any(|item| has_write_or_execution(item, depth + 1)),
        Value::Object(fields) => fields.iter().any(|(key, value)| {
            if depth == 0 && key == "content" {
                return !value
                    .as_array()
                    .is_some_and(|items| items.iter().all(display_text));
            }
            if matches!(
                key.to_ascii_lowercase().as_str(),
                "mode" | "operation" | "action" | "type"
            ) && value.as_str().is_some_and(|s| {
                matches!(
                    s.trim().to_ascii_lowercase().as_str(),
                    "write"
                        | "edit"
                        | "patch"
                        | "diff"
                        | "append"
                        | "delete"
                        | "run"
                        | "execute"
                        | "shell"
                        | "terminal"
                        | "command"
                        | "w"
                        | "w+"
                        | "a"
                        | "a+"
                        | "r+"
                )
            }) {
                return true;
            }
            [
                "command",
                "cmd",
                "args",
                "argv",
                "script",
                "shell",
                "commandline",
                "command_line",
                "exec",
                "execute",
                "run",
                "executable",
                "program",
                "shellCommand",
                "shell_command",
                "stdin",
                "writeFile",
                "write_file",
                "body",
                "create",
                "remove",
                "rename",
                "move",
                "replace",
                "terminal",
                "patch",
                "diff",
                "edit",
                "edits",
                "changes",
                "overwrite",
                "write",
                "content",
                "new_string",
                "old_string",
                "newString",
                "oldString",
                "newText",
                "oldText",
                "new_text",
                "old_text",
                "replacement",
                "append",
                "delete",
            ]
            .iter()
            .any(|danger| key.eq_ignore_ascii_case(danger))
                || has_write_or_execution(value, depth + 1)
        }),
        _ => false,
    }
}

fn read_only_request(tool: &Value) -> bool {
    let input = &tool["rawInput"];
    tool["kind"].as_str().is_some_and(acp::is_acp_read_kind)
        && (input.is_null() || input.is_object())
        && !has_write_or_execution(tool, 0)
}

fn matches_request(params: &Value, active: &str) -> bool {
    let tool = &params["toolCall"];
    let Some(id) = tool["toolCallId"].as_str() else {
        return false;
    };
    !active.trim().is_empty()
        && params["sessionId"] == active
        && !id.trim().is_empty()
        && !id.contains(char::is_control)
        && id.len() <= 1024
        && [params, tool, &params["_meta"], &tool["_meta"]]
            .iter()
            .all(|source| {
                ["sessionId", "session_id"]
                    .iter()
                    .all(|key| source.get(*key).is_none_or(|v| v == active))
                    && ["toolCallId", "tool_call_id"]
                        .iter()
                        .all(|key| source.get(*key).is_none_or(|v| v == id))
            })
}

fn denial_signature(tool: &Value) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};

    // Retries can reissue both the request and the call under fresh ids.
    let mut hash = DefaultHasher::new();
    (&tool["kind"], &tool["title"], &tool["rawInput"]).hash(&mut hash);
    hash.finish()
}

pub(super) async fn respond(
    job: &Job,
    state: &mut Turn<'_>,
    driver: &str,
    params: &Value,
) -> Result<Value> {
    let options = params["options"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let cancelled = acp::build_permission_response(None, options);
    let unavailable = |field: &'static str| {
        tracing::warn!(driver, missing_field = field, option_kinds = ?option_kinds(options),
            "ACP permission request could not be matched safely");
        cancelled.clone()
    };
    if *job.cancel.borrow() {
        return Ok(cancelled);
    }
    if !acp::policy::valid_permission_options(options) {
        return Ok(unavailable("options"));
    }
    let tool = &params["toolCall"];
    let Some(title) = tool["title"]
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 8192)
    else {
        return Ok(unavailable("toolCall.title"));
    };
    let kind = tool["kind"].as_str();
    if tool.get("kind").is_some() && kind.is_none_or(|s| s.trim().is_empty() || s.len() > 8192) {
        return Ok(unavailable("toolCall.kind"));
    }
    if !state
        .thread_id
        .as_deref()
        .is_some_and(|sid| matches_request(params, sid))
    {
        return Ok(unavailable("sessionId/toolCallId"));
    }
    let prompt = format!("{} · {title}", kind.unwrap_or("other"));
    if prompt.len() > 8192 {
        return Ok(unavailable("toolCall.title"));
    }
    let instance = job.effective_selection()["instanceId"]
        .as_str()
        .or_else(|| job.run["providerInstanceId"].as_str());
    let profile = review::Profile {
        driver: &job.driver,
        home: state.acp_instance_home().as_deref(),
        // Never inherit the default driver's private skills for an unconfigured sibling.
        user: instance.filter(|id| *id == job.driver).and_then(|_| {
            std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(Into::into)
        }),
    };
    let outcome = review::decide(
        job.access.mode,
        job.access.read_only,
        &job.cwd,
        profile,
        params,
    )
    .await;
    if *job.cancel.borrow() {
        return Ok(cancelled);
    }
    if outcome == acp::AcpPermissionDisposition::Deny {
        state.record_policy_denial(denial_signature(tool));
        return Ok(acp::build_permission_response(
            option_id(options, "reject_once"),
            options,
        ));
    }
    let custom = options.iter().any(|o| {
        !matches!(
            o["kind"].as_str(),
            Some("allow_once" | "allow_always" | "allow_session" | "reject_once" | "reject_always")
        )
    });
    let Some(grants) = Grants::offered(options, job.access.read_only).filter(|_| !custom) else {
        // Several named one-time choices need an explicit selection. A persistent
        // grant must never be routed through an ordinary question.
        if job.access.read_only
            || options.iter().any(|o| {
                matches!(
                    o["kind"].as_str(),
                    Some("allow_always" | "allow_session" | "reject_always")
                )
            })
            || options.iter().all(|o| o["kind"] == "reject_once")
        {
            return Ok(unavailable("options.allow_once.optionId"));
        }
        let Some(question) = custom_question(&prompt, options) else {
            return Ok(unavailable("options.optionId"));
        };
        let answer = questions::ask(job, state, &question).await?;
        if *job.cancel.borrow() {
            return Ok(cancelled);
        }
        let selected = answer.as_ref().and_then(|a| a.fields["optionId"].as_str());
        if selected.is_some_and(|id| {
            options
                .iter()
                .any(|o| o["optionId"] == id && o["kind"] == "allow_once")
        }) {
            state.reset_policy_denials();
        }
        return Ok(acp::build_permission_response(selected, options));
    };
    state.mark_meaningful_progress();
    if outcome == acp::AcpPermissionDisposition::Allow {
        state.reset_policy_denials();
        return Ok(acp::build_permission_response(Some(grants.once), options));
    }
    let decision = ask_decision(job, state, driver, &prompt, grants.decisions()).await?;
    if *job.cancel.borrow() {
        return Ok(cancelled);
    }
    let selected = grants.selected(decision.as_deref());
    if selected.is_some() && selected != grants.decline {
        state.reset_policy_denials();
    }
    Ok(acp::build_permission_response(selected, options))
}

#[cfg(test)]
mod scope_tests;
#[cfg(test)]
mod tests;
