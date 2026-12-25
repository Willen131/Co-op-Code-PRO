//! Stream-json Claude sessions retain their native control binding until background work settles.
use super::{Handler, Job, events::Turn, tools::TurnTools};
use crate::{CommitCommandInput, EffectExecutionContext, EventSink};
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_provider_claude::{ClaudeSession, DRIVER_KIND};
use coop_provider_core::{
    ProviderAdapterEvent as Event, ProviderTurnRequest, TurnTerminalSuccessStatus,
};
use coop_sqlite::SqliteError;
use serde_json::{Map, Value, json};
use std::{collections::HashMap, time::Duration};
use tokio::time::timeout;

#[cfg(test)]
mod tests;

type Outcome<T> = Result<T, &'static str>;

pub(super) fn options(value: &Value) -> Outcome<Map<String, Value>> {
    let mut options = Map::new();
    if value.is_null() {
        return Ok(options);
    }
    for item in value.as_array().ok_or("invalid Claude options")? {
        let key = item["id"].as_str().ok_or("missing Claude option")?;
        let v = &item["value"];
        match key {
            "effort"
                if matches!(
                    v.as_str(),
                    Some("low" | "medium" | "high" | "xhigh" | "max")
                ) => {}
            "thinking" | "alwaysThinkingEnabled" | "fastMode" | "ultracode" if v.is_boolean() => {}
            _ => return Err("unsupported Claude option"),
        }
        if options.insert(key.into(), v.clone()).is_some() {
            return Err("duplicate Claude option");
        }
    }
    Ok(options)
}

pub(crate) fn project(
    db: &rusqlite::Connection,
    ev: &OrchestrationDomainEvent,
) -> Result<(), SqliteError> {
    let p = &ev.payload;
    let tid = &ev.base.thread_id;
    let reject = || SqliteError::WriteRejected {
        reason: "Claude session owner changed".into(),
    };
    if p["appThreadId"] != *tid
        || p["driver"] != DRIVER_KIND
        || !p["providerInstanceId"].is_string() || p["providerInstanceId"].as_str()!=ev.base.provider_instance_id.as_deref()
    {
        return Err(reject());
    }
    let id = p["id"].as_str().ok_or_else(reject)?;
    let session = p["providerSessionId"].as_str().ok_or_else(reject)?;
    let changed=db.execute(
        "INSERT INTO orchestration_v2_projection_provider_threads
          (provider_thread_id,thread_id,provider,provider_session_id,status,first_run_ordinal,last_run_ordinal,
          updated_at,payload_json,driver,provider_instance_id)
         VALUES (?1,?2,?9,?3,?4,?5,?6,?7,?8,'claudeAgent',?9)
         ON CONFLICT(provider_thread_id) DO UPDATE SET driver=excluded.driver,status=excluded.status,provider_session_id=excluded.provider_session_id,
           last_run_ordinal=excluded.last_run_ordinal,updated_at=excluded.updated_at,payload_json=excluded.payload_json
         WHERE thread_id=excluded.thread_id AND provider_instance_id=excluded.provider_instance_id
           AND (provider_session_id IS NULL OR provider_session_id=excluded.provider_session_id
             OR (status IN ('idle','stopped','error') AND last_run_ordinal<excluded.last_run_ordinal
                 AND (json_extract(payload_json,'$.nativeThreadRef.nativeId') IS NULL
                      OR json_extract(payload_json,'$.nativeThreadRef.nativeId')=json_extract(excluded.payload_json,'$.nativeThreadRef.nativeId'))))",
         (id,tid,session,p["status"].as_str(),p["firstRunOrdinal"].as_i64(),p["lastRunOrdinal"].as_i64(),&ev.base.occurred_at,p.to_string(),p["providerInstanceId"].as_str()))?;
    if changed != 1 {
        return Err(reject());
    }
    if db.execute(
        "UPDATE orchestration_v2_projection_threads SET active_provider_thread_id=?2,
          payload_json=json_set(payload_json,'$.activeProviderThreadId',?2)
         WHERE thread_id=?1 AND deleted_at IS NULL AND coalesce(provider_instance_id,default_provider)=?4
           AND EXISTS (SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND provider_thread_id=?2 AND run_id=?3)",
         (tid,id,ev.base.run_id.as_deref(),p["providerInstanceId"].as_str()))?!=1 {return Err(reject());}
    Ok(())
}

pub(super) fn request(job: &Job, tools: Option<&TurnTools>) -> Outcome<ProviderTurnRequest> {
    let selection = job.effective_selection();
    let mut options = options(&selection["options"])?;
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
        prompt: job.text.clone(),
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

pub(super) async fn execute(
    handler: &Handler,
    job: &Job,
    ctx: &EffectExecutionContext,
    state: &mut Turn<'_>,
) -> Outcome<()> {
    if *job.cancel.borrow() || ctx.is_cancelled() {
        return Err("interrupted");
    }
    let instance = job
        .effective_selection()["instanceId"]
        .as_str()
        .or_else(|| job.run["providerInstanceId"].as_str())
        .ok_or("missing Claude instance")?;
    let configured = handler.programs.read().get(instance).cloned();
    let program = configured
        .as_ref()
        .map(|p| p.path.clone())
        .or_else(|| handler.claude.clone())
        .ok_or("missing Claude executable")?;
    let program_str = program.to_str().ok_or("missing Claude executable")?;
    let tools = TurnTools::open(job).await?;
    let req = request(job, tools.as_ref())?;
    let env_slice = configured
        .as_ref()
        .map_or(&[][..], |p| p.environment.as_slice());
    let mut session = ClaudeSession::spawn_with_env(program_str, &req, env_slice)
        .await
        .map_err(|_| "Claude startup failed")?;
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
    };
    let outcome = tokio::select! {
        biased;
        _=user.wait_for(|v|*v)=>Err("interrupted"),
        _=worker.wait_for(|v|*v)=>Err("interrupted"),
        result=super::compaction::bounded(job,live.run(&mut session,state,&sid))=>result
    };
    drop(binding);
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
            task["status"] = json!(if outcome == Err("interrupted") {
                "cancelled"
            } else {
                "failed"
            });
            task["updatedAt"] = json!(now);
            task["completedAt"] = json!(now);
            closed.push(task.clone());
        }
        live.publish(closed).await?;
    }
    outcome
}

struct Live<'a> {
    sink: &'a EventSink,
    job: &'a Job,
    ctx: &'a EffectExecutionContext,
    provider: Value,
    tasks: HashMap<String, Value>,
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
            .map_err(|_| "Claude timestamp unavailable")
    }

    async fn publish(&mut self, changed: Vec<Value>) -> Outcome<()> {
        self.ctx.heartbeat().map_err(|_| "Claude lease lost")?;
        let now = self.now()?;
        if self.provider["id"].is_null() {
            return Err("Claude task before initialization");
        }
        if self.provider["createdAt"].is_null() {
            let earlier: Option<String> = self
                .sink
                .kernel()
                .read(|db| {
                    Ok(db.query_row(
                "SELECT (SELECT payload_json FROM orchestration_v2_projection_provider_threads
                   WHERE thread_id=?1 AND provider_thread_id=?2 AND driver='claudeAgent')",
                (&self.job.thread,self.provider["id"].as_str()),|r|r.get(0))?)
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
            }
            if self.provider["createdAt"].is_null() {
                self.provider["createdAt"] = json!(now);
            }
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
                    provider_instance_id: self.job.run["providerInstanceId"].as_str().map(str::to_owned),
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
        let mut pending = false;
        let mut terminal = None;
        let mut bytes = 0usize;
        let mut last_flush: Option<std::time::Instant> = None;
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
                        let _ = self.job.steering.ack(claimed.effect_id, ok);
                    }
                    continue;
                }
                res = session.next_events() => res
                    .map_err(|_| "Claude stream error")?
                    .ok_or("Claude exited before task settlement")?,
            };
            let mut update = false;
            let mut changed = Vec::new();
            for event in events {
                match event {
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
                            state.persist_compaction("claudeAgent", true, "summary").await?;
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
                            return Err("unexpected Claude session");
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
                    Event::MessageUpdated { message, extra, .. }
                        if extra.get("parent_tool_use_id").is_none_or(Value::is_null) =>
                    {
                        let id = message["id"].as_str().ok_or("missing Claude message id")?;
                        let text = message["text"]
                            .as_str()
                            .ok_or("missing Claude message text")?;
                        bytes = bytes.saturating_add(text.len());
                        if bytes > 16 * 1024 * 1024 {
                            return Err("Claude output limit exceeded");
                        }
                        let idx = if let Some((last, body)) = state.messages.last_mut()
                            && last == id
                        {
                            body.push_str(text);
                            state.messages.len() - 1
                        } else {
                            state.messages.push((id.into(), text.into()));
                            state.messages.len() - 1
                        };
                        if last_flush.is_none_or(|t| t.elapsed() >= Duration::from_millis(80)) {
                            let _ = state.partial(idx).await;
                            last_flush = Some(std::time::Instant::now());
                        }
                    }
                    Event::TurnItemUpdated {
                        turn_item: item, ..
                    } if !matches!(
                        item["type"].as_str(),
                        Some("compaction" | "compaction_started" | "compaction_summary")
                    ) && state.thread_id.is_some() =>
                    {
                        let is_reason = item["type"] == "thinking" || item["type"] == "reasoning";
                        let act = if is_reason {
                            json!({"type":"reasoning","status":"running","streaming":true,"text":item["text"]})
                        } else {
                            json!({"type":"dynamic_tool","status":item["status"].as_str().unwrap_or("running"),"toolName":item["name"].as_str().or_else(|| item["toolName"].as_str()),"input":item.get("input"),"output":item.get("output")})
                        };
                        let _ = state.activity(if is_reason { 0 } else { 1 }, act).await;
                    }
                    Event::SubagentUpdated { subagent, .. } => {
                        if let Some(task) = self.workflow(&subagent)? {
                            changed.push(task);
                        }
                    }
                    Event::BackgroundWorkUpdated {
                        pending: open,
                        extra,
                        ..
                    } => {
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
                        let allow = if self.job.access.read_only {
                            false
                        } else if self.job.access.mode == coop_primitives::RuntimeMode::FullAccess {
                            true
                        } else {
                            let tool = runtime_request["toolName"]
                                .as_str()
                                .or_else(|| runtime_request["tool_name"].as_str())
                                .unwrap_or("tool");
                            let prompt = format!("Claude tool approval: {tool}");
                            super::native::permission::ask(self.job, state, DRIVER_KIND, &prompt)
                                .await?
                        };
                        session
                            .approve(id, allow)
                            .await
                            .map_err(|_| "Claude control request failed")?;
                    }
                    Event::TurnTerminalCompleted {
                        status,
                        provider_thread_id,
                        provider_turn_id,
                        extra,
                        ..
                    } => {
                        if state.thread_id.as_deref() != Some(provider_thread_id.as_ref()) {
                            return Err("unrelated Claude result");
                        }
                        state.turn_id = Some(provider_turn_id.to_string());
                        if self.job.requested_compaction()
                            && state.compaction.completed
                            && let Some(usage) = extra.get("usage")
                            && let (Some(input), Some(output)) = (
                                usage["input_tokens"].as_u64(),
                                usage["output_tokens"].as_u64(),
                            )
                        {
                            let input = input
                                .saturating_add(
                                    usage["cache_read_input_tokens"].as_u64().unwrap_or(0),
                                )
                                .saturating_add(
                                    usage["cache_creation_input_tokens"].as_u64().unwrap_or(0),
                                );
                            state.compaction.other_usage =
                                Some(json!({"inputTokens":input,"outputTokens":output}));
                        }
                        terminal = Some(if status == TurnTerminalSuccessStatus::Completed {
                            Ok(())
                        } else {
                            Err("interrupted")
                        });
                    }
                    Event::TurnTerminalFailed { .. } => terminal = Some(Err("Claude turn failed")),
                    _ => {}
                }
            }
            if update || !changed.is_empty() {
                self.publish(changed).await?;
            }
            if let Some(outcome) = terminal
                && !pending
            {
                return outcome;
            }
        }
    }
}
