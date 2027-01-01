use super::*;
use std::collections::BTreeSet;

#[path = "wake.rs"]
mod wake;

const MAX_TASK_SUMMARY_BYTES: usize = 8_192;

#[cfg(test)]
#[test]
fn safe_summary_preserves_exact_limit_and_points_to_child() {
    for size in [0, 8191, 8192] {
        let text = "a".repeat(size);
        assert_eq!(crate::EventSink::task_summary(&text, "child"), text);
    }
    for text in ["a".repeat(8193), "界🧪".repeat(2000)] {
        let summary = crate::EventSink::task_summary(&text, "child");
        assert!(summary.len() <= MAX_TASK_SUMMARY_BYTES);
        assert!(summary.starts_with(&text[..7]));
        assert!(summary.ends_with(
            "\n...[truncated; call coop_thread_read({threadId:\"child\",view:\"transcript\"}) for full output]"
        ));
        assert_eq!(crate::EventSink::task_summary(&summary, "child"), summary);
    }
    assert!(crate::EventSink::task_summary(&"x".repeat(8193), &"x".repeat(9000)).len() <= 8192);
}

impl crate::EventSink {
    pub(in crate::event_sink) fn submit_settled(
        &self,
        input: CommitCommandInput,
        command: Option<CommandEnvelope>,
    ) -> Result<crate::event_sink::CommitCommandResult> {
        let mut threads = input.barrier_threads.clone();
        if input.aggregate_kind == "thread" {
            threads.push(input.aggregate_id.clone());
        }
        threads.extend(input.events.iter().map(|e| e.base.thread_id.clone()));
        threads.sort_unstable();
        threads.dedup();
        self.ensure_threads_settled(&threads)?;
        if command.is_none() && input.events.iter().all(|event| !changes_family(event)) {
            return self.submit_ordered(input, command, threads);
        }

        // Only contend for a second writer pass when snapshots are actually
        // waiting. Settlement can expire child requests, cancel queued wakes or
        // update a parent not named in the command. Discard all speculative
        // changes, then let the ordered writer decide against the flushed state.
        if self.batch.has_pending_for(&threads) {
            // Admission can depend on an entity still waiting in this thread.
            let _serial = self.writes.serial.lock();
            self.flush_before(&threads).map_err(reject)?;
        }
        if self.batch.pending_len() != 0 {
            let probe = input.clone();
            let cmd = command.clone();
            let drivers = self.instance_drivers.read().clone();
            let extra = self.kernel.submit_write(move |tx| {
                tx.execute_batch("SAVEPOINT discover_barriers")?;
                let prepared = Self::prepare_command(tx, probe, cmd, Some(&drivers));
                tx.execute_batch("ROLLBACK TO discover_barriers; RELEASE discover_barriers")?;
                let mut barrier_threads = BTreeSet::new();
                if let std::ops::ControlFlow::Continue((staged, _)) = prepared? {
                    barrier_threads.extend(staged.events.into_iter().map(|e| e.base.thread_id));
                }
                Ok(barrier_threads)
            })?;
            let additional: Vec<_> = extra
                .into_iter()
                .filter(|id| threads.binary_search(id).is_err())
                .collect();
            self.ensure_threads_settled(&additional)?;
            threads.extend(additional);
        }
        self.submit_ordered(input, command, threads)
    }

    pub(in crate::event_sink) fn lineage_notifications(
        tx: &Connection,
        input: &mut CommitCommandInput,
    ) -> Result {
        if input.aggregate_kind != "thread" {
            return Ok(());
        }
        let mut targets = BTreeSet::new();
        let mut visited = BTreeSet::new();
        for event in input.events.iter().filter(|e| changes_family(e)) {
            let child = &event.base.thread_id;
            if let Some(lineage) = event
                .payload
                .get("lineage")
                .filter(|_| event.event_type.starts_with("thread."))
            {
                for field in ["parentThreadId", "rootThreadId"] {
                    if let Some(id) = lineage[field].as_str().filter(|id| *id != child) {
                        targets.insert(id.to_owned());
                    }
                }
            }
            if visited.insert(child) {
                let mut query = tx.prepare_cached(
                    "SELECT json_extract(payload_json,'$.lineage.parentThreadId'),
                            json_extract(payload_json,'$.lineage.rootThreadId')
                     FROM orchestration_v2_projection_threads WHERE thread_id=?1",
                )?;
                if let Some(ids) = query
                    .query_row([child], |r| Ok([r.get::<_, Option<String>>(0)?, r.get(1)?]))
                    .optional()?
                {
                    targets.extend(ids.into_iter().flatten().filter(|id| id != child));
                }
            }
        }
        for event in &input.events {
            if event.event_type == "thread.deleted" {
                targets.remove(&event.base.thread_id);
            }
        }
        for tid in targets {
            let active: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_threads
                 WHERE thread_id=?1 AND deleted_at IS NULL)",
                [&tid],
                |r| r.get(0),
            )?;
            if active {
                input.events.push(OrchestrationDomainEvent {
                    base: EventBase {
                        id: format!(
                            "evt:{}:{}:lineage-refresh",
                            input.command_id,
                            input.events.len()
                        ),
                        thread_id: tid,
                        run_id: None,
                        node_id: None,
                        driver: None,
                        provider_instance_id: None,
                        raw_event_id: None,
                        occurred_at: input.occurred_at.clone(),
                    },
                    event_type: "thread.metadata-updated".into(),
                    payload: json!({}),
                });
            }
        }
        Ok(())
    }

    /// Bound both newly committed results and summaries read from older projections.
    pub fn task_summary(text: &str, child: &str) -> String {
        if text.len() <= MAX_TASK_SUMMARY_BYTES {
            return text.to_owned();
        }
        let mut suffix = format!(
            "\n...[truncated; call coop_thread_read({{threadId:{},view:\"transcript\"}}) for full output]",
            json!(child)
        );
        if suffix.len() >= MAX_TASK_SUMMARY_BYTES {
            suffix =
                "\n...[truncated; call coop_thread_read with childThreadId for full output]".into();
        }
        let end = text.floor_char_boundary(MAX_TASK_SUMMARY_BYTES - suffix.len());
        format!("{}{suffix}", &text[..end])
    }
}

fn changes_family(event: &OrchestrationDomainEvent) -> bool {
    if event.event_type == "provider-turn.updated" {
        return event.payload["tokenUsage"].is_object()
            || event.payload["turnTokenUsage"].is_object()
            || event.payload["status"] == "rolled_back";
    }
    if matches!(
        event.event_type.as_str(),
        "turn-item.updated" | "message.updated"
    ) {
        return crate::event_sink_sql::skills::has_usage(event);
    }
    matches!(
        event.event_type.as_str(),
        "run.created"
            | "run.updated"
            | "runtime-request.updated"
            | "subagent.updated"
            | "thread.created"
            | "thread.deleted"
            | "thread.archived"
            | "thread.unarchived"
            | "thread.metadata-updated"
            | "thread.provider-switched"
            | "thread.model-selection-updated"
            | "thread.snoozed"
            | "thread.unsnoozed"
            | "thread.settled"
            | "thread.unsettled"
    )
}

fn related(
    input: &mut CommitCommandInput,
    tid: &str,
    rid: Option<&str>,
    node: &str,
    kind: &str,
    p: Value,
) {
    input.events.push(OrchestrationDomainEvent {
        base: EventBase {
            id: format!(
                "evt:{}:settle-child:{}",
                input.command_id,
                input.events.len()
            ),
            thread_id: tid.into(),
            run_id: rid.map(str::to_owned),
            node_id: Some(node.into()),
            driver: p["driver"].as_str().map(str::to_owned),
            provider_instance_id: p["providerInstanceId"].as_str().map(str::to_owned),
            raw_event_id: None,
            occurred_at: input.occurred_at.clone(),
        },
        event_type: kind.into(),
        payload: p,
    });
}

fn summary(tx: &Connection, input: &CommitCommandInput, child: &str, run: &str) -> Result<Value> {
    // The final assistant message may have crossed the snapshot barrier in a
    // previous commit. Prefer a final message staged with this terminal event.
    let staged = input.events.iter().rev().find(|e| {
        e.event_type == "message.updated"
            && e.base.thread_id == child
            && e.payload["runId"].as_str().or(e.base.run_id.as_deref()) == Some(run)
            && e.payload["role"] == "assistant"
            && e.payload["streaming"] != true
    });
    let bounded = |text: Option<&str>| {
        text.filter(|s| !s.trim().is_empty())
            .map_or(Value::Null, |s| {
                Value::String(crate::EventSink::task_summary(s, child))
            })
    };
    if let Some(event) = staged {
        return Ok(bounded(event.payload["text"].as_str()));
    }
    // Provider segments share a start time. Their transcript ordinals survive
    // out-of-order corrections. Older imports may only have a message row.
    let text = tx.query_row(
        "SELECT substr(json_extract(m.payload_json,'$.text'),1,?3)
         FROM orchestration_v2_projection_messages m
         LEFT JOIN orchestration_v2_projection_turn_items i
           ON i.turn_item_id='assistant:'||m.message_id AND i.thread_id=m.thread_id AND i.run_id=m.run_id
         WHERE m.thread_id=?1 AND m.run_id=?2 AND m.role='assistant' AND m.streaming=0
         ORDER BY i.ordinal DESC, m.created_at DESC, m.rowid DESC LIMIT 1",
        (child, run, MAX_TASK_SUMMARY_BYTES + 1), |row| row.get::<_, Option<String>>(0),
    ).optional()?.flatten();
    Ok(bounded(text.as_deref()))
}

#[cfg(test)]
#[test]
fn blank_final_replies_clear_the_delegated_result_before_truncation() -> Result {
    let db = Connection::open_in_memory()?;
    db.execute_batch(
        "CREATE TABLE orchestration_v2_projection_messages(
            thread_id,run_id,message_id,role,streaming,created_at,payload_json);
         CREATE TABLE orchestration_v2_projection_turn_items(thread_id,run_id,turn_item_id,ordinal);",
    )?;
    let mut input = CommitCommandInput {
        command_id: "finish".into(),
        command_type: "provider.event".into(),
        aggregate_kind: "thread".into(),
        aggregate_id: "child".into(),
        occurred_at: "2026-12-01T00:00:00Z".into(),
        actor_kind: "provider".into(),
        events: vec![],
        effects: vec![],
        cancel_outbox: None,
        barrier_threads: vec![],
    };
    assert_eq!(summary(&db, &input, "child", "run")?, Value::Null);
    for (text, expected) in [
        (json!("  answer  "), json!("  answer  ")),
        (Value::Null, Value::Null),
        (json!(" ".repeat(MAX_TASK_SUMMARY_BYTES + 1)), Value::Null),
        (json!("\n\t"), Value::Null),
    ] {
        let message = json!({"role":"assistant","streaming":false,"text":text});
        related(
            &mut input,
            "child",
            Some("run"),
            "node",
            "message.updated",
            message.clone(),
        );
        assert_eq!(summary(&db, &input, "child", "run")?, expected);
        input.events.clear();
        db.execute(
            "INSERT INTO orchestration_v2_projection_messages
             VALUES('child','run','reply','assistant',0,'now',?1)",
            [message.to_string()],
        )?;
        assert_eq!(summary(&db, &input, "child", "run")?, expected);
    }
    Ok(())
}

pub(crate) fn settle(tx: &Connection, input: &mut CommitCommandInput) -> Result {
    super::super::requests::settle(tx, input)?;
    for i in 0..input.events.len() {
        let e = &input.events[i];
        if e.event_type != "run.updated"
            || input.command_type.starts_with("delegated_task.")
            || input.command_type == "notification.delivery.accept"
            || !matches!(
                e.payload["status"].as_str(),
                Some("completed" | "interrupted" | "failed" | "cancelled")
            )
        {
            continue;
        }
        let Some(rid) = e.payload["id"].as_str().map(str::to_owned) else {
            continue;
        };
        let child = e.base.thread_id.clone();
        let task_id = e.payload["delegatedTaskId"].as_str().map(str::to_owned);
        let status = e.payload["status"].clone();
        if input.command_type == "provider.event" {
            // A sibling can reserve a wake while this provider is still using its startup snapshot.
            let delivery:Option<String>=tx.query_row(
                "SELECT json_extract(payload_json,'$.delegatedCompletion') FROM orchestration_v2_projection_runs
                 WHERE thread_id=?1 AND run_id=?2",(&child,&rid),|r|r.get(0))?;
            if let Some(raw) = delivery {
                input.events[i].payload["delegatedCompletion"] =
                    serde_json::from_str(&raw).map_err(reject)?;
            }
            // A provider can exit after the response commits but before its waiter claims it.
            // Older Codex effects carry only the attempt-scoped session.
            let attempt = input.events[i].payload["activeAttemptId"].as_str();
            let now = crate::effect_outbox_store::effect_outbox_sql::normalize_outbox_ts_ms(
                &input.occurred_at,
            );
            tx.execute(
                "UPDATE orchestration_v2_effect_outbox SET status='failed',lease_owner=NULL,
                    lease_expires_at=NULL,updated_at=?3,completed_at=?3,
                    last_error='Turn ended before the response could be delivered'
                 WHERE thread_id=?1 AND effect_type='runtime-request.respond' AND status IN ('pending','running')
                   AND (json_extract(payload_json,'$.runId')=?4
                     OR json_extract(payload_json,'$.providerSessionId')='codex-run:'||?2)",
                (&child, attempt, now.as_str(), &rid),
            )?;
        }
        let Some(id) = task_id else {
            continue;
        };
        if input
            .events
            .iter()
            .any(|e| e.event_type == "subagent.updated" && e.payload["id"] == id)
        {
            continue;
        }
        let raw=tx.query_row("SELECT s.thread_id,s.run_id,s.payload_json,n.payload_json,i.payload_json
            FROM orchestration_v2_projection_subagents s
            JOIN orchestration_v2_projection_threads c ON c.thread_id=s.child_thread_id AND json_extract(c.payload_json,'$.lineage.parentThreadId')=s.thread_id
            JOIN orchestration_v2_projection_nodes n ON n.thread_id=s.thread_id AND n.node_id=s.subagent_id
            JOIN orchestration_v2_projection_turn_items i ON i.thread_id=s.thread_id AND i.node_id=s.subagent_id AND i.type='subagent'
            WHERE s.subagent_id=?1 AND s.child_thread_id=?2 AND s.origin='app_owned' AND s.status IN ('running','waiting','pending')",
            (&id,&child),|r|Ok((r.get::<_,String>(0)?,r.get::<_,Option<String>>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?))).optional()?;
        let Some((parent, run, task, node, item)) = raw else {
            continue;
        };
        let result = summary(tx, input, &child, &rid)?;
        for (kind, raw) in [
            ("node.updated", node),
            ("subagent.updated", task),
            ("turn-item.updated", item),
        ] {
            let mut p: Value = serde_json::from_str(&raw).map_err(reject)?;
            p["status"] = status.clone();
            p["completedAt"] = json!(input.occurred_at);
            if kind != "node.updated" {
                p["updatedAt"] = json!(input.occurred_at);
                p["result"] = result.clone();
            }
            if kind == "subagent.updated" {
                if p["completionWake"] == "never"
                    || p["cancelledRunId"] == rid
                    || (child != input.aggregate_id
                        && matches!(
                            input.command_type.as_str(),
                            "thread.stop" | "run.interrupt" | "subagent.stop" | "thread.delete"
                        ))
                    || input.actor_kind == "agent"
                        && matches!(
                            input.command_type.as_str(),
                            "run.interrupt" | "queued-run.cancel"
                        )
                {
                    p["completionDelivery"] = json!({"state":"disposed","observedByRunId":null});
                } else if p["completionDelivery"].is_null() {
                    p["completionDelivery"] = json!({"state":"pending","observedByRunId":null});
                    cohort::update(tx, input, &mut p, true)?;
                }
            }
            related(input, &parent, run.as_deref(), &id, kind, p);
        }
    }
    wake::reconcile(tx, input)
}
