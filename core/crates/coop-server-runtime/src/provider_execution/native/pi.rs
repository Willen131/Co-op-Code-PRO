use super::*;
use crate::provider_execution::{
    compaction::{Progress, TokenBreakdown},
    events::{PlanStep, ToolSpec, ToolStatus},
};
use coop_provider_rpc_http::{self as rpc, PiInboundOutcome, PiRpcCodec, PiUiReply};

mod stream;
#[cfg(test)]
mod tests;

mod meter;
pub(super) use meter::Meter;
use meter::Reading;

pub(super) async fn cancel(pipe: &mut Pipe, state: &mut Turn<'_>, meter: &mut Meter) {
    state.end_output();
    if !pipe.prompt_sent {
        return;
    }
    let grace = state.cancel_grace();
    let drain = async {
        pipe.send(json!({"type":"abort","id":"coop-abort"})).await?;
        loop {
            let frame = pipe.next().await?;
            if frame["isReplay"] == true || frame["parentToolCallId"].is_string() {
                continue;
            }
            match frame["type"].as_str() {
                Some("message_start") if frame["message"]["role"] == "assistant" => {
                    meter.begin(&mut state.compaction);
                }
                Some("message_end") if frame["message"]["role"] == "assistant" => {
                    meter.capture(&mut state.compaction, &frame["message"], Reading::Message);
                }
                Some("agent_settled") => {
                    meter.capture(&mut state.compaction, &frame, Reading::Settled);
                    return Ok::<(), ProviderExecError>(());
                }
                _ => {}
            }
        }
    };
    match timeout(grace, drain).await {
        Ok(Ok(())) => {}
        Ok(Err(_)) => tracing::debug!("Pi cancellation pipe closed"),
        Err(_) => tracing::warn!("Pi cancellation grace elapsed"),
    }
}

async fn todo(state: &mut Turn<'_>, data: &Value) -> Result {
    let Some(list) = ["todos", "steps", "items", "plan"]
        .iter()
        .find_map(|&key| data[key].as_array())
        .or_else(|| data.as_array())
    else {
        return Ok(());
    };
    let steps = list.iter().filter_map(PlanStep::parse).collect();
    state
        .upsert_todo_plan(
            "pi",
            steps,
            data["explanation"].as_str(),
            data["status"].as_str(),
        )
        .await
}

async fn tool(state: &mut Turn<'_>, frame: &Value) -> Result {
    let key = frame["toolCallId"]
        .as_str()
        .ok_or("missing Pi tool call id")?;
    let name = frame["toolName"].as_str();
    let status = match frame["type"].as_str() {
        Some("tool_execution_end") if frame["isError"] == true => ToolStatus::Failed,
        Some("tool_execution_end") => ToolStatus::Completed,
        _ => ToolStatus::Running,
    };
    let output = ["result", "output", "partialResult"]
        .iter()
        .find_map(|name| frame.get(*name).filter(|v| !v.is_null()));
    let spec = ToolSpec::dynamic(status, name, frame.get("args"), output);
    if let Some(parent) = frame["parentToolCallId"].as_str() {
        return state.upsert_child_tool(parent, key, spec).await;
    }
    state.upsert_tool_item(key, spec).await?;
    if matches!(
        name,
        Some("write_todos" | "TodoWrite" | "todowrite" | "update_plan" | "task_plan")
    ) && status != ToolStatus::Failed
    {
        todo(state, &frame["args"]).await?;
        if let Some(result) = output {
            todo(state, result.get("details").unwrap_or(result)).await?;
        }
    }
    Ok(())
}

pub(super) fn mcp_env(tools: Option<&TurnTools>, job: &Job) -> Vec<(String, String)> {
    let mcp_session = tools.map(|t| rpc::PiMcpSessionConfig {
        endpoint: t.session.endpoint.clone(),
        authorization_header: format!("Bearer {}", t.session.raw_token),
    });
    let spec = rpc::build_pi_rpc_launch(&rpc::PiRpcLaunchConfig {
        mcp_session,
        disable_extensions: job.access.read_only,
        disable_tools: job.access.read_only,
        ..Default::default()
    });
    spec.env.into_iter().collect()
}

pub(super) fn arguments(program: &Program, job: &Job) -> Result<Vec<String>> {
    let restricted = job.access.read_only;
    if program
        .args
        .iter()
        .any(|arg| arg == "--" || arg == "--api-key" || arg.starts_with("--api-key="))
    {
        return Err("unsupported Pi launch arguments".into());
    }
    if job
        .resume
        .as_ref()
        .is_some_and(|s| !std::path::Path::new(s).is_absolute())
    {
        return Err("invalid Pi session file".into());
    }
    let mut args = rpc::build_pi_rpc_launch(&rpc::PiRpcLaunchConfig {
        launch_args: program.args.clone(),
        session_path: job.resume.clone(),
        disable_extensions: restricted,
        disable_tools: restricted,
        ..Default::default()
    })
    .args;
    if model(job)? != "default" {
        args.extend(["--model".into(), model(job)?.into()]);
    }
    if let Some(level) = option_by_id(job, "thinking") {
        args.extend(["--thinking".into(), level.into()]);
    }
    let section = crate::provider_execution::plan_context::prompt_section(job);
    if !section.is_empty() && !crate::provider_execution::plan_context::pi_has_append(&program.args)
    {
        args.extend(["--append-system-prompt".into(), section.into()]);
    }
    Ok(args)
}

fn ui_question(e: &Value) -> Option<Value> {
    let title = e["title"].as_str()?.trim();
    if title.is_empty()
        || title.len() > 8192
        || ["isSecret", "secret", "sensitive", "writeOnly"]
            .iter()
            .any(|k| e[*k] == true)
        || matches!(e["format"].as_str(), Some("password" | "secret" | "token"))
    {
        return None;
    }
    let mut q = json!({"id":"value","question":title});
    match e["method"].as_str()? {
        "select" => {
            let options = e["options"].as_array()?;
            if options.is_empty() || options.len() > 128 {
                return None;
            }
            let mut choices = Vec::new();
            for option in options {
                let label = option.as_str().or_else(|| option["label"].as_str())?;
                let value = option.get("value").map_or(Some(label), Value::as_str)?;
                if label.trim().is_empty() || value.trim().is_empty() {
                    return None;
                }
                choices.push(json!({"label":label,"value":value}));
            }
            q["options"] = json!(choices);
            q["allowCustomAnswer"] = json!(false);
        }
        "editor" | "input" => {
            q["required"] = json!(false);
            q["allowCustomAnswer"] = json!(true);
            q["options"] = json!([]);
            if let Some(prefill) = e["prefill"].as_str() {
                q["initialAnswer"] = json!(prefill);
            }
            if let Some(hint) = e["placeholder"].as_str().filter(|s| !s.is_empty()) {
                if title.len().saturating_add(hint.len()) >= 8192 {
                    return None;
                }
                q["question"] = json!(format!("{title}\n{hint}"));
            }
        }
        _ => return None,
    }
    Some(json!([q]))
}

fn confirmation(decision: Option<&str>) -> PiUiReply {
    match decision {
        Some("accept") => PiUiReply::Confirm(true),
        Some("decline") => PiUiReply::Confirm(false),
        _ => PiUiReply::Cancelled,
    }
}

async fn ui_reply(job: &Job, state: &mut Turn<'_>, e: &Value) -> Result<Option<PiUiReply>> {
    if matches!(
        e["method"].as_str(),
        Some("notify" | "setStatus" | "setWidget" | "setTitle" | "set_editor_text")
    ) {
        return Ok(None);
    }
    if !state.has_started() || *job.cancel.borrow() {
        return Ok(Some(PiUiReply::Cancelled));
    }
    let reply = if e["method"] == "confirm" && !job.access.read_only {
        let prompt = format!(
            "{} {}",
            e["title"].as_str().unwrap_or_default(),
            e["message"].as_str().unwrap_or_default()
        );
        let decision =
            permission::ask_decision(job, state, "pi", &prompt, permission::ONCE).await?;
        confirmation(decision.as_deref())
    } else if let Some(raw) = ui_question(e) {
        match questions::ask(job, state, &raw).await? {
            Some(a) => PiUiReply::Value(a.fields["value"].as_str().unwrap_or_default().to_owned()),
            None => PiUiReply::Cancelled,
        }
    } else {
        PiUiReply::Cancelled
    };
    Ok(Some(reply))
}

async fn receive(
    pipe: &mut Pipe,
    codec: &mut PiRpcCodec,
    job: &Job,
    state: &mut Turn<'_>,
) -> Result<PiInboundOutcome> {
    loop {
        let frame = pipe.next().await?;
        let failure = (frame["type"] == "response" && frame["success"] == false)
            .then(|| frame["error"].clone());
        match codec.handle_inbound(frame) {
            response @ PiInboundOutcome::Response { .. } => {
                if let PiInboundOutcome::Response {
                    command,
                    result: Err(detail),
                    ..
                } = &response
                    && command != "steer"
                {
                    state.record_failure(failure.as_ref().unwrap_or(&Value::Null), detail);
                }
                return Ok(response);
            }
            PiInboundOutcome::Event(e) if e["isReplay"] == true => continue,
            PiInboundOutcome::Event(e) if e["type"] == "extension_ui_request" => {
                let id = e["id"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("invalid Pi UI request")?;
                if let Some(reply) = ui_reply(job, state, &e).await? {
                    pipe.send(rpc::build_extension_ui_response(id, &reply))
                        .await?;
                }
            }
            PiInboundOutcome::DroppedNonJson => return Err("invalid Pi response".into()),
            other => return Ok(other),
        }
    }
}

pub(super) async fn run(
    pipe: &mut Pipe,
    job: &Job,
    state: &mut Turn<'_>,
    meter: &mut Meter,
) -> Result {
    let mut pending = None;
    let result = session(pipe, job, state, &mut pending, meter).await;
    state.end_output();
    if let Some((_, effect)) = pending {
        job.steering.ack(effect, false)?;
    }
    result
}

fn settle_steer(
    job: &Job,
    pending: &mut Option<(String, String)>,
    id: &str,
    accepted: bool,
) -> Result {
    let (expected, effect) = pending.take().ok_or("unexpected Pi steer response")?;
    job.steering.ack(effect, expected == id && accepted)?;
    if expected != id {
        return Err("mismatched Pi steer response".into());
    }
    Ok(())
}

async fn session(
    pipe: &mut Pipe,
    job: &Job,
    state: &mut Turn<'_>,
    pending_steer: &mut Option<(String, String)>,
    meter: &mut Meter,
) -> Result {
    let mut codec = PiRpcCodec::new();
    let (_, request) = codec.encode_request("get_state", Default::default());
    pipe.send(request).await?;
    let (id, opening) = timeout(rpc::DEFAULT_PI_REQUEST_TIMEOUT, async {
        loop {
            if let PiInboundOutcome::Response { result, .. } =
                receive(pipe, &mut codec, job, state).await?
            {
                let data = result.map_err(|err| {
                    ProviderExecError::failed(format!("Pi state unavailable: {err}"))
                })?;
                let file = data["sessionFile"]
                    .as_str()
                    .filter(|f| std::path::Path::new(f).is_absolute())
                    .ok_or("missing Pi session file")?;
                if job.resume.as_deref().is_some_and(|s| s != file) || data["isStreaming"] == true {
                    return Err(ProviderExecError::from("Pi session unavailable"));
                }
                return Ok((file.to_owned(), data));
            }
        }
    })
    .await
    .map_err(|_| "Pi state timeout")??;
    running(job, state, id).await?;
    meter.publish(state, &opening, Reading::Opening).await?;
    drop(opening);
    if job.requested_compaction() {
        let custom = job.text.trim().strip_prefix("/compact").map(str::trim);
        let (_, request) = codec.encode_request("compact", rpc::build_pi_compact_fields(custom));
        pipe.send(request).await?;
        state.compaction_started();
        pipe.prompt_sent = true;
        loop {
            if let PiInboundOutcome::Response { result, .. } =
                receive(pipe, &mut codec, job, state).await?
            {
                let data = result.map_err(|err| {
                    ProviderExecError::failed(format!("Pi compaction failed: {err}"))
                })?;
                if data["summary"].as_str().is_none_or(|s| s.trim().is_empty()) {
                    return Err("Pi returned no compaction summary".into());
                }
                state.compaction.finish("pi", &data);
                state.compaction_finished();
                state.publish_usage(false).await?;
                return state.evaluate_budget(None);
            }
        }
    }
    let (_, prompt) = codec.encode_request(
        "prompt",
        rpc::build_pi_prompt_fields(
            &crate::provider_execution::plan_context::provider_prompt(job),
            &job.resolved_attachments,
        ),
    );
    pipe.send(prompt).await?;
    state.mark_prompt_dispatched();
    pipe.prompt_sent = true;
    let mut stream = stream::Stream::default();
    let mut settled = false;
    let mut last_error: Option<coop_provider_core::ProviderFailure> = None;
    // A prompt acknowledgement can follow settlement, but a late steer cannot
    // affect the finished turn. Leave that receipt to the session finalizer.
    while !settled || codec.pending_count() > usize::from(pending_steer.is_some()) {
        if !settled
            && !state.compaction.active
            && pending_steer.is_none()
            && let Some(hint) = job.steering.take_hint()
        {
            let mut fields = serde_json::Map::new();
            fields.insert("message".into(), json!(hint.prompt));
            let (id, steer) = codec.encode_request("steer", fields);
            *pending_steer = Some((id, hint.effect_id));
            pipe.send(steer).await?;
        }
        match receive(pipe, &mut codec, job, state).await? {
            PiInboundOutcome::Response {
                id,
                command,
                result,
            } if command == "steer" => {
                settle_steer(job, pending_steer, &id, !settled && result.is_ok())?;
            }
            PiInboundOutcome::Response { result, .. } => {
                result.map_err(|err| {
                    ProviderExecError::failed(format!("Pi rejected prompt: {err}"))
                })?;
            }
            // A late prompt receipt can follow agent_settled. Never reopen the turn.
            PiInboundOutcome::Event(_) if settled => continue,
            PiInboundOutcome::Event(frame) => match frame["type"].as_str() {
                Some("tool_execution_start" | "tool_execution_update" | "tool_execution_end") => {
                    if frame["type"] == "tool_execution_start"
                        && frame["parentToolCallId"].is_null()
                    {
                        stream.boundary(state).await?;
                    }
                    tool(state, &frame).await?;
                }
                _ if frame["parentToolCallId"].is_string() => continue,
                Some("auto_retry_start") => state.retry_started(),
                Some("auto_retry_end") => state.retry_finished(),
                Some("compaction_start" | "auto_compaction_start") => {
                    state.compact_update("pi", &frame, false).await?
                }
                Some("compaction_end" | "auto_compaction_end")
                    if frame["aborted"] != true
                        && frame["result"]["summary"]
                            .as_str()
                            .is_some_and(|s| !s.trim().is_empty()) =>
                {
                    state.compact_update("pi", &frame["result"], true).await?;
                    state.publish_usage(false).await?;
                    state.evaluate_budget(None)?;
                }
                Some("compaction_end" | "auto_compaction_end") => {
                    state.compact_update("pi", &frame, false).await?;
                    let detail = extract_json_error(&frame["error"])
                        .or_else(|| extract_json_error(&frame))
                        .unwrap_or_else(|| "Pi context compaction failed".to_owned());
                    state.record_failure(&frame, &detail);
                    return Err(ProviderExecError::failed(detail));
                }
                Some("message_start") if frame["message"]["role"] == "assistant" => {
                    state.retry_finished();
                    stream.boundary(state).await?;
                    meter.begin(&mut state.compaction);
                }
                Some("message_update")
                    if frame["message"]["role"]
                        .as_str()
                        .is_none_or(|r| r == "assistant") =>
                {
                    let update = &frame["assistantMessageEvent"];
                    stream.update(state, update).await?;
                    if update["partial"]["usage"].is_object() {
                        meter
                            .publish(state, &update["partial"], Reading::Message)
                            .await?;
                    }
                }
                Some("todo_list" | "todo_update" | "plan.updated") => todo(state, &frame).await?,
                Some("message_end") if frame["message"]["role"] == "assistant" => {
                    let message = &frame["message"];
                    stream.finish(state, message).await?;
                    meter.publish(state, message, Reading::Message).await?;
                    match frame["message"]["stopReason"].as_str() {
                        Some("aborted") => return Err(ProviderExecError::Interrupted),
                        Some("error") => {
                            let detail = extract_json_error(message)
                                .or_else(|| extract_json_error(&frame["error"]))
                                .unwrap_or_else(|| "Pi turn failed".into());
                            last_error = Some(
                                coop_provider_core::ProviderFailure::from_error(message, detail)
                                    .classify(&frame),
                            );
                        }
                        _ => last_error = None,
                    }
                }
                Some("agent_settled") => {
                    state.end_output();
                    meter.publish(state, &frame, Reading::Settled).await?;
                    if frame["aborted"] == true {
                        return Err(ProviderExecError::Interrupted);
                    }
                    if !frame["error"].is_null() {
                        let detail = extract_json_error(&frame["error"])
                            .unwrap_or_else(|| "Pi turn failed".into());
                        state.record_failure(&frame, &detail);
                        return Err(ProviderExecError::failed(detail));
                    }
                    if let Some(failure) = last_error.take() {
                        let err = ProviderExecError::failed(&failure.message);
                        state.failure = Some(failure);
                        return Err(err);
                    }
                    settled = true;
                }
                _ => {}
            },
            _ => return Err("invalid Pi event".into()),
        }
    }
    Ok(())
}
