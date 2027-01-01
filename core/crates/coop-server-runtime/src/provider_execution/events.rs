//! Commit provider run transitions and completed messages to the event sink.
use super::{
    Job, error,
    exec_error::{ExecResult, sanitize_failure_message},
};
use crate::{CommitCommandInput, EffectExecutionContext, EventSink, RuntimeError};
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

mod activities;
mod messages;
mod plans;
mod terminal;
mod timing;
mod tools;
mod usage;

pub(crate) use plans::PlanStep;
pub(crate) use tools::{ToolKind, ToolSpec, ToolStatus};

const FLUSH_INTERVAL: Duration = Duration::from_millis(80);
pub(super) const CANCEL_GRACE: Duration = Duration::from_millis(400);

pub(super) struct Turn<'a> {
    pub(super) sink: &'a EventSink,
    ctx: &'a EffectExecutionContext,
    job: &'a Job,
    nonce: String,
    revision: u64,
    message_positions: std::collections::BTreeMap<usize, i64>,
    active_message: Option<usize>,
    published_message_bytes: usize,
    completed_messages: std::collections::HashSet<usize>,
    slots: activities::Activities,
    plans: plans::Plans,
    started: Option<String>,
    timing: timing::Timing,
    meaningful_progress: bool,
    tools: terminal::ToolOutcomes,
    assistant_output: Option<usize>,
    nonempty_proposals: usize,
    budget: Option<super::budget::Budget>,
    local_turn_override: Option<String>,
    pub thread_id: Option<String>,
    pub turn_id: Option<String>,
    pub failure: Option<coop_provider_core::ProviderFailure>,
    pub pending_approval: Option<String>,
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
            active_message: None,
            published_message_bytes: 0,
            completed_messages: Default::default(),
            slots: Default::default(),
            plans: Default::default(),
            nonce: format!(
                "{}:{:032x}",
                job.run["providerInstanceId"].as_str().unwrap_or("provider"),
                rand::random::<u128>()
            ),
            started: None,
            timing: Default::default(),
            meaningful_progress: false,
            tools: Default::default(),
            assistant_output: None,
            nonempty_proposals: 0,
            budget: super::budget::Budget::new(&job.run),
            local_turn_override: None,
            thread_id: None,
            turn_id: None,
            failure: None,
            pending_approval: None,
            messages: vec![],
            compaction: Default::default(),
        }
    }
    pub(super) fn record_failure(&mut self, raw: &Value, message: &str) {
        self.failure = Some(coop_provider_core::ProviderFailure::from_error(
            raw, message,
        ));
    }
    pub(super) fn has_started(&self) -> bool {
        self.started.is_some()
    }
    pub(super) fn requested_compaction(&self) -> bool {
        self.job.requested_compaction()
    }

    pub(crate) fn cancel_grace(&self) -> Duration {
        // User Stop has a 200 ms end-to-end budget including process reaping and SQLite.
        // Automatic stops can wait longer for a final provider metering frame.
        if (*self.job.cancel.borrow() || self.ctx.is_cancelled())
            && self
                .budget
                .as_ref()
                .is_none_or(|budget| budget.reason.is_none())
        {
            Duration::from_millis(80)
        } else {
            CANCEL_GRACE
        }
    }
    pub(super) fn has_meaningful_progress(&self) -> bool {
        self.meaningful_progress
            || self.messages.iter().any(|(_, text)| !text.is_empty())
            || self.compaction.active
            || self.compaction.completed
    }
    pub(super) fn mark_meaningful_progress(&mut self) {
        self.job.watchdog.touch_activity();
        self.meaningful_progress = true;
    }
    pub(super) fn reuse_local_turn_id(&mut self, id: Option<String>) {
        self.local_turn_override = id;
    }
    pub(super) fn local_turn_id(&self) -> Option<String> {
        self.turn_id.as_ref().map(|_| {
            self.local_turn_override
                .clone()
                .unwrap_or_else(|| format!("provider-turn:{}", self.nonce))
        })
    }

    pub async fn compact_update(
        &mut self,
        driver: &'static str,
        data: &Value,
        done: bool,
    ) -> ExecResult {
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
        if !self.compaction.begin(driver, data)? {
            return Ok(());
        }
        self.job.watchdog.touch_activity();
        if active && !done {
            return Ok(());
        }
        self.meaningful_progress = true;
        if done {
            self.compaction_finished();
            self.compaction.finish(driver, data);
        } else {
            self.compaction_started();
        }
        self.persist_compaction(driver, done, if done { "true" } else { "false" })
            .await
    }

    pub(super) async fn persist_compaction(
        &mut self,
        driver: &'static str,
        done: bool,
        phase: &str,
    ) -> ExecResult {
        let job = self.job;
        if job.requested_compaction() {
            return Ok(());
        }
        job.watchdog.compacting(!done);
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
        self.persist_item(driver, command_id, now, item).await
    }

    fn item_position(&self, existing: Option<i64>) -> Result<(String, i64), RuntimeError> {
        self.sink.kernel().read(|db| Ok(db.query_row(
            "SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now'), coalesce(?1,
             (SELECT max(ordinal)+1 FROM orchestration_v2_projection_turn_items WHERE thread_id=?2 AND run_id=?3), ?4)",
            (existing, &self.job.thread, self.job.run["id"].as_str(), self.job.ordinal),
            |row| Ok((row.get(0)?,row.get(1)?)))?)).map_err(error)
    }

    pub(super) fn evaluate_budget(&mut self, item: Option<&Value>) -> ExecResult {
        if let Some(b) = self.budget.as_mut() {
            b.evaluate(self.job, self.sink, item, self.compaction.used)?;
        }
        Ok(())
    }

    async fn persist_item(
        &self,
        driver: &str,
        command_id: String,
        now: String,
        item: Value,
    ) -> ExecResult {
        let job = self.job;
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

    fn base_item(&self, id: &str, ordinal: i64, now: &str) -> Value {
        let job = self.job;
        json!({
            "id":id,"threadId":job.thread,"runId":job.run["id"],"nodeId":job.node["id"],
            "providerThreadId":job.run["providerThreadId"],"providerTurnId":self.local_turn_id(),
            "nativeItemRef":null,"parentItemId":null,"ordinal":ordinal,"title":null,
            "status":"running","startedAt":now,"completedAt":null,"updatedAt":now
        })
    }

    fn batch(
        &mut self,
        lane: &str,
        now: String,
        updates: impl IntoIterator<Item = (&'static str, Value)>,
    ) -> CommitCommandInput {
        self.revision += 1;
        let command_id = format!("{}:{lane}:{}", self.nonce, self.revision);
        let job = self.job;
        let events = updates
            .into_iter()
            .enumerate()
            .map(|(i, (kind, payload))| OrchestrationDomainEvent {
                base: EventBase {
                    id: format!("evt:{command_id}:{i}"),
                    thread_id: job.thread.clone(),
                    run_id: job.run["id"].as_str().map(str::to_owned),
                    node_id: job.node["id"].as_str().map(str::to_owned),
                    driver: Some(job.driver.clone()),
                    provider_instance_id: job.run["providerInstanceId"].as_str().map(str::to_owned),
                    raw_event_id: None,
                    occurred_at: now.clone(),
                },
                event_type: kind.to_owned(),
                payload,
            })
            .collect();
        CommitCommandInput {
            command_id,
            command_type: "provider.event".into(),
            aggregate_kind: "thread".into(),
            aggregate_id: job.thread.clone(),
            occurred_at: now,
            actor_kind: "provider".into(),
            events,
            effects: vec![],
            cancel_outbox: None,
            barrier_threads: vec![],
        }
    }

    pub async fn publish(
        &mut self,
        status: &str,
        reason: Option<&str>,
    ) -> Result<(), RuntimeError> {
        self.end_output();
        // The stop transaction may already have fenced this worker. Only metering
        // and append-only text updates to settled items can cross that boundary.
        if status == "interrupted" && self.stopped_usage().await? {
            return Ok(());
        }
        self.ctx.heartbeat()?;
        let reason = if status == "interrupted" {
            self.budget
                .as_ref()
                .and_then(|b| b.reason.as_deref())
                .or(reason)
        } else {
            reason
        };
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
        let sanitized_reason = reason
            .map(sanitize_failure_message)
            .or_else(|| (status == "failed").then(|| sanitize_failure_message("")));
        let failure = sanitized_reason
            .as_deref()
            .filter(|_| status == "failed")
            .map(|message| {
                let failure = self.failure.clone().unwrap_or_else(|| {
                    coop_provider_core::ProviderFailure::from_error(&Value::Null, message)
                });
                let code = failure
                    .code
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && s.len() <= 128 && !s.contains(char::is_control))
                    .map(sanitize_failure_message);
                json!({
                    "class": failure.class, "message": message, "code": code,
                    "retryable": failure.retryable.unwrap_or(true), "resetAt": failure.reset_at,
                })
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
            if let Some(scope) = job.scope.get() {
                if kind == "node.updated" {
                    p["checkpointScopeId"] = json!(scope);
                } else if kind == "run.updated" && status == "completed" {
                    p["checkpointId"] = json!(format!("checkpoint:{scope}:{}", job.run["ordinal"]));
                }
            }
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
                && let Some(why) = sanitized_reason.as_deref()
            {
                p["error"] = json!(why);
                if let Some(details) = &failure {
                    p["failure"] = details.clone();
                }
            }
            emit(kind, p);
        }
        if let Some(id) = self.local_turn_id() {
            emit(
                "provider-turn.updated",
                self.provider_turn(id, status, &now),
            );
        }
        if terminal {
            for item in self.slots.terminal_items(status, &now) {
                emit("turn-item.updated", item);
            }
            for plan in self.plans.values() {
                if let Some(pair) = plan.close(status, &now) {
                    for (kind, payload) in pair {
                        emit(kind, payload);
                    }
                }
            }
            let pre_start_failure = status == "failed" && self.started.is_none();
            if self.thread_id.is_some()
                || pre_start_failure
                || self.compaction.completed
                || self.compaction.has_usage()
            {
                let raw:Option<String>=self.sink.kernel().read(|db|Ok(db.query_row(
                    "SELECT (SELECT payload_json FROM orchestration_v2_projection_provider_threads WHERE thread_id=?1 AND provider_thread_id=?2)",
                    (&job.thread,job.run["providerThreadId"].as_str()),|r|r.get(0))?)).map_err(error)?;
                if let Some(raw) = raw {
                    let mut p: Value = serde_json::from_str(&raw).map_err(error)?;
                    p["driver"] = json!(job.driver);
                    if self.compaction.before.is_none() && p["contextUsage"]["estimated"] != true {
                        self.compaction.before = p["contextUsage"]["usedTokens"].as_u64();
                    }
                    if self.compaction.completed || self.compaction.has_usage() {
                        self.compaction.update_thread(&mut p, self.usage_model());
                    }
                    if pre_start_failure {
                        p["nativeThreadRef"] = Value::Null;
                        p["status"] = json!("error");
                    } else {
                        if (status == "completed" || self.started.is_some())
                            && let Some(native) =
                                self.thread_id.as_deref().filter(|s| !s.is_empty())
                        {
                            p["nativeThreadRef"] =
                                json!({"driver":p["driver"],"nativeId":native,"strength":"strong"});
                        }
                        p["status"] = json!("idle");
                    }
                    p["updatedAt"] = json!(now);
                    p["lastRunOrdinal"] = job.run["ordinal"].clone();
                    emit("provider-thread.updated", p);
                }
            }
            // The commit transaction expires pending requests, cards and dedicated nodes together.
            for i in 0..self.messages.len() {
                if self.completed_messages.contains(&i) {
                    continue;
                }
                let position = self
                    .message_positions
                    .get(&i)
                    .copied()
                    .unwrap_or_else(|| ordinal.saturating_add(i as i64));
                if let Some(pair) = self.message_pair(i, position, &now, false) {
                    for (kind, payload) in pair {
                        emit(kind, payload);
                    }
                }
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
            emit(
                "turn-item.updated",
                json!({
                    "id":format!("{}:error",self.nonce),"type":"error","threadId":job.thread,
                    "runId":job.run["id"],"nodeId":job.node["id"],"providerThreadId":job.run["providerThreadId"],
                    "providerTurnId":self.local_turn_id(),"nativeItemRef":null,"parentItemId":null,
                    "ordinal":ordinal.saturating_add(self.messages.len() as i64).saturating_add(1),
                    "status":"failed","title":title,"startedAt":self.started,"completedAt":now,"updatedAt":now,
                    "failure":failure
                }),
            );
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
                effects: if status == "completed" {
                    super::checkpoint::effect(job).into_iter().collect()
                } else {
                    vec![]
                },
                cancel_outbox: None,
                barrier_threads,
            })
            .await?;
        if terminal {
            self.pending_approval = None;
        } else {
            job.launch.running();
        }
        Ok(())
    }
}
