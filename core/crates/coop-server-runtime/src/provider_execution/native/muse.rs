//! Muse MSP session lifecycle.
use super::*;
use crate::provider_execution::claude;

pub(super) async fn run_muse(pipe: &mut Pipe, job: &Job, state: &mut Turn<'_>) -> Result {
    use coop_provider_core::{ProviderAdapterEvent as Event, TurnTerminalSuccessStatus};
    let mut machine = coop_provider_muse::MuseSessionMachine::new();
    let tools = if job.access.read_only {
        None
    } else {
        TurnTools::open(job).await?
    };
    let mut req = claude::request(job, tools.as_ref())?;
    req.options.clear();
    req.set_resolved_attachments(&job.resolved_attachments);
    let id = job
        .resume
        .clone()
        .unwrap_or_else(|| format!("coop-{:032x}", rand::random::<u128>()));
    let mut call = machine
        .initialize(req.read_only)
        .map_err(|_| "Muse initialize failed")?
        .frame;
    pipe.send(call.clone()).await?;
    loop {
        let frame = pipe.next().await?;
        let output = machine
            .handle_frame(machine.host_epoch(), &frame)
            .map_err(|_| "Muse protocol failure")?;
        for reply in output.outbound {
            pipe.send(reply).await?;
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
                    call = open.map_err(|_| "Muse session unavailable")?.frame;
                    pipe.send(call.clone()).await?;
                }
                Some("session/start" | "session/resume") => {
                    running(job, state, id.clone()).await?;
                    call = if job.compact() {
                        machine.compact(req.turn_id.as_str())
                    } else {
                        machine.start_turn(&req)
                    }
                    .map_err(|_| "Muse turn unavailable")?
                    .frame;
                    pipe.send(call.clone()).await?;
                }
                _ => {}
            }
        }
        for event in output.events {
            match event {
                Event::ProviderSessionUpdated {
                    provider_session: usage,
                    extra,
                    ..
                } if extra.get("method").and_then(Value::as_str)
                    == Some("session/contextUsage")
                    && usage["sessionId"] == id =>
                {
                    if let Some(used) = usage["usedTokens"].as_u64() {
                        state.compaction.used = Some(used);
                        state.compaction.limit = usage["windowTokens"].as_u64().filter(|n| *n > 0);
                    }
                }
                Event::TurnItemUpdated {
                    turn_item: item, ..
                } if item["kind"] == "compaction" => {
                    state
                        .compact_update("muse", &item, item["status"] == "completed")
                        .await?;
                    if matches!(item["status"].as_str(), Some("failed" | "cancelled")) {
                        return Err("Muse compaction failed");
                    }
                }
                Event::TurnItemUpdated {
                    turn_item: item, ..
                } if item["kind"] == "agentMessage" => {
                    if let Some(text) = item["text"].as_str() {
                        let key = item["itemId"].to_string();
                        let idx = if let Some(pos) = state.messages.iter().position(|(k, _)| k == &key) {
                            state.messages[pos].1 = text.to_owned();
                            pos
                        } else {
                            state.messages.push((key, text.to_owned()));
                            state.messages.len() - 1
                        };
                        if item["status"] != "completed" && !text.is_empty() {
                            let _ = state.partial(idx).await;
                        }
                    }
                }
                Event::TurnItemUpdated {
                    turn_item: item, ..
                } if matches!(item["kind"].as_str(), Some("reasoning" | "toolCall" | "commandExecution")) => {
                    let act_type = if item["kind"] == "reasoning" { "reasoning" } else { "dynamic_tool" };
                    let status = if item["status"] == "completed" { "completed" } else if item["status"] == "failed" { "failed" } else { "running" };
                    let _ = state.activity(
                        0,
                        json!({"type": act_type, "status": status, "text": item["text"], "toolName": item["toolName"], "input": item["input"], "output": item["output"]}),
                    ).await;
                }
                Event::TurnTerminalCompleted {
                    status: TurnTerminalSuccessStatus::Completed,
                    ..
                } => return Ok(()),
                Event::TurnTerminalCompleted { .. } => return Err("interrupted"),
                Event::TurnTerminalFailed { .. } => return Err("Muse turn failed"),
                _ => {}
            }
        }
    }
}
