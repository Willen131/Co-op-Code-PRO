//! OpenCode 2.x session lifecycle, SSE streaming, and v2.6.6 missing-executionID handling.
use super::*;

const MAX_BUFFERED_EVENTS: usize = 16_384;

fn confirmed_read_only(rules: &Value) -> bool {
    rules.as_array().is_some_and(|rules| {
        rules.first() == Some(&json!({"action":"*", "resource":"*", "effect":"deny"}))
            && rules.iter().enumerate().all(|(index, rule)| {
                rule["effect"] == "deny"
                    || (index == 1
                        && rule == &interaction::grants::skill_question(OpenCodeGeneration::V2))
            })
    })
}

#[test]
fn resumed_session_must_confirm_a_deny_baseline_without_allow_exceptions() {
    let deny = json!({"action":"*", "resource":"*", "effect":"deny"});
    let allow = json!({"action":"shell", "resource":"*", "effect":"allow"});
    assert!(confirmed_read_only(&json!([deny])));
    assert!(!confirmed_read_only(&json!([deny, allow])));
    assert!(!confirmed_read_only(&json!([])));
    assert!(!confirmed_read_only(&Value::Null));
}

pub(super) async fn v2(
    server: &Server,
    external: bool,
    interrupt: &mut Option<Interrupt>,
    job: &Job,
    state: &mut Turn<'_>,
    slug: rpc::ParsedOpenCodeModelSlug,
) -> Result {
    let mut model = json!({"providerID":slug.provider_id,"id":slug.model_id});
    if let Some(variant) = option_by_id(job, "variant") {
        model["variant"] = json!(variant);
    }
    let effect = if job.access.read_only || job.compact() {
        "deny"
    } else if full(job) {
        "allow"
    } else {
        "ask"
    };
    let session_rules = |previous: &Value| {
        interaction::grants::session_rules(
            OpenCodeGeneration::V2,
            effect,
            previous,
            job.access.read_only && !job.compact(),
        )
    };
    let mut permissions = session_rules(&Value::Null);
    let session = if let Some(id) = &job.resume {
        let existing = session_data(read_json(server.request(routes::session_get(id))).await?);
        session_id(&existing, job)?;
        if existing["location"]["directory"]
            .as_str()
            .is_some_and(|dir| std::path::Path::new(dir) != std::path::Path::new(&job.cwd))
        {
            return Err("OpenCode session belongs to a different workspace".into());
        }
        permissions = session_rules(&existing["permissions"]);
        if existing["permissions"] != permissions {
            send(
                server
                    .request(routes::session_update(id))
                    .json(&json!({"permissions":permissions})),
            )
            .await?;
        }
        send(
            server
                .request(routes::session_switch_model(id))
                .json(&json!({"model":model})),
        )
        .await?;
        existing
    } else {
        session_data(
            read_json(server.request(routes::session_create()).json(
                &json!({"location":{"directory":job.cwd},"model":model,"permissions":permissions}),
            ))
            .await?,
        )
    };
    let id = session_id(&session, job)?;
    // A successful PATCH alone does not prove that a resumed session discarded
    // earlier grants. Recheck the effective rules after switching models.
    if job.access.read_only {
        let current = if job.resume.is_some() || session.get("permissions").is_none() {
            session_data(read_json(server.request(routes::session_get(&id))).await?)
        } else {
            session.clone()
        };
        if current["id"] != id
            || current["permissions"] != permissions
            || !confirmed_read_only(&current["permissions"])
        {
            return Err("OpenCode did not confirm read-only permissions".into());
        }
    }
    let tools = if !job.access.read_only {
        TurnTools::open(job).await?
    } else {
        None
    };
    let mcp_name = tools.as_ref().map(|_| rpc::session_mcp_server_name(&id));
    if let (Some(tools), Some(server_name)) = (&tools, &mcp_name) {
        let auth = format!("Bearer {}", tools.session.raw_token);
        let mcp_body =
            rpc::build_v2_mcp_put_body(&tools.session.endpoint, Some(&auth), Some(&job.cwd));
        let _ = send(
            server
                .request(rpc::extra_routes::mcp_put_for_directory(
                    server_name,
                    &job.cwd,
                ))
                .json(&mcp_body),
        )
        .await;
    }
    let stream = timeout(
        rpc::OPENCODE_V2_SUBSCRIPTION_TIMEOUT,
        send(
            server
                .request(routes::events())
                .header("accept", "text/event-stream"),
        ),
    );
    let catalog = server
        .request(routes::models())
        .query(&[("location[directory]", &job.cwd)]);
    let (stream, limit) = tokio::join!(stream, catalog::fetch(catalog, &slug));
    let stream = stream.map_err(|_| "OpenCode subscription timeout")??;
    running(job, state, id.clone()).await?;
    usage::opening(state, limit.or_else(|| catalog::limit(&session))).await?;
    let message_id = format!(
        "msg_coop_turn_{id}:{}",
        job.attempt["id"].as_str().ok_or("missing attempt")?
    );
    let (route, body) = if job.compact() {
        (routes::session_compact(&id), json!({"id":message_id}))
    } else {
        (
            routes::session_prompt(&id),
            rpc::build_v2_prompt_body(
                &message_id,
                &crate::provider_execution::plan_context::provider_prompt(job),
                &job.resolved_attachments,
                external,
            ),
        )
    };
    *interrupt = Some(Interrupt {
        request: server
            .request(routes::session_interrupt(&id))
            .query(&[("resume", "false")]),
        events: Some(Box::new(Subscription {
            stream,
            id,
            message_id,
            resumed: job.resume.is_some() && !job.compact(),
            decoder: Default::default(),
            frames: Default::default(),
            reply: Default::default(),
        })),
    });
    let request = server.request(route).json(&body);
    if job.compact() {
        state.compaction_started();
    } else {
        state.mark_prompt_dispatched();
    }
    submit(state, request).await?;
    let events = interrupt
        .as_mut()
        .and_then(|i| i.events.as_mut())
        .ok_or("OpenCode event subscription missing")?;
    // A plugin-backed catalog can be empty during cold startup. Refresh once
    // after prompting and keep processing SSE while metadata is in flight.
    let refresh = catalog::fetch(
        server
            .request(routes::models())
            .query(&[("location[directory]", &job.cwd)]),
        &slug,
    );
    tokio::pin!(refresh);
    let mut missing = state.compaction.limit.is_none();
    loop {
        let frame = tokio::select! {
            limit = &mut refresh, if missing => {
                missing = false;
                if state.compaction.limit.is_none() {
                    usage::opening(state, limit).await?;
                }
                continue;
            }
            frame = events.next() => frame?,
        };
        if handle_v2_frame(
            server,
            &frame.data,
            &events.id,
            &events.message_id,
            job,
            state,
            &mut events.reply,
        )
        .await?
        {
            return Ok(());
        }
    }
}

// The cancellation grace period continues the same SSE record, including UTF-8
// split across reads and any subsequent events already in the network chunk.
pub(super) struct Subscription {
    stream: Response,
    id: String,
    message_id: String,
    resumed: bool,
    decoder: reply::Events,
    frames: std::collections::VecDeque<rpc::SseFrame>,
    reply: Reply,
}

impl Subscription {
    async fn next(&mut self) -> Result<rpc::SseFrame> {
        loop {
            if let Some(frame) = self.frames.pop_front() {
                return Ok(frame);
            }
            // The outer turn watchdog owns idle time and approval pauses.
            let chunk = self
                .stream
                .chunk()
                .await
                .map_err(|_| "OpenCode stream failed")?
                .ok_or("OpenCode stream closed")?;
            if chunk.len() > LIMIT {
                return Err("OpenCode event batch too large".into());
            }
            for bytes in chunk.split_inclusive(|b| *b == b'\n') {
                self.frames.extend(self.decoder.frames(bytes)?);
                if self.frames.len() > MAX_BUFFERED_EVENTS {
                    return Err("too many buffered OpenCode events".into());
                }
            }
        }
    }

    pub(super) async fn drain(&mut self, state: &mut Turn<'_>) -> Result {
        loop {
            let frame = self.next().await?;
            let event: Value =
                serde_json::from_str(&frame.data).map_err(|_| "invalid OpenCode event")?;
            if self.reply.drain_event(
                &self.id,
                &self.message_id,
                self.resumed,
                &event,
                &mut state.compaction,
            ) {
                return Ok(());
            }
        }
    }
}

pub(super) async fn handle_v2_frame(
    server: &Server,
    raw_frame: &str,
    id: &str,
    message_id: &str,
    job: &Job,
    state: &mut Turn<'_>,
    reply: &mut Reply,
) -> Result<bool> {
    // The typed SSE decoder drops outer input/replay markers and the payload
    // of execution events missing executionID. Retain both for the same
    // ownership checks as the cancellation drain.
    let Ok(mut event) = serde_json::from_str::<Value>(raw_frame) else {
        return Ok(false);
    };
    if !reply.accept_v2_event(
        id,
        message_id,
        job.resume.is_some() && !job.compact(),
        &event,
    ) {
        return Ok(false);
    }
    let data = event["data"].take();
    let kind = event["type"].as_str().unwrap_or_default();
    if matches!(
        kind,
        "permission.asked" | "form.created" | "form.asked" | "question.asked"
    ) {
        let mut data = data;
        if data.is_object() && data.get("sessionID").is_none() {
            data["sessionID"] = json!(id);
        }
        if let Some(request) = rpc::opencode_request(kind, &data)
            && request.session == id
            && !job.compact()
        {
            interaction::respond(server, job, state, OpenCodeGeneration::V2, kind, request).await?;
        }
        return Ok(false);
    }
    if job.compact() {
        if !matches!(
            kind,
            "session.compaction.failed"
                | "session.compaction.ended"
                | "session.execution.succeeded"
                | "session.execution.failed"
                | "session.execution.interrupted"
        ) {
            return Ok(false);
        }
        let complete = confirm_v2_compaction(server, state, id, message_id)
            .await
            .inspect_err(|err| {
                state.record_failure(&data, err.as_reason().unwrap_or_default());
            })?;
        if !complete && data["executionID"].as_str().is_none_or(str::is_empty) {
            match kind {
                "session.execution.interrupted" => return Err(ProviderExecError::Interrupted),
                "session.execution.failed" => {
                    let msg = rpc::extract_v2_error_message(raw_frame)
                        .unwrap_or_else(|| "OpenCode compaction failed".to_owned());
                    state.record_failure(&data, &msg);
                    return Err(ProviderExecError::failed(msg));
                }
                _ => {}
            }
        }
        return Ok(complete);
    }
    match kind {
        "session.execution.succeeded"
        | "session.execution.failed"
        | "session.execution.interrupted"
        | "session.error" => {
            state.end_output();
            reply.usage.terminal(&mut state.compaction, &data);
            if data["executionID"].as_str().is_none_or(str::is_empty) {
                match kind {
                    "session.execution.succeeded" => {
                        reply.flush(state, true).await?;
                        return Ok(true);
                    }
                    "session.execution.failed" => {
                        let msg = extract_json_error(&data["error"])
                            .or_else(|| extract_json_error(&data))
                            .or_else(|| extract_json_error(&event))
                            .unwrap_or_else(|| "OpenCode execution failed".to_owned());
                        state.record_failure(&data, &msg);
                        return Err(ProviderExecError::failed(msg));
                    }
                    _ => {}
                }
            }
        }
        "session.retry.scheduled" => state.retry_started(),
        "session.step.started" | "session.execution.started" => state.retry_finished(),
        _ => {}
    }
    match kind {
        kind @ ("session.text.started" | "session.text.delta" | "session.text.ended") => {
            reply.text_frame(state, kind, &data).await?;
        }
        "session.compaction.started" => {
            state.compact_update("opencode", &data, false).await?;
        }
        "session.compaction.failed" => {
            state.compact_update("opencode", &data, false).await?;
            let detail = extract_json_error(&data["error"])
                .or_else(|| extract_json_error(&data))
                .unwrap_or_else(|| "OpenCode context compaction failed".to_owned());
            state.record_failure(&data, &detail);
            return Err(ProviderExecError::failed(detail));
        }
        "session.compaction.ended" => {
            finish_compaction(state, &data).await?;
        }
        "session.step.started" | "session.step.ended" | "session.step.failed" => {
            state.end_output();
            reply.usage.record(state, &data).await?;
        }
        "todo.updated" | "session.todo.updated" | "session.todos.updated" => {
            reply.todos(state, &data["todos"]).await?;
        }
        kind => {
            let done = reply.observe(kind, &data).inspect_err(|err| {
                if matches!(kind, "session.execution.failed" | "session.error") {
                    state.record_failure(&data, err.as_reason().unwrap_or_default());
                }
            })?;
            if done {
                reply.flush(state, true).await?;
            }
            if kind.starts_with("session.tool.") || kind.starts_with("session.reasoning.") {
                if matches!(
                    kind,
                    "session.tool.input.started"
                        | "session.tool.called"
                        | "session.reasoning.started"
                        | "session.reasoning.delta"
                ) {
                    reply.flush(state, true).await?;
                }
                reply.activity(state, kind, &data).await?;
            }
            return Ok(done);
        }
    }
    Ok(false)
}

async fn confirm_v2_compaction(
    server: &Server,
    state: &mut Turn<'_>,
    id: &str,
    message_id: &str,
) -> Result<bool> {
    // Restarting a session may first emit the interrupted predecessor's terminal event.
    let Some(message) = current_message(server.http.get(format!(
        "{}/api/session/{id}/message/{}",
        server.origin,
        rpc::percent_encode_segment(message_id)
    )))
    .await?
    else {
        return Ok(false);
    };
    if !confirmed_summary(&message, message_id)? {
        return Ok(false);
    }
    finish_compaction(state, &message).await?;
    if let Ok(usage) = read_json(
        server
            .http
            .get(format!(
                "{}/api/experimental/session/{id}/context/usage",
                server.origin
            ))
            .timeout(Duration::from_secs(5)),
    )
    .await
    {
        let usage = session_data(usage);
        if usage["sessionID"] == id && usage["compacted"] == true {
            record_compacted_usage(&mut state.compaction, &usage);
            state.publish_usage(false).await?;
            state.evaluate_budget(None)?;
        }
    }
    Ok(true)
}

pub(super) fn record_compacted_usage(
    progress: &mut crate::provider_execution::compaction::Progress,
    usage: &Value,
) {
    if let Some(estimate) = usage["estimatedTotal"].as_u64().filter(|n| *n > 0) {
        progress.estimate = Some(estimate);
    }
    progress.record_usage(None, catalog::limit(usage), Default::default());
}
