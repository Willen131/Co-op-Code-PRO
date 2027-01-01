//! Stream-json Claude sessions retain their native control binding until background work settles.
use super::{
    Handler, Job,
    events::Turn,
    exec_error::{ExecResult, ProviderExecError, cancellable, wait_cancelled},
    tools::TurnTools,
};
use crate::{CommitCommandInput, EffectExecutionContext, EventSink};
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_provider_claude::{ClaudeSession, DRIVER_KIND};
use coop_provider_core::{
    ProviderAdapterEvent as Event, ProviderTurnRequest, TurnTerminalSuccessStatus,
};
use serde_json::{Map, Value, json};
use std::{collections::HashMap, time::Duration};
use tokio::time::timeout;

mod control;
mod projection;
pub(crate) use projection::project;
mod tasks;
#[cfg(test)]
mod tests;
mod usage;

type Outcome<T> = ExecResult<T>;

pub(super) fn options(value: &Value) -> Outcome<Map<String, Value>> {
    let validated = super::driver_options::validated_options(DRIVER_KIND, value)?;
    Ok(validated
        .into_iter()
        .map(|(id, v)| (id.to_owned(), v.clone()))
        .collect())
}

pub(super) fn request(job: &Job, tools: Option<&TurnTools>) -> Outcome<ProviderTurnRequest> {
    let selection = job.effective_selection();
    let mut options = options(&selection["options"])?;
    let instructions = super::plan_context::prompt_section(job);
    if !instructions.is_empty() {
        options.insert("appendSystemPrompt".into(), json!(instructions));
    }
    if let Some(resume) = &job.resume {
        options.insert("resume".into(), json!(resume));
    }
    options.insert("runOrdinal".into(), job.run["ordinal"].clone());
    let mut req = ProviderTurnRequest {
        thread_id: coop_primitives::ThreadId::new(&job.thread)
            .map_err(|_| "invalid Claude thread")?,
        turn_id: coop_primitives::TurnId::new(
            job.attempt["id"].as_str().ok_or("missing attempt id")?,
        )
        .map_err(|_| "invalid Claude turn")?,
        model: selection["model"].as_str().ok_or("missing model")?.into(),
        prompt: super::plan_context::provider_prompt(job).into_owned(),
        cwd: Some(job.cwd.clone().into()),
        runtime_mode: job.access.mode,
        interaction_mode: job.access.interaction,
        read_only: job.access.read_only,
        mcp_endpoint: tools.map(|t| t.session.endpoint.clone()),
        mcp_auth_token: tools.map(|t| t.session.raw_token.clone()),
        options,
    };
    req.set_resolved_attachments(&job.resolved_attachments);
    Ok(req)
}

pub(super) const STARTUP_PIPE_CLOSED: &str = "Claude startup failed: input pipe closed";

pub(super) fn startup_error(err: coop_provider_claude::ClaudeProviderError) -> ProviderExecError {
    if let coop_provider_claude::ClaudeProviderError::Io(io) = &err
        && io.kind() == std::io::ErrorKind::BrokenPipe
    {
        return ProviderExecError::failed(STARTUP_PIPE_CLOSED);
    }
    control::execution_error("Claude startup failed", err)
}

pub(super) async fn execute(
    handler: &Handler,
    configured: Option<&super::programs::Program>,
    job: &Job,
    ctx: &EffectExecutionContext,
    state: &mut Turn<'_>,
) -> Outcome<()> {
    if *job.cancel.borrow() || ctx.is_cancelled() {
        return Err(ProviderExecError::Interrupted);
    }
    let program = configured
        .map(|p| p.path.as_path())
        .or(handler.claude.as_deref())
        .ok_or("missing Claude executable")?;
    let program_str = program.to_str().ok_or("missing Claude executable")?;
    let tools = cancellable(job, ctx, TurnTools::open(job)).await?;
    let req = request(job, tools.as_ref())?;
    let env_slice = configured.map_or(&[][..], |p| p.environment.as_slice());
    let mut session = cancellable(job, ctx, async {
        ClaudeSession::spawn_with_env(program_str, &req, env_slice)
            .await
            .map_err(startup_error)
    })
    .await?;
    let provider = job.run["providerThreadId"]
        .as_str()
        .ok_or("missing Claude provider thread")?;
    let sid = tools
        .as_ref()
        .map(|t| t.session.provider_session_id.clone())
        .unwrap_or_else(|| format!("provider-session:{}", req.turn_id));
    let binding = handler.tasks.register(
        &sid,
        &job.thread,
        provider,
        DRIVER_KIND,
        session.task_control(),
    );
    let mut user = job.cancel.subscribe();
    let mut worker = ctx.cancel_rx.clone();
    let mut live = Live {
        sink: &handler.sink,
        job,
        ctx,
        provider: Value::Null,
        tasks: HashMap::new(),
        meter: usage::Meter::default(),
    };
    let outcome = tokio::select! {
        biased;
        _=wait_cancelled(&mut user)=>Err(ProviderExecError::Interrupted),
        _=wait_cancelled(&mut worker)=>Err(ProviderExecError::Interrupted),
        result=super::compaction::bounded(job,live.run(&mut session,state,&sid))=>result
    };
    state.end_output();
    drop(binding);
    drop(tools);
    if outcome
        .as_ref()
        .is_err_and(|e| e.is_interrupted() || e.is_timeout())
    {
        live.meter.interrupt(&mut session, job, state).await;
    }
    if outcome.is_ok()
        && let Some(target) = handler.tasks.suggestion_target(&job.thread)
        && let Some(native) = state.thread_id.clone()
    {
        let run = job.run["id"].clone();
        // Claude emits the native suggestion after result. Do not delay committing the completed turn.
        tokio::spawn(async move {
            tokio::select! {
                _=target.closed()=>{},
                received=timeout(Duration::from_secs(4),session.take_suggestion(&native))=>{
                    if let Ok(Some(text))=received{target.send_replace(json!({"runId":run,"text":text}));}
                }
            }
            let _ = session.cancel().await;
        });
    } else {
        let _ = session.cancel().await;
    }
    if !live.provider.is_null() {
        live.provider["status"] = json!("idle");
        live.provider["pendingBackgroundTasks"] = json!([]);
        let now = live.now()?;
        let mut closed = Vec::new();
        for task in live.tasks.values_mut().filter(|t| t["status"] == "running") {
            task["status"] = json!(if outcome
                .as_ref()
                .is_err_and(ProviderExecError::is_interrupted)
            {
                "cancelled"
            } else {
                "failed"
            });
            task["updatedAt"] = json!(now);
            task["completedAt"] = json!(now);
            closed.push(task.clone());
        }
        if let Err(error) = live.publish(closed).await {
            if !outcome
                .as_ref()
                .is_err_and(|e| e.is_interrupted() || e.is_timeout())
            {
                return Err(error);
            }
            tracing::warn!("Claude session closed after interruption without a live task lease");
        }
    }
    outcome
}

struct Live<'a> {
    sink: &'a EventSink,
    job: &'a Job,
    ctx: &'a EffectExecutionContext,
    provider: Value,
    tasks: HashMap<String, Value>,
    meter: usage::Meter,
}

impl Live<'_> {
    fn workflow(&mut self, raw: &Value) -> Outcome<Option<Value>> {
        let key = raw["task_id"].as_str().ok_or("missing Claude task")?;
        let progress = raw["workflow_progress"].as_array();
        if raw["task_type"] != "local_workflow"
            && !progress.is_some_and(|v| !v.is_empty())
            && !self.tasks.contains_key(key)
        {
            return Ok(None);
        }
        let now = self.now()?;
        let task=self.tasks.entry(key.to_owned()).or_insert_with(||json!({
            "id":format!("workflow:{}:{key}",self.job.attempt["id"].as_str().unwrap_or_default()),
            "threadId":self.job.thread,"runId":self.job.run["id"],"parentNodeId":self.job.node["id"],
            "origin":"provider_native","createdBy":"agent","driver":DRIVER_KIND,"providerInstanceId":self.job.run["providerInstanceId"],
            "providerThreadId":self.job.run["providerThreadId"],"childThreadId":null,"nativeTaskRef":{"driver":DRIVER_KIND,"nativeId":key,"strength":"strong"},
            "prompt":"","title":raw["description"],"model":null,"startedAt":now,"completedAt":null,"result":null,
            "workflow":{"phases":[],"agents":[]}
        }));
        if let Some(name) = raw["description"].as_str() {
            task["workflow"]["name"] = json!(name);
        }
        for entry in progress.into_iter().flatten() {
            let key = match entry["type"].as_str() {
                Some("workflow_phase") => "phases",
                Some("workflow_agent") => "agents",
                _ => continue,
            };
            let Some(index) = entry["index"].as_u64() else {
                continue;
            };
            let entries = task["workflow"][key]
                .as_array_mut()
                .ok_or("invalid workflow")?;
            if let Some(existing) = entries.iter_mut().find(|e| e["index"] == index) {
                *existing = entry.clone();
            } else {
                entries.push(entry.clone());
            }
        }
        let status = if raw["subtype"] == "task_notification" {
            task["completedAt"] = json!(now);
            task["result"] = raw["summary"].clone();
            match raw["status"].as_str() {
                Some("completed") => "completed",
                Some("stopped" | "cancelled") => "cancelled",
                _ => "failed",
            }
        } else {
            "running"
        };
        task["status"] = json!(status);
        task["updatedAt"] = json!(now);
        Ok(Some(task.clone()))
    }

    fn now(&self) -> Outcome<String> {
        self.sink
            .kernel()
            .read(|db| {
                Ok(
                    db.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |r| {
                        r.get(0)
                    })?,
                )
            })
            .map_err(|_| ProviderExecError::from("Claude timestamp unavailable"))
    }

    async fn publish(&mut self, changed: Vec<Value>) -> Outcome<()> {
        self.ctx.heartbeat().map_err(|_| "Claude lease lost")?;
        if self.provider["id"].is_null() {
            return Err("Claude task before initialization".into());
        }
        // Usage commits independently between roster changes, even after a native result.
        let (now, earlier): (String, Option<String>) = self
            .sink
            .kernel()
            .read(|db| {
                Ok(db.query_row(
                    "SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now'),
                  (SELECT payload_json FROM orchestration_v2_projection_provider_threads
                   WHERE thread_id=?1 AND provider_thread_id=?2 AND driver='claudeAgent'
                     AND provider_instance_id=?3)",
                    (
                        &self.job.thread,
                        self.provider["id"].as_str(),
                        self.provider["providerInstanceId"].as_str(),
                    ),
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?)
            })
            .map_err(|_| "cannot load Claude provider thread")?;
        if let Some(raw) = earlier {
            let prior: Value =
                serde_json::from_str(&raw).map_err(|_| "invalid Claude provider thread")?;
            for key in [
                "createdAt",
                "firstRunOrdinal",
                "forkedFrom",
                "handoffIds",
                "nativeMetadata",
                "contextUsage",
            ] {
                if let Some(v) = prior.get(key) {
                    self.provider[key] = v.clone();
                }
            }
            if prior["postCompactionPending"] == true && prior["contextUsage"].is_null() {
                self.provider["postCompactionPending"] = json!(true);
            } else if let Some(fields) = self.provider.as_object_mut() {
                fields.remove("postCompactionPending");
            }
        }
        if self.provider["createdAt"].is_null() {
            self.provider["createdAt"] = json!(now);
        }
        self.provider["updatedAt"] = json!(now);
        let id = format!("claude:{:032x}", rand::random::<u128>());
        let events = std::iter::once(("provider-thread.updated", self.provider.clone()))
            .chain(changed.into_iter().map(|p| ("subagent.updated", p)))
            .enumerate()
            .map(|(i, (kind, payload))| OrchestrationDomainEvent {
                base: EventBase {
                    id: format!("evt:{id}:{i}"),
                    thread_id: self.job.thread.clone(),
                    run_id: self.job.run["id"].as_str().map(str::to_owned),
                    node_id: self.job.node["id"].as_str().map(str::to_owned),
                    raw_event_id: None,
                    driver: Some(DRIVER_KIND.into()),
                    provider_instance_id: self.job.run["providerInstanceId"]
                        .as_str()
                        .map(str::to_owned),
                    occurred_at: now.clone(),
                },
                event_type: kind.into(),
                payload,
            })
            .collect();
        self.sink
            .commit_command(CommitCommandInput {
                command_id: id,
                command_type: "provider.event".into(),
                aggregate_kind: "thread".into(),
                aggregate_id: self.job.thread.clone(),
                occurred_at: now,
                actor_kind: "provider".into(),
                events,
                effects: vec![],
                cancel_outbox: None,
                barrier_threads: vec![],
            })
            .await
            .map_err(|_| "cannot publish Claude task status")?;
        Ok(())
    }

    async fn run(
        &mut self,
        session: &mut ClaudeSession,
        state: &mut Turn<'_>,
        sid: &str,
    ) -> Outcome<()> {
        let mut transcript = control::Transcript::default();
        let mut pending = false;
        let mut terminal = None;
        let mut dispatched = false;
        loop {
            let events = tokio::select! {
                biased;
                _ = self.job.steering.notified(), if state.thread_id.is_some() => {
                    if let Some(claimed) = self.job.steering.claim()? {
                        let content = coop_provider_claude::build_user_content(
                            &claimed.prompt,
                            &claimed.resolved_attachments,
                        )
                        .unwrap_or_else(|_| json!(claimed.prompt));
                        let ok = session.send_steer(content, None).await.is_ok();
                        self.job.steering.ack(claimed.effect_id, ok)?;
                        state.evaluate_budget(None)?;
                    }
                    continue;
                }
                res = session.next_events() => res
                    .map_err(|err| control::execution_error("Claude stream error",err))?
                    .ok_or("Claude exited before task settlement")?,
            };
            // next_events drives initialize and the optional MCP handshake. The last
            // control response is returned immediately after the user frame is written.
            if !dispatched && session.prompt_dispatched() {
                state.mark_prompt_dispatched();
                dispatched = true;
            }
            let mut update = false;
            let mut changed = Vec::new();
            for event in events {
                if matches!(
                    &event,
                    Event::MessageUpdated { .. }
                        | Event::ProviderSessionUpdated { .. }
                        | Event::TurnItemUpdated { .. }
                ) {
                    // Claude native children have their own transcript, tool ids and budget.
                    let extra = event.extra();
                    let root = extra.get("parent_tool_use_id").is_none_or(Value::is_null);
                    if !dispatched || (root && terminal.is_some()) {
                        continue;
                    }
                    if !matches!(&event, Event::TurnItemUpdated { turn_item, .. }
                        if turn_item["type"] == "tool_result")
                    {
                        self.meter.assistant(state, extra).await?;
                    } else if !root {
                        state.compaction.ledger.has_subagents = true;
                    }
                    if !root
                        && !matches!(&event,Event::TurnItemUpdated{ turn_item,..} if matches!(turn_item["type"].as_str(),Some("tool_use"|"tool_input"|"tool_result")))
                    {
                        continue;
                    }
                }
                match event {
                    Event::ProviderSessionUpdated {
                        provider_session, ..
                    } if provider_session["type"] == "api_retry" => {
                        state.retry_started();
                    }
                    Event::ProviderSessionUpdated {
                        provider_session, ..
                    } if matches!(
                        provider_session["type"].as_str(),
                        Some("message_start" | "message_stop")
                    ) =>
                    {
                        if provider_session["type"] == "message_start" {
                            state.retry_finished();
                        }
                        transcript.finish(state).await?;
                    }
                    Event::TurnItemUpdated {
                        turn_item: item, ..
                    } if item["type"] == "compaction_started" && state.thread_id.is_some() => {
                        state.compact_update("claudeAgent", &item, false).await?;
                    }
                    Event::TurnItemUpdated {
                        turn_item: item, ..
                    } if item["type"] == "compaction_summary" && state.compaction.completed => {
                        let text = item["text"].as_str().unwrap_or_default();
                        if !text.trim().is_empty() && state.compaction.summary != text {
                            state.compaction.summary = text.to_owned();
                            state
                                .persist_compaction("claudeAgent", true, "summary")
                                .await?;
                        }
                    }
                    Event::TurnItemUpdated {
                        turn_item: item, ..
                    } if item["type"] == "compaction" => {
                        state
                            .compact_update("claudeAgent", &item["metadata"], true)
                            .await?;
                    }
                    Event::ProviderThreadUpdated {
                        provider_thread: raw,
                        ..
                    } => {
                        let native = raw["session_id"].as_str().ok_or("missing Claude session")?;
                        if self
                            .job
                            .resume
                            .as_ref()
                            .is_some_and(|expected| expected != native)
                            || !self.provider.is_null()
                        {
                            return Err("unexpected Claude session".into());
                        }
                        state.thread_id = Some(native.into());
                        state.turn_id = self.job.attempt["id"].as_str().map(str::to_owned);
                        state
                            .publish("running", None)
                            .await
                            .map_err(|_| "cannot publish Claude start")?;
                        self.provider = json!({"id":self.job.run["providerThreadId"],"appThreadId":self.job.thread,"driver":DRIVER_KIND,
                          "providerInstanceId":self.job.run["providerInstanceId"],"providerSessionId":sid,"status":"active","ownerNodeId":null,
                          "nativeThreadRef":{"driver":DRIVER_KIND,"nativeId":native,"strength":"strong"},
                          "firstRunOrdinal":self.job.run["ordinal"],"lastRunOrdinal":self.job.run["ordinal"],
                          "nativeConversationHeadRef":null,"contextUsage":null,"nativeMetadata":null,"handoffIds":[],
                          "goal":null,"forkedFrom":null,"pendingBackgroundTasks":[]});
                        update = true;
                    }
                    Event::MessageUpdated { message, extra, .. } => {
                        transcript
                            .message(
                                state,
                                &message,
                                extra.get("streaming").and_then(Value::as_bool) == Some(true),
                            )
                            .await?;
                    }
                    Event::TurnItemUpdated {
                        turn_item: item,
                        extra,
                        ..
                    } if state.thread_id.is_some() => {
                        transcript.activity(state, &item, &extra).await?;
                    }
                    Event::SubagentUpdated { subagent, .. } => {
                        if matches!(
                            subagent["task_type"].as_str(),
                            Some("local_agent" | "local_workflow")
                        ) {
                            state.compaction.ledger.has_subagents = true;
                        }
                        if let Some(task) = self.workflow(&subagent)? {
                            state.mark_meaningful_progress();
                            changed.push(task);
                        }
                    }
                    Event::BackgroundWorkUpdated {
                        pending: open,
                        extra,
                        ..
                    } => {
                        self.job.watchdog.touch_activity();
                        pending = open;
                        self.provider["pendingBackgroundTasks"] = extra
                            .get("pendingBackgroundTasks")
                            .cloned()
                            .unwrap_or_else(|| json!([]));
                        update = true;
                    }
                    Event::RuntimeRequestUpdated {
                        runtime_request, ..
                    } => {
                        let id = runtime_request["requestId"]
                            .as_str()
                            .ok_or("missing Claude request")?;
                        let key = format!("claude:{id}");
                        state.approval_started(&key);
                        let response =
                            control::respond(self.job, state, session, &runtime_request).await;
                        state.approval_finished(&key);
                        response?;
                    }
                    Event::TurnTerminalCompleted {
                        status,
                        provider_thread_id,
                        provider_turn_id,
                        extra,
                        ..
                    } => {
                        if state.thread_id.as_deref() != Some(provider_thread_id.as_ref()) {
                            return Err("unrelated Claude result".into());
                        }
                        state.turn_id = Some(provider_turn_id.to_string());
                        if extra.get("hasResultText") == Some(&Value::Bool(true)) {
                            state.observe_output();
                        }
                        transcript.finish(state).await?;
                        self.meter.result(self.job, state, &extra).await?;
                        terminal = Some(if status == TurnTerminalSuccessStatus::Completed {
                            Ok(())
                        } else {
                            Err(ProviderExecError::Interrupted)
                        });
                    }
                    Event::TurnTerminalFailed {
                        failure,
                        extra,
                        provider_thread_id,
                        ..
                    } => {
                        if state
                            .thread_id
                            .as_deref()
                            .is_some_and(|id| id != provider_thread_id.as_ref())
                        {
                            return Err("unrelated Claude result".into());
                        }
                        transcript.finish(state).await?;
                        self.meter.result(self.job, state, &extra).await?;
                        state.failure = Some(failure.clone());
                        let msg = if failure.message.trim().is_empty() {
                            "Claude turn failed".to_owned()
                        } else {
                            failure.message
                        };
                        terminal = Some(Err(ProviderExecError::failed(msg)));
                    }
                    _ => {}
                }
            }
            if update || !changed.is_empty() {
                self.publish(changed).await?;
            }
            if !pending && let Some(outcome) = terminal.take() {
                return outcome;
            }
        }
    }
}
