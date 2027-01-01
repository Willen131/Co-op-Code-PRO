//! Muse MSP session lifecycle.
use super::*;
use crate::provider_execution::{
    compaction::{Progress, TokenBreakdown},
    driver_options::validated_options,
    events::PlanStep,
};
use coop_provider_core::ProviderTurnRequest;
use coop_provider_muse::{MuseProviderError, MuseSessionMachine};

#[path = "muse/interaction.rs"]
mod interaction;
#[path = "muse/items.rs"]
mod items;
#[cfg(test)]
#[path = "muse/tests.rs"]
mod tests;

fn request(job: &Job, tools: Option<&TurnTools>) -> Result<ProviderTurnRequest> {
    let selection = job.effective_selection();
    let options = validated_options("muse", &selection["options"])?
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value.clone()))
        .collect();
    let mut request = ProviderTurnRequest {
        thread_id: coop_primitives::ThreadId::new(&job.thread)
            .map_err(|_| "invalid Muse thread")?,
        turn_id: coop_primitives::TurnId::new(
            job.attempt["id"]
                .as_str()
                .ok_or("missing Muse attempt id")?,
        )
        .map_err(|_| "invalid Muse turn")?,
        model: selection["model"]
            .as_str()
            .ok_or("missing Muse model")?
            .into(),
        prompt: crate::provider_execution::plan_context::provider_prompt(job).into_owned(),
        cwd: Some(job.cwd.clone().into()),
        runtime_mode: job.access.mode,
        interaction_mode: job.access.interaction,
        read_only: job.access.read_only,
        mcp_endpoint: tools.map(|t| t.session.endpoint.clone()),
        mcp_auth_token: tools.map(|t| t.session.raw_token.clone()),
        options,
    };
    request.set_resolved_attachments(&job.resolved_attachments);
    Ok(request)
}

#[derive(Clone, Copy)]
enum Meter {
    Opening,
    Context,
    Turn,
}

impl Meter {
    fn notification(method: Option<&Value>, data: &Value) -> Option<Self> {
        if data["subagentOrigin"].is_object() {
            return None;
        }
        match method?.as_str()? {
            "session/contextUsage" => Some(Self::Context),
            "session/tokenUsage" | "usage/changed" => Some(Self::Turn),
            _ => None,
        }
    }
}

fn record(progress: &mut Progress, frame: &Value, meter: Meter) {
    let tokens = ["usage", "tokenUsage", "token_usage"]
        .iter()
        .find_map(|key| frame.get(*key).filter(|v| v.is_object()))
        .unwrap_or(frame);
    let positive = |keys: &[&str]| {
        [&frame["contextUsage"], frame, tokens]
            .into_iter()
            .find_map(|data| {
                keys.iter()
                    .find_map(|key| data[*key].as_u64().filter(|n| *n > 0))
            })
    };
    let mut detail = TokenBreakdown::parse(tokens);
    let count = |keys: &[&str]| keys.iter().find_map(|key| tokens[*key].as_u64());
    detail.input_tokens = detail.input_tokens.or_else(|| count(&["promptTokens"]));
    detail.output_tokens = detail
        .output_tokens
        .or_else(|| count(&["completionTokens"]));
    detail.cached_input_tokens = detail.cached_input_tokens.or_else(|| {
        count(&[
            "cacheReadTokens",
            "cachedTokens",
            "cache_read_tokens",
            "cached_tokens",
        ])
    });
    detail.cache_creation_tokens = detail.cache_creation_tokens.or_else(|| {
        count(&[
            "cacheWriteTokens",
            "cache_write_tokens",
            "cache_creation_tokens",
        ])
    });
    detail.reasoning_output_tokens = detail
        .reasoning_output_tokens
        .or_else(|| count(&["reasoning_tokens"]));
    // A turn-wide token total is only a fallback before the first context snapshot.
    let used = positive(&["usedTokens", "used_tokens", "used"]).or_else(|| {
        if progress.used.is_some() || progress.completed {
            return None;
        }
        positive(&["totalTokens", "total_tokens"])
            .or_else(|| detail.input_tokens?.checked_add(detail.output_tokens?))
    });
    let limit = positive(&[
        "windowTokens",
        "maxTokens",
        "contextWindow",
        "window_tokens",
        "max_tokens",
        "context_window",
    ]);
    // Opening a resumed session reports previous work, including its breakdown.
    if matches!(meter, Meter::Opening) {
        progress.record_usage(used, limit, TokenBreakdown::default());
        return;
    }
    progress.record_usage(used, limit, detail);
    if matches!(meter, Meter::Turn) && detail != TokenBreakdown::default() {
        progress.record_turn_usage(detail);
    }
}

async fn usage(state: &mut Turn<'_>, frame: &Value, meter: Meter) -> Result {
    record(&mut state.compaction, frame, meter);
    state.publish_usage(false).await?;
    state.evaluate_budget(None)
}

async fn todo(state: &mut Turn<'_>, plan: &Value) -> Result {
    let Some(items) = plan["items"].as_array() else {
        return Ok(());
    };
    let steps = items
        .iter()
        .filter(|item| {
            let status = item["status"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            !matches!(status.as_str(), "cancelled" | "canceled" | "skipped")
        })
        .filter_map(PlanStep::parse)
        .collect();
    state
        .upsert_todo_plan(
            "muse",
            steps,
            plan["explanation"].as_str(),
            plan["status"].as_str(),
        )
        .await
}

#[derive(Default)]
struct Steering {
    pending: Option<(u64, String)>,
}

impl Steering {
    async fn send(
        &mut self,
        machine: &mut MuseSessionMachine,
        pipe: &mut Pipe,
        job: &Job,
    ) -> Result {
        if self.pending.is_some() {
            return Ok(());
        }
        let Some(hint) = job.steering.take_hint() else {
            return Ok(());
        };
        let input = json!([{"type":"text","text":hint.prompt}]);
        let Ok(steer) = machine.steer(&hint.effect_id, input) else {
            return job.steering.ack(hint.effect_id, false);
        };
        let id = steer.frame["id"].as_u64().ok_or("invalid Muse steer id")?;
        if let Err(err) = pipe.send(steer.frame).await {
            job.steering.ack(hint.effect_id, false)?;
            return Err(err);
        }
        self.pending = Some((id, hint.effect_id));
        Ok(())
    }

    fn settle(&mut self, job: &Job, accepted: bool) -> Result {
        if let Some((_, effect)) = self.pending.take() {
            job.steering.ack(effect, accepted)?;
        }
        Ok(())
    }
}

#[derive(Default)]
struct Session {
    machine: MuseSessionMachine,
    steering: Steering,
}

pub(super) async fn execute(
    pipe: &mut Pipe,
    job: &Job,
    ctx: &EffectExecutionContext,
    state: &mut Turn<'_>,
) -> Result {
    let mut session = Session::default();
    let run = drive(pipe, job, state, &mut session);
    let result = cancellable(job, ctx, super::super::compaction::bounded(job, run)).await;
    state.end_output();
    session.steering.settle(job, false)?;
    if session.machine.active_turn().is_some()
        && result
            .as_ref()
            .is_err_and(|e| e.is_interrupted() || e.is_timeout())
    {
        match timeout(
            state.cancel_grace(),
            interrupt(pipe, &mut session.machine, &mut state.compaction),
        )
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(_)) => tracing::warn!("Muse interrupt could not be delivered"),
            Err(_) => tracing::warn!("Muse interrupt grace elapsed"),
        }
    }
    result
}

async fn interrupt(
    pipe: &mut Pipe,
    machine: &mut MuseSessionMachine,
    progress: &mut Progress,
) -> Result {
    let command = format!("interrupt:{:032x}", rand::random::<u128>());
    let request = machine
        .interrupt(&command)
        .map_err(|_| "Muse interrupt unavailable")?;
    pipe.send(request.frame).await?;
    while machine.active_turn().is_some() {
        let Some((frame, _)) = read_frame(&mut pipe.output, &mut pipe.partial_frame).await? else {
            break;
        };
        for retry in cancellation_frame(machine, progress, &frame)? {
            if retry["method"] == "turn/interrupt" {
                pipe.send(retry).await?;
            }
        }
    }
    Ok(())
}

fn cancellation_frame(
    machine: &mut MuseSessionMachine,
    progress: &mut Progress,
    frame: &Value,
) -> Result<Vec<Value>> {
    use coop_provider_core::ProviderAdapterEvent as Event;
    if frame["params"]["isReplay"] == true {
        return Ok(Vec::new());
    }
    let output = machine
        .handle_frame(machine.host_epoch(), frame)
        .map_err(|_| "invalid Muse cancellation response")?;
    // The stop transaction may already have committed. Only collect metering here.
    for event in output.events {
        if let Event::ProviderSessionUpdated {
            provider_session,
            extra,
            ..
        } = event
            && let Some(meter) = Meter::notification(extra.get("method"), &provider_session)
        {
            record(progress, &provider_session, meter);
        }
    }
    Ok(output.outbound)
}

async fn drive(pipe: &mut Pipe, job: &Job, state: &mut Turn<'_>, session: &mut Session) -> Result {
    use coop_provider_core::{ProviderAdapterEvent as Event, TurnTerminalSuccessStatus};
    let Session { machine, steering } = session;
    let mut items = items::Items::default();
    let tools = if job.access.read_only {
        None
    } else {
        TurnTools::open(job).await?
    };
    let mut req = request(job, tools.as_ref())?;
    let id = job
        .resume
        .clone()
        .unwrap_or_else(|| format!("coop-{:032x}", rand::random::<u128>()));
    let mut call = machine
        .initialize(req.read_only)
        .map_err(|err| ProviderExecError::failed(format!("Muse initialize failed: {err}")))?
        .frame;
    pipe.send(call.clone()).await?;
    loop {
        if state.has_started() && !state.compaction.active {
            steering.send(machine, pipe, job).await?;
        }
        let (frame, bytes) = required_frame(&mut pipe.output, &mut pipe.partial_frame).await?;
        if frame["params"]["isReplay"] == true {
            continue;
        }
        let output = match machine.handle_frame(machine.host_epoch(), &frame) {
            Ok(output) => output,
            Err(MuseProviderError::Remote { method, .. }) if method == "turn/steer" => {
                steering.settle(job, false)?;
                continue;
            }
            Err(err) => {
                let message = extract_json_error(&frame["error"])
                    .unwrap_or_else(|| format!("Muse protocol failure: {err}"));
                state.record_failure(&frame["error"], &message);
                return Err(ProviderExecError::failed(message));
            }
        };
        if frame.get("result").is_some()
            && steering
                .pending
                .as_ref()
                .is_some_and(|(id, _)| frame["id"] == *id)
        {
            steering.settle(job, true)?;
            state.evaluate_budget(None)?;
        }
        for reply in output.outbound {
            // The MSP machine changes the JSON-RPC id when it retries a backpressured request.
            let resending_prompt = reply["method"] == "turn/start";
            if resending_prompt {
                state.retry_started();
            }
            if reply["method"] == "turn/steer"
                && let Some((id, _)) = &mut steering.pending
            {
                *id = reply["id"].as_u64().ok_or("invalid Muse steer retry id")?;
            } else if reply.get("method").is_some() && reply["method"] == call["method"] {
                call = reply.clone();
            }
            pipe.send(reply).await?;
            if resending_prompt {
                state.retry_finished();
            }
        }
        if frame["id"] == call["id"] && !frame["error"].is_null() {
            let detail = extract_json_error(&frame["error"])
                .unwrap_or_else(|| "Muse request rejected".to_owned());
            state.record_failure(&frame["error"], &detail);
            return Err(ProviderExecError::failed(detail));
        }
        if frame["id"] == call["id"] && frame.get("result").is_some() {
            match call["method"].as_str() {
                Some("initialize") => {
                    if !frame["result"]["grantedCapabilities"]
                        .as_array()
                        .is_some_and(|v| v.iter().any(|c| c == "sessionMcp"))
                    {
                        req.mcp_endpoint = None;
                        req.mcp_auth_token = None;
                    }
                    let open = if job.resume.is_some() {
                        machine.resume_session(&id, req.turn_id.as_str(), &req)
                    } else {
                        machine.start_session(&id, req.turn_id.as_str(), &req)
                    };
                    call = open
                        .map_err(|err| {
                            ProviderExecError::failed(format!("Muse session unavailable: {err}"))
                        })?
                        .frame;
                    pipe.send(call.clone()).await?;
                }
                Some("session/start" | "session/resume") => {
                    let opened = &frame["result"]["session"];
                    if opened["sessionId"] != id {
                        return Err("unexpected Muse session".into());
                    }
                    running(job, state, id.clone()).await?;
                    if let Some(context) = opened.get("contextUsage").filter(|v| v.is_object()) {
                        usage(state, context, Meter::Opening).await?;
                    }
                    call = if job.compact() {
                        machine.compact(req.turn_id.as_str())
                    } else {
                        machine.start_turn(&req)
                    }
                    .map_err(|err| {
                        ProviderExecError::failed(format!("Muse turn unavailable: {err}"))
                    })?
                    .frame;
                    pipe.send(call.clone()).await?;
                    if job.requested_compaction() {
                        state.compaction_started();
                    } else {
                        state.mark_prompt_dispatched();
                    }
                }
                _ => {}
            }
        }
        for event in output.events {
            match event {
                Event::ProviderTurnUpdated { extra, .. } => {
                    job.watchdog.touch_activity();
                    match extra.get("method").and_then(Value::as_str) {
                        Some("turn/retryScheduled" | "turn/modelRetryScheduled") => {
                            state.retry_started();
                        }
                        Some("turn/started") => state.retry_finished(),
                        _ => {}
                    }
                }
                Event::RuntimeRequestUpdated {
                    runtime_request: q, ..
                } if q["status"] == "pending" => {
                    let response = interaction::respond(machine, job, state, &q).await?;
                    pipe.send(response).await?;
                }
                Event::ProviderSessionUpdated {
                    provider_session: data,
                    extra,
                    ..
                } => {
                    if let Some(meter) = Meter::notification(extra.get("method"), &data) {
                        usage(state, &data, meter).await?;
                    }
                }
                Event::PlanUpdated { plan, .. } if plan["sessionId"] == id => {
                    todo(state, &plan).await?;
                }
                Event::TurnItemUpdated {
                    turn_item: item, ..
                } if item["kind"] == "compaction" && !item["subagentOrigin"].is_object() => {
                    state
                        .compact_update("muse", &item, item["status"] == "completed")
                        .await?;
                    if matches!(item["status"].as_str(), Some("failed" | "cancelled")) {
                        state.record_failure(
                            &item,
                            item["failureReason"]
                                .as_str()
                                .unwrap_or("Muse compaction failed"),
                        );
                        return Err("Muse compaction failed".into());
                    }
                }
                Event::TurnItemUpdated {
                    turn_item: item, ..
                } => {
                    items.account(&item, &frame, bytes)?;
                    items
                        .update(state, &item, frame["method"] == "item/delta")
                        .await?;
                }
                Event::TurnTerminalCompleted {
                    status: TurnTerminalSuccessStatus::Completed,
                    ..
                } => return Ok(()),
                Event::TurnTerminalCompleted { .. } => return Err(ProviderExecError::Interrupted),
                Event::TurnTerminalFailed { failure, .. } => {
                    state.failure = Some(failure.clone());
                    let msg = if failure.message.trim().is_empty() {
                        "Muse turn failed".to_owned()
                    } else {
                        failure.message
                    };
                    return Err(ProviderExecError::failed(msg));
                }
                _ => {}
            }
        }
    }
}
