//! Commit provider run transitions and completed messages to the event sink.
use super::{Job, error};
use crate::{CommitCommandInput, EffectExecutionContext, EventSink, RuntimeError};
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use serde_json::{Value, json};

pub(super) struct Turn<'a> {
    pub(super) sink: &'a EventSink,
    ctx: &'a EffectExecutionContext,
    job: &'a Job,
    nonce: String,
    revision: u64,
    message_positions: std::collections::BTreeMap<usize, i64>,
    activities: std::collections::BTreeMap<usize, Value>,
    started: Option<String>,
    pub thread_id: Option<String>,
    pub turn_id: Option<String>,
    pub failure_kind: Option<(&'static str, &'static str)>,
    pub pending_approval: Option<(Value, Value)>,
    pub messages: Vec<(String, String)>,
    pub compaction: super::compaction::Progress,
}
impl<'a> Turn<'a> {
    pub fn new(sink: &'a EventSink, ctx: &'a EffectExecutionContext, job: &'a Job) -> Self {
        Self {
            sink,
            ctx,
            job,
            revision: 0,
            message_positions: Default::default(),
            activities: Default::default(),
            nonce: format!(
                "{}:{:032x}",
                job.run["providerInstanceId"].as_str().unwrap_or("provider"),
                rand::random::<u128>()
            ),
            started: None,
            thread_id: None,
            turn_id: None,
            failure_kind: None,
            pending_approval: None,
            messages: vec![],
            compaction: Default::default(),
        }
    }
    pub(super) fn has_started(&self) -> bool {
        self.started.is_some()
    }
    pub(super) fn local_turn_id(&self) -> Option<String> {
        self.turn_id
            .as_ref()
            .map(|_| format!("provider-turn:{}", self.nonce))
    }

    pub async fn compact_update(
        &mut self,
        driver: &'static str,
        data: &Value,
        done: bool,
    ) -> Result<(), &'static str> {
        if self.compaction.completed && self.compaction.matches_id(data) {
            if done {
                self.compaction.update_summary(data);
            }
            return Ok(());
        }
        if self.job.requested_compaction() && self.compaction.completed {
            return Ok(());
        }
        let active = self.compaction.active;
        if !self.compaction.begin(driver, data)? || (active && !done) {
            return Ok(());
        }
        if done {
            self.compaction.finish(driver, data);
        }
        self.persist_compaction(driver, done, if done { "true" } else { "false" }).await
    }

    pub(super) async fn persist_compaction(
        &mut self, driver: &'static str, done: bool, phase: &str,
    ) -> Result<(), &'static str> {
        let job = self.job;
        if job.requested_compaction() {
            return Ok(());
        }
        job.compaction_deadline.send_replace(
            (!done).then(|| tokio::time::Instant::now() + std::time::Duration::from_secs(300)),
        );
        let (now,ordinal):(String,i64)=self.sink.kernel().read(|db|Ok(db.query_row(
            "SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now'),coalesce(max(ordinal)+1,?3) FROM orchestration_v2_projection_turn_items WHERE thread_id=?1 AND run_id=?2",
            (&job.thread,job.run["id"].as_str(),job.ordinal),|r|Ok((r.get(0)?,r.get(1)?)))?)).map_err(|_|"Cannot read compaction position")?;
        let position = *self.compaction.position.get_or_insert(ordinal);
        let mut item = self.compaction.item(
            job,
            &self.nonce,
            self.local_turn_id(),
            self.started.as_deref(),
            &now,
            position,
        );
        if !done {
            item["status"] = json!("running");
            item["completedAt"] = Value::Null;
        }
        let command_id = format!("{}:compact:{}:{phase}", self.nonce, self.compaction.index);
        self.persist_item(driver,command_id,now,item).await
    }

    fn item_position(&self, existing: Option<i64>) -> Result<(String, i64), RuntimeError> {
        self.sink.kernel().read(|db| Ok(db.query_row(
            "SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now'), coalesce(?1,
             (SELECT max(ordinal)+1 FROM orchestration_v2_projection_turn_items WHERE thread_id=?2 AND run_id=?3), ?4)",
            (existing, &self.job.thread, self.job.run["id"].as_str(), self.job.ordinal),
            |row| Ok((row.get(0)?,row.get(1)?)))?)).map_err(error)
    }

    pub(super) async fn activity(&mut self, index:usize, mut item:Value)->Result<(), &'static str>{
        let job=self.job;
        let (now,ordinal)=self.item_position(self.activities.get(&index).and_then(|v|v["ordinal"].as_i64())).map_err(|_|"Cannot read activity position")?;
        let id=format!("{}:activity:{index}",self.nonce);
        let done=item["status"]!="running";
        let fields=json!({"id":id,"threadId":job.thread,"runId":job.run["id"],"nodeId":job.node["id"],"providerThreadId":job.run["providerThreadId"],"providerTurnId":self.local_turn_id(),"nativeItemRef":null,"parentItemId":null,"ordinal":ordinal,"title":null,"startedAt":self.started,"completedAt":done.then_some(&now),"updatedAt":now});
        if let Value::Object(fields)=fields {item.as_object_mut().ok_or("invalid activity")?.extend(fields);}
        self.revision += 1;
        let driver = self.job.driver.clone();
        self.persist_item(&driver, format!("{id}:{}", self.revision), now, item.clone()).await?;
        if done { self.activities.remove(&index); } else { self.activities.insert(index, item); }
        Ok(())
    }

    async fn persist_item(&self,driver:&str,command_id:String,now:String,item:Value)->Result<(), &'static str>{
        let job=self.job;
        let event = OrchestrationDomainEvent {
            base: EventBase {
                id: format!("evt:{command_id}:0"),
                thread_id: job.thread.clone(),
                run_id: job.run["id"].as_str().map(str::to_owned),
                node_id: job.node["id"].as_str().map(str::to_owned),
                driver: Some(driver.into()),
                provider_instance_id: job.run["providerInstanceId"].as_str().map(str::to_owned),
                raw_event_id: None,
                occurred_at: now.clone(),
            },
            event_type: "turn-item.updated".into(),
            payload: item,
        };
        self.sink
            .commit_command(CommitCommandInput {
                command_id,
                command_type: "provider.event".into(),
                aggregate_kind: "thread".into(),
                aggregate_id: job.thread.clone(),
                occurred_at: now,
                actor_kind: "provider".into(),
                events: vec![event],
                effects: vec![],
                cancel_outbox: None,
                barrier_threads: vec![],
            })
            .await
            .map_err(|_| "Cannot persist turn item")?;
        Ok(())
    }

    pub async fn partial(&mut self, index: usize) -> Result<(), RuntimeError> {
        let job = self.job;
        let text = &self.messages[index].1;
        self.revision += 1;
        let command_id = format!("{}:delta:{index}:{}", self.nonce, self.revision);
        let (now, ordinal) = self.item_position(self.message_positions.get(&index).copied())?;
        self.message_positions.insert(index, ordinal);
        let id = format!("{}:message:{index}", self.nonce);
        let provider = job.run["providerInstanceId"].as_str().map(str::to_owned);
        let event = OrchestrationDomainEvent {
            base: EventBase {
                id: format!("evt:{command_id}:0"),
                thread_id: job.thread.clone(),
                run_id: job.run["id"].as_str().map(str::to_owned),
                node_id: job.node["id"].as_str().map(str::to_owned),
                driver: Some(job.driver.clone()),
                provider_instance_id: provider,
                raw_event_id: None,
                occurred_at: now.clone(),
            },
            event_type: "message.updated".into(),
            payload: json!({"id":id,"threadId":job.thread,"runId":job.run["id"],"nodeId":job.node["id"],
                "role":"assistant","text":text,"createdBy":"agent","creationSource":"provider",
                "attachments":[],"streaming":true,"createdAt":self.started,"updatedAt":now}),
        };
        let mut item = event.clone();
        item.base.id = format!("evt:{command_id}:1");
        item.event_type = "turn-item.updated".into();
        item.payload = json!({"id":format!("assistant:{id}"),"type":"assistant_message","messageId":id,
            "threadId":job.thread,"runId":job.run["id"],"nodeId":job.node["id"],"providerThreadId":job.run["providerThreadId"],
            "providerTurnId":self.local_turn_id(),"nativeItemRef":null,"nativeItemId":self.messages[index].0,"parentItemId":null,
            "ordinal":ordinal,"status":"running","title":null,
            "startedAt":self.started,"completedAt":null,"updatedAt":now,"text":text,"attachments":[],"streaming":true});
        self.sink
            .commit_command(CommitCommandInput {
                command_id,
                command_type: "provider.event".into(),
                aggregate_kind: "thread".into(),
                aggregate_id: job.thread.clone(),
                occurred_at: now,
                actor_kind: "provider".into(),
                events: vec![event, item],
                effects: vec![],
                cancel_outbox: None,
                barrier_threads: vec![],
            })
            .await?;
        Ok(())
    }

    pub async fn publish(
        &mut self,
        status: &str,
        reason: Option<&str>,
    ) -> Result<(), RuntimeError> {
        self.ctx.heartbeat()?;
        let job = self.job;
        let terminal = status != "running";
        let (now, ordinal): (String, i64) = self
            .sink
            .kernel()
            .read(|db| {
                // Tools can commit turn items after admission and before the final reply.
                Ok(db.query_row(
                    "SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now'),
                     CASE WHEN ?1 THEN (SELECT max(ordinal) FROM orchestration_v2_projection_turn_items
                         WHERE thread_id=?2 AND run_id=?3) END",
                    (terminal, &job.thread, job.run["id"].as_str()),
                    |r| Ok((r.get(0)?, r.get::<_, Option<i64>>(1)?
                        .map_or(job.ordinal, |n| job.ordinal.max(n.saturating_add(1))))),
                )?)
            })
            .map_err(error)?;
        if !terminal {
            self.started = Some(now.clone());
        }
        let finished = terminal.then_some(&now);
        let failure = reason.filter(|_| status == "failed").map(|message| {
            let class = self.failure_kind.map_or("provider_error", |(class, _)| class);
            json!({"class":class,"message":message,"code":self.failure_kind.map(|(_,code)|code),"retryable":true})
        });
        let command_id = format!("{}:{status}", self.nonce);
        let mut events = vec![];
        let mut emit = |kind: &str, payload: Value| {
            events.push(OrchestrationDomainEvent {
                base: EventBase {
                    id: format!("evt:{command_id}:{}", events.len()),
                    thread_id: job.thread.clone(),
                    run_id: job.run["id"].as_str().map(str::to_owned),
                    node_id: job.node["id"].as_str().map(str::to_owned),
                    driver: Some(job.driver.clone()),
                    provider_instance_id: job.run["providerInstanceId"].as_str().map(str::to_owned),
                    raw_event_id: None,
                    occurred_at: now.clone(),
                },
                event_type: kind.into(),
                payload,
            });
        };
        for (kind, mut p) in [
            ("run.updated", job.run.clone()),
            ("run-attempt.updated", job.attempt.clone()),
            ("node.updated", job.node.clone()),
        ] {
            p["status"] = json!(status);
            p["startedAt"] = json!(self.started);
            p["completedAt"] = json!(finished);
            if kind != "run.updated" {
                p["providerTurnId"] = json!(self.local_turn_id());
            }
            if kind == "run-attempt.updated" && self.thread_id.is_some() {
                p["nativeThreadId"] = json!(self.thread_id);
                p["nativeWorkspaceRoot"] = json!(job.cwd);
            }
            if kind == "run.updated"
                && let Some(why) = reason
            {
                p["error"] = json!(why);
                if let Some(details) = &failure {
                    p["failure"] = details.clone();
                }
            }
            emit(kind, p);
        }
        if let Some(id) = self.local_turn_id() {
            let native = self.turn_id.as_deref().filter(|s| !s.is_empty()).map(|tid| {
                json!({"driver":&job.driver,"nativeId":tid,"strength":"strong"})
            });
            let mut turn = json!({"id":id,"providerThreadId":job.run["providerThreadId"],
                "nodeId":job.node["id"],"runAttemptId":job.attempt["id"],"nativeTurnRef":native,
                "ordinal":job.run["ordinal"].as_u64().unwrap_or(1).max(1),"status":status,
                "startedAt":self.started,"completedAt":finished,"model":job.run["modelSelection"]["model"]});
            if let Some(used) = self.compaction.used.or(self.compaction.estimate) {
                turn["tokenUsage"] = json!({"usedTokens":used,"updatedAt":now});
                if self.compaction.used.is_none() {
                    turn["tokenUsage"]["estimated"] = json!(true);
                }
                if let Some(limit) = self.compaction.limit {
                    turn["tokenUsage"]["maxTokens"] = json!(limit);
                }
            }
            if let Some(other) = &self.compaction.other_usage {
                turn["turnTokenUsage"] = json!({"usageScope":"main_agent","usageStatus":"unavailable","hasSubagents":false,"otherUsage":other});
            }
            emit("provider-turn.updated", turn);
        }
        if terminal {
            for activity in self.activities.values() {
                let mut item = activity.clone();
                item["status"] = json!(status);
                item["updatedAt"] = json!(now);
                item["completedAt"] = json!(now);
                if item["type"] == "reasoning" { item["streaming"] = json!(false); }
                emit("turn-item.updated", item);
            }
            let pre_start_failure = status == "failed" && self.started.is_none();
            if self.thread_id.is_some() || pre_start_failure || self.compaction.completed || self.compaction.used.is_some() {
                let raw:Option<String>=self.sink.kernel().read(|db|Ok(db.query_row(
                    "SELECT (SELECT payload_json FROM orchestration_v2_projection_provider_threads WHERE thread_id=?1 AND provider_thread_id=?2)",
                    (&job.thread,job.run["providerThreadId"].as_str()),|r|r.get(0))?)).map_err(error)?;
                if let Some(raw) = raw {
                    let mut p: Value = serde_json::from_str(&raw).map_err(error)?;
                    p["driver"]=json!(job.driver);
                    if self.compaction.before.is_none() && p["contextUsage"]["estimated"] != true {
                        self.compaction.before = p["contextUsage"]["usedTokens"].as_u64();
                    }
                    if self.compaction.completed || self.compaction.used.is_some() {
                        p["contextUsage"] = self.compaction.usage(&p["contextUsage"]);
                    }
                    if pre_start_failure {
                        p["nativeThreadRef"] = Value::Null;
                        p["status"] = json!("error");
                    } else {
                        if (status == "completed" || self.started.is_some())
                            && let Some(native) = self.thread_id.as_deref().filter(|s| !s.is_empty())
                        {
                            p["nativeThreadRef"] = json!({"driver":p["driver"],"nativeId":native,"strength":"strong"});
                        }
                        p["status"] = json!("idle");
                    }
                    p["updatedAt"] = json!(now);
                    p["lastRunOrdinal"] = job.run["ordinal"].clone();
                    emit("provider-thread.updated", p);
                }
            }
            if let Some((mut request, mut item)) = self.pending_approval.take() {
                let pending:bool=self.sink.kernel().read(|db| Ok(db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runtime_requests WHERE thread_id=?1 AND runtime_request_id=?2 AND status='pending')",
                    (&job.thread,request["id"].as_str()),|row|row.get(0))?)).map_err(error)?;
                if pending {
                    request["status"] = json!("expired");
                    request["resolvedAt"] = json!(now);
                    item["status"] = json!("cancelled");
                    item["updatedAt"] = json!(now);
                    item["completedAt"] = json!(now);
                    emit("runtime-request.updated", request);
                    emit("turn-item.updated", item);
                }
            }
            for (i, (native, text)) in self.messages.iter().enumerate() {
                // Codex final answers follow intervening plans and compactions.
                let position = self
                    .message_positions
                    .get(&i)
                    .copied()
                    .filter(|_| job.driver != "codex")
                    .unwrap_or_else(|| ordinal.saturating_add(i as i64));
                let id = format!("{}:message:{i}", self.nonce);
                emit(
                    "message.updated",
                    json!({"id":id,"threadId":job.thread,"runId":job.run["id"],"nodeId":job.node["id"],
                    "role":"assistant","createdBy":"agent","creationSource":"provider","text":text,"attachments":[],"streaming":false,"createdAt":self.started.as_ref().unwrap_or(&now),"updatedAt":now}),
                );
                emit(
                    "turn-item.updated",
                    json!({"id":format!("assistant:{id}"),"type":"assistant_message","messageId":id,
                    "threadId":job.thread,"runId":job.run["id"],"nodeId":job.node["id"],"providerThreadId":job.run["providerThreadId"],
                    "providerTurnId":self.local_turn_id(),"nativeItemRef":null,"nativeItemId":native,"parentItemId":null,
                    "ordinal":position,"status":"completed","title":null,
                    "startedAt":self.started,"completedAt":now,"updatedAt":now,"text":text,"attachments":[],"streaming":false}),
                );
            }
        }
        if job.requested_compaction() || self.compaction.completed || self.compaction.active {
            let position = if job.requested_compaction() {
                job.ordinal
            } else {
                self.compaction
                    .position
                    .unwrap_or_else(|| ordinal.saturating_add(self.messages.len() as i64))
            };
            let mut item = self.compaction.item(
                job,
                &self.nonce,
                self.local_turn_id(),
                self.started.as_deref(),
                &now,
                position,
            );
            if !self.compaction.completed || job.requested_compaction() {
                item["status"] = json!(status);
                item["completedAt"] = json!(finished);
            }
            emit("turn-item.updated", item);
        }
        if let Some(failure) = failure {
            let title = if self.started.is_none() {
                "Turn failed to start"
            } else {
                "Turn failed"
            };
            emit("turn-item.updated", json!({
                "id":format!("{}:error",self.nonce),"type":"error","threadId":job.thread,
                "runId":job.run["id"],"nodeId":job.node["id"],"providerThreadId":job.run["providerThreadId"],
                "providerTurnId":self.local_turn_id(),"nativeItemRef":null,"parentItemId":null,
                "ordinal":ordinal.saturating_add(self.messages.len() as i64).saturating_add(1),
                "status":"failed","title":title,"startedAt":self.started,"completedAt":now,"updatedAt":now,
                "failure":failure
            }));
        }
        let mut barrier_threads = Vec::new();
        if terminal && let Some(id) = job.run["delegatedTaskId"].as_str() {
            let parent: Option<String> = self
                .sink
                .kernel()
                .read(|db| {
                    Ok(db.query_row(
                        "SELECT (SELECT thread_id FROM orchestration_v2_projection_subagents
                 WHERE child_thread_id=?1 AND subagent_id=?2 AND origin='app_owned')",
                        (&job.thread, id),
                        |r| r.get(0),
                    )?)
                })
                .map_err(error)?;
            barrier_threads.extend(parent);
        }
        self.sink
            .commit_command(CommitCommandInput {
                command_id,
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
            .await?;
        Ok(())
    }
}
