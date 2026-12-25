use super::*;
use coop_contracts::{EventBase, OrchestrationDomainEvent};

pub(crate) async fn ask(
    job: &Job,
    state: &mut Turn<'_>,
    driver: &str,
    prompt: &str,
) -> Result<bool> {
    Ok(ask_decision(job, state, driver, prompt)
        .await?
        .is_some_and(|d| matches!(d.as_str(), "accept" | "acceptForSession" | "acceptAlways")))
}

pub(super) async fn ask_decision(
    job: &Job,
    state: &mut Turn<'_>,
    driver: &str,
    prompt: &str,
) -> Result<Option<String>> {
    if prompt.trim().is_empty() || prompt.len() > 8192 || *job.cancel.borrow() {
        return Ok(None);
    }
    let sink = state.sink;
    let mut rx = sink.subscribe_thread(&job.thread);
    let rid = job.run["id"].as_str().ok_or("missing run")?;
    let (now,ordinal):(String,i64)=sink.kernel().read(|db|Ok(db.query_row(
        "SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now'),
            (SELECT coalesce(max(ordinal),-1)+1 FROM orchestration_v2_projection_turn_items WHERE thread_id=?1)
         FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2 AND status='running'
         AND json_extract(payload_json,'$.activeAttemptId')=?3",
        (&job.thread,rid,job.attempt["id"].as_str()),|r|Ok((r.get(0)?,r.get(1)?)))?))
        .map_err(|_|"inactive permission request")?;
    let nonce = format!("native-approval:{:032x}", rand::random::<u128>());
    let req = json!({"id":nonce,"nodeId":job.node["id"],"providerTurnId":state.local_turn_id(),
        "nativeRequestRef":null,"kind":"permission","status":"pending","responseCapability":{"type":"local_approval"},
        "createdAt":now,"resolvedAt":null});
    let item = json!({"id":format!("item:{nonce}"),"nodeId":job.node["id"],"threadId":job.thread,"runId":rid,
        "type":"approval_request","requestId":nonce,"requestKind":"permission","prompt":prompt,"status":"waiting",
        "providerThreadId":job.run["providerThreadId"],"providerTurnId":state.local_turn_id(),"nativeItemRef":null,"parentItemId":null,
        "ordinal":ordinal,"title":null,"startedAt":now,"updatedAt":now,"completedAt":null});
    state.pending_approval = Some((req.clone(), item.clone()));
    let events = [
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
            node_id: job.node["id"].as_str().map(str::to_owned),
            driver: Some(driver.to_owned()),
            provider_instance_id: job.run["providerInstanceId"].as_str().map(str::to_owned),
            raw_event_id: None,
            occurred_at: now.clone(),
        },
        event_type: kind.into(),
        payload,
    })
    .collect();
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
        barrier_threads: vec![],
    })
    .await
    .map_err(|_| "cannot record permission request")?;
    loop {
        let event = rx
            .recv()
            .await
            .map_err(|_| "permission response unavailable")?;
        let p = &event.event.payload;
        if event.event.event_type == "runtime-request.updated"
            && p["id"] == nonce
            && p["status"] != "pending"
        {
            state.pending_approval = None;
            let decision = p["decision"].as_str().map(str::to_owned);
            let accepted = p["status"] == "resolved"
                && decision
                    .as_deref()
                    .is_some_and(|d| matches!(d, "accept" | "acceptForSession" | "acceptAlways"))
                && p["resolvedBy"] == "user"
                && p["nodeId"] == job.node["id"]
                && event.event.base.run_id.as_deref() == Some(rid)
                && !*job.cancel.borrow();
            return Ok(accepted.then_some(decision).flatten());
        }
    }
}

fn once(options: &[Value]) -> Option<&str> {
    let mut candidates = options.iter().filter(|v| v["kind"] == "allow_once");
    let id = candidates.next()?["optionId"]
        .as_str()
        .filter(|s| !s.trim().is_empty())?;
    (candidates.next().is_none() && options.iter().filter(|v| v["optionId"] == id).count() == 1)
        .then_some(id)
}

fn always(options: &[Value]) -> Option<&str> {
    let mut candidates = options.iter().filter(|v| v["kind"] == "allow_always");
    let id = candidates.next()?["optionId"]
        .as_str()
        .filter(|s| !s.trim().is_empty())?;
    (candidates.next().is_none() && options.iter().filter(|v| v["optionId"] == id).count() == 1)
        .then_some(id)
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
    let once_id = once(options);
    let always_id = always(options);
    if once_id.is_none() && always_id.is_none() {
        return Ok(cancelled);
    }
    let tool = &params["toolCall"];
    let Some(title) = tool["title"].as_str().filter(|s| !s.trim().is_empty()) else {
        return Ok(cancelled);
    };
    let kind = tool["kind"].as_str();
    if state.thread_id.is_none()
        || params["sessionId"].as_str() != state.thread_id.as_deref()
        || tool["toolCallId"].as_str().is_none_or(|s| s.is_empty())
        || *job.cancel.borrow()
    {
        return Ok(cancelled);
    }
    let outcome =
        acp::evaluate_permission_policy(job.access.read_only, job.access.mode, kind, !full(job));
    let selected = match outcome {
        acp::AcpPermissionDisposition::Deny => None,
        acp::AcpPermissionDisposition::Allow => once_id.or(always_id),
        acp::AcpPermissionDisposition::Ask => {
            let prompt = format!("{} · {title}", kind.unwrap_or("other"));
            match ask_decision(job, state, driver, &prompt).await?.as_deref() {
                Some("accept") => once_id.or(always_id),
                Some("acceptForSession" | "acceptAlways") => always_id.or(once_id),
                _ => None,
            }
        }
    };
    Ok(acp::build_permission_response(selected, options))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_unambiguous_one_time_grants_are_eligible() {
        assert_eq!(
            once(&[json!({"kind":"allow_once","optionId":"a"})]),
            Some("a")
        );
        assert_eq!(once(&[json!({"kind":"allow_always","optionId":"a"})]), None);
        assert_eq!(
            once(&[
                json!({"kind":"allow_once","optionId":"a"}),
                json!({"kind":"reject_once","optionId":"a"})
            ]),
            None
        );
        assert_eq!(
            once(&[
                json!({"kind":"allow_once","optionId":"a"}),
                json!({"kind":"allow_once","optionId":"b"})
            ]),
            None
        );
    }
}
