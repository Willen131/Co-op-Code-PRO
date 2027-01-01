//! Deterministic command handlers for all 77 OrchestrationV2ServerCommand variants
//! Zero I/O; exhaustive coverage of 59 public + 18 internal commands and 12 zero-event cases

use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_primitives::{EventSequence, RuntimeMode};
use serde_json::{Map, Value, json};

use crate::decider::{CommandEnvelope, CommandReceipt, DecisionOutcome, FollowUpTrigger, ReceiptStatus};
use crate::error::OrchestratorError;
use crate::outbox::{OutboxDecision, OutboxEffectType};
use crate::projection::ThreadProjection;

#[path = "queue_commands.rs"]
mod queue_commands;

/// The exact 12 command tags that may legitimately commit an accepted receipt with 0 events.
pub fn is_zero_event_allowed_command(command_type: &str) -> bool {
    matches!(
        command_type,
        "runtime-request.respond"
            | "runtime-request.parent-review.set"
            | "runtime-request.parent-review.takeover"
            | "delegated_task.completion-delivery.acknowledge"
            | "thread.background-work.settle"
            | "thread.visit"
            | "thread.pull-request-watch.checks-reopen"
            | "thread.interrupt.unresponsive"
            | "thread.stop"
            | "subagent.stop"
            | "thread.guest-share.close"
            | "thread.delete"
    )
}

pub(crate) fn make_event(
    cmd: &CommandEnvelope,
    idx: usize,
    event_type: &str,
    payload: Value,
) -> OrchestrationDomainEvent {
    OrchestrationDomainEvent {
        base: EventBase {
            id: format!("evt:{}:{idx}", cmd.command_id),
            thread_id: cmd.thread_id.clone(),
            run_id: cmd
                .command
                .fields
                .get("runId")
                .and_then(Value::as_str)
                .map(str::to_owned),
            node_id: cmd
                .command
                .fields
                .get("nodeId")
                .and_then(Value::as_str)
                .map(str::to_owned),
            driver: None,
            provider_instance_id: cmd
                .command
                .fields
                .get("providerInstanceId")
                .and_then(Value::as_str)
                .map(str::to_owned),
            raw_event_id: None,
            occurred_at: cmd.occurred_at.clone(),
        },
        event_type: event_type.to_owned(),
        payload,
    }
}

pub(crate) fn make_effect(
    cmd: &CommandEnvelope,
    idx: usize,
    effect_type: OutboxEffectType,
    payload: Value,
) -> OutboxDecision {
    OutboxDecision {
        effect_id: format!("eff:{}:{idx}", cmd.command_id),
        thread_id: cmd.thread_id.clone(),
        effect_type,
        payload,
    }
}

pub(crate) fn build_outcome(
    state: &ThreadProjection,
    cmd: &CommandEnvelope,
    events: Vec<OrchestrationDomainEvent>,
    effects: Vec<OutboxDecision>,
    cancel_effect_types: Vec<OutboxEffectType>,
    follow_ups: Vec<FollowUpTrigger>,
) -> DecisionOutcome {
    let zero_event_receipt_only = events.is_empty();
    let result_sequence = if zero_event_receipt_only {
        state.last_sequence
    } else {
        EventSequence(
            state
                .last_sequence
                .as_i64()
                .saturating_add(i64::try_from(events.len()).unwrap_or(0)),
        )
    };
    DecisionOutcome {
        committed: true,
        replayed: false,
        zero_event_receipt_only,
        receipt: CommandReceipt {
            command_id: cmd.command_id.clone(),
            thread_id: cmd.thread_id.clone(),
            status: ReceiptStatus::Accepted,
            result_sequence,
            error: None,
        },
        events,
        effects,
        cancel_effect_types,
        follow_ups,
    }
}

fn fields_with_timestamp(fields: &Map<String, Value>, key: &str, ts: &str) -> Value {
    let mut map = fields.clone();
    map.entry(key.to_owned())
        .or_insert_with(|| Value::String(ts.to_owned()));
    Value::Object(map)
}

fn require_existing_live_thread(
    state: &ThreadProjection,
    cmd: &CommandEnvelope,
) -> Result<(), OrchestratorError> {
    if !state.exists {
        return Err(OrchestratorError::ThreadNotFound {
            thread_id: cmd.thread_id.clone(),
        });
    }
    if state.thread.deleted_at.is_some() {
        return Err(OrchestratorError::ThreadDeleted {
            thread_id: cmd.thread_id.clone(),
        });
    }
    Ok(())
}

pub(crate) fn check_runtime_mode_ceiling(
    state: &ThreadProjection,
    cmd: &CommandEnvelope,
) -> Result<(), OrchestratorError> {
    if let Some(ceiling) = cmd.max_runtime_mode_ceiling
        && state.thread.runtime_mode > ceiling
    {
        return Err(OrchestratorError::AboveModeLimit {
            thread_id: cmd.thread_id.clone(),
            current_mode: state.thread.runtime_mode,
            ceiling,
        });
    }
    Ok(())
}

fn decide_lifecycle_or_triage(
    state: &ThreadProjection,
    cmd: &CommandEnvelope,
) -> Result<Option<DecisionOutcome>, OrchestratorError> {
    let f = &cmd.command.fields;
    let ts = cmd.occurred_at.as_str();
    if cmd.command.command_type == "thread.stop" {
        check_runtime_mode_ceiling(state,cmd)?;
    }
    let out = match cmd.command.command_type.as_str() {
        "thread.create" | "thread.fork" => {
            if state.exists && state.thread.deleted_at.is_none() {
                return Err(OrchestratorError::ThreadAlreadyExists {
                    thread_id: cmd.thread_id.clone(),
                });
            }
            let mut payload = f.clone();
            payload
                .entry(String::from("id"))
                .or_insert_with(|| Value::String(cmd.thread_id.clone()));
            payload
                .entry(String::from("createdAt"))
                .or_insert_with(|| Value::String(ts.to_owned()));
            payload
                .entry(String::from("updatedAt"))
                .or_insert_with(|| Value::String(ts.to_owned()));
            let initial = payload.remove("initialMessage");
            let created = make_event(cmd, 0, "thread.created", Value::Object(payload));
            let mut events = vec![created];
            let mut effects = Vec::new();
            if let Some(Value::Object(fields)) = initial {
                let mut next = ThreadProjection::empty(&cmd.thread_id);
                crate::apply_event_to_projection(&mut next, &events[0], state.last_sequence)?;
                let mut send = cmd.clone();
                send.command.command_type = "message.dispatch".into();
                send.command.fields = fields;
                check_runtime_mode_ceiling(&next, &send)?;
                if let Some(turn) =
                    crate::decider::handlers_requests::decide_runs_and_queue(&next, &send)?
                {
                    for mut event in turn.events {
                        event.base.id = format!("evt:{}:{}", cmd.command_id, events.len());
                        events.push(event);
                    }
                    effects = turn.effects;
                }
            }
            build_outcome(state, cmd, events, effects, Vec::new(), Vec::new())
        }
        "thread.created.record" => {
            require_existing_live_thread(state, cmd)?;
            let mut item = f.clone();
            item.insert(String::from("type"), Value::String(String::from("thread_created")));
            item.entry(String::from("id"))
                .or_insert_with(|| Value::String(format!("tc:{}", cmd.command_id)));
            build_outcome(
                state,
                cmd,
                vec![make_event(cmd, 0, "turn-item.updated", Value::Object(item))],
                Vec::new(),
                Vec::new(),
                Vec::new(),
            )
        }
        "thread.delete" => {
            require_existing_live_thread(state, cmd)?;
            let only_if_unused = f.get("onlyIfUnused").and_then(Value::as_bool) == Some(true);
            let is_used = !state.messages.is_empty() || !state.runs.is_empty();
            if only_if_unused && is_used {
                return Ok(Some(build_outcome(
                    state,
                    cmd,
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                )));
            }
            let events = vec![make_event(
                cmd,
                0,
                "thread.deleted",
                fields_with_timestamp(f, "deletedAt", ts),
            )];
            let effects = vec![
                make_effect(cmd, 0, OutboxEffectType::ScheduledTasksCleanup, json!({})),
                make_effect(cmd, 1, OutboxEffectType::TerminalCleanup, json!({})),
                make_effect(cmd, 2, OutboxEffectType::PreviewCleanup, json!({})),
                make_effect(cmd, 3, OutboxEffectType::AttachmentCleanup, json!({})),
                make_effect(cmd, 4, OutboxEffectType::DelegatedTasksStop, json!({})),
            ];
            build_outcome(state, cmd, events, effects, Vec::new(), Vec::new())
        }
        "thread.stop" | "run.interrupt" if f.get("unclaimedStart") == Some(&Value::Bool(true)) => {
            let run = state
                .active_run()
                .ok_or_else(|| OrchestratorError::InvalidState {
                    message: "missing active run".into(),
                })?;
            let mut events = Vec::new();
            for (ty, record) in [
                ("run.updated", Some(run)),
                (
                    "run-attempt.updated",
                    state
                        .run_attempts
                        .iter()
                        .find(|a| a["id"] == run["activeAttemptId"]),
                ),
                (
                    "node.updated",
                    state.nodes.iter().find(|n| n["id"] == run["rootNodeId"]),
                ),
            ] {
                let mut payload =
                    record
                        .cloned()
                        .ok_or_else(|| OrchestratorError::InvalidState {
                            message: format!("missing record for {ty}"),
                        })?;
                payload["status"] = json!("interrupted");
                payload["completedAt"] = json!(ts);
                let mut event = make_event(cmd, events.len(), ty, payload);
                event.base.run_id = run["id"].as_str().map(str::to_owned);
                event.base.node_id = run["rootNodeId"].as_str().map(str::to_owned);
                event.base.provider_instance_id =
                    run["providerInstanceId"].as_str().map(str::to_owned);
                events.push(event);
            }
            build_outcome(state, cmd, events, Vec::new(), Vec::new(), Vec::new())
        }
        "thread.stop" => {
            require_existing_live_thread(state, cmd)?;
            let Some(active) = state.active_run() else {
                return Ok(Some(build_outcome(
                    state,
                    cmd,
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                )));
            };
            let run_id = active.get("id").and_then(Value::as_str).unwrap_or("");
            let mut next_run = active.clone();
            if let Some(obj) = next_run.as_object_mut() {
                obj.insert(String::from("status"), json!("interrupted"));
            }
            build_outcome(
                state,
                cmd,
                vec![make_event(cmd, 0, "run.updated", next_run)],
                vec![make_effect(
                    cmd,
                    0,
                    OutboxEffectType::ProviderTurnInterrupt,
                    json!({ "runId": run_id }),
                )],
                Vec::new(),
                Vec::new(),
            )
        }
        "thread.archive" => {
            require_existing_live_thread(state, cmd)?;
            build_outcome(
                state,
                cmd,
                vec![make_event(cmd, 0, "thread.archived", fields_with_timestamp(f, "archivedAt", ts))],
                Vec::new(),
                Vec::new(),
                Vec::new(),
            )
        }
        "thread.unarchive" => {
            require_existing_live_thread(state, cmd)?;
            build_outcome(
                state,
                cmd,
                vec![make_event(cmd, 0, "thread.unarchived", Value::Object(f.clone()))],
                Vec::new(),
                Vec::new(),
                Vec::new(),
            )
        }
        "thread.settle" | "thread.auto-settle" => {
            require_existing_live_thread(state, cmd)?;
            build_outcome(
                state,
                cmd,
                vec![make_event(cmd, 0, "thread.settled", fields_with_timestamp(f, "settledAt", ts))],
                Vec::new(),
                Vec::new(),
                Vec::new(),
            )
        }
        "thread.unsettle" => {
            require_existing_live_thread(state, cmd)?;
            build_outcome(
                state,
                cmd,
                vec![make_event(cmd, 0, "thread.unsettled", Value::Object(f.clone()))],
                Vec::new(),
                Vec::new(),
                Vec::new(),
            )
        }
        _ => return Ok(None),
    };
    Ok(Some(out))
}

fn decide_metadata_and_links(
    state: &ThreadProjection,
    cmd: &CommandEnvelope,
) -> Result<Option<DecisionOutcome>, OrchestratorError> {
    let f = &cmd.command.fields;
    let ts = cmd.occurred_at.as_str();
    let ty = cmd.command.command_type.as_str();
    let out = match ty {
        "thread.snooze" => build_outcome(state, cmd, vec![make_event(cmd, 0, "thread.snoozed", Value::Object(f.clone()))], Vec::new(), Vec::new(), Vec::new()),
        "thread.unsnooze" => build_outcome(state, cmd, vec![make_event(cmd, 0, "thread.unsnoozed", Value::Object(f.clone()))], Vec::new(), Vec::new(), Vec::new()),
        "thread.auto-settle.set" => build_outcome(state, cmd, vec![make_event(cmd, 0, "thread.auto-settle-set", Value::Object(f.clone()))], Vec::new(), Vec::new(), Vec::new()),
        "thread.pin" => build_outcome(state, cmd, vec![make_event(cmd, 0, "thread.pinned", fields_with_timestamp(f, "pinnedAt", ts))], Vec::new(), Vec::new(), Vec::new()),
        "thread.unpin" => build_outcome(state, cmd, vec![make_event(cmd, 0, "thread.unpinned", Value::Object(f.clone()))], Vec::new(), Vec::new(), Vec::new()),
        "thread.pin.reorder" => build_outcome(state, cmd, vec![make_event(cmd, 0, "thread.pin-reordered", Value::Object(f.clone()))], Vec::new(), Vec::new(), Vec::new()),
        "thread.active.reorder" => build_outcome(state, cmd, vec![make_event(cmd, 0, "thread.active-reordered", Value::Object(f.clone()))], Vec::new(), Vec::new(), Vec::new()),
        "thread.tag.set" => build_outcome(state, cmd, vec![make_event(cmd, 0, "thread.tags-updated", Value::Object(f.clone()))], Vec::new(), Vec::new(), Vec::new()),
        "thread.visit" => {
            if !state.thread.unread && state.thread.last_visited_at.as_deref() == Some(ts) {
                return Ok(Some(build_outcome(state, cmd, Vec::new(), Vec::new(), Vec::new(), Vec::new())));
            }
            build_outcome(state, cmd, vec![make_event(cmd, 0, "thread.visited", fields_with_timestamp(f, "visitedAt", ts))], Vec::new(), Vec::new(), Vec::new())
        }
        "thread.mark-unread" => build_outcome(state, cmd, vec![make_event(cmd, 0, "thread.marked-unread", Value::Object(f.clone()))], Vec::new(), Vec::new(), Vec::new()),
        "thread.metadata.update" | "thread.title.regeneration.complete" | "thread.project.adopt-folder" | "thread.merge_back" => {
            let mut effects = Vec::new();
            if ty == "thread.title.regeneration.complete" {
                effects.push(make_effect(cmd, 0, OutboxEffectType::ProviderSessionApplyThreadTitle, Value::Object(f.clone())));
            }
            build_outcome(state, cmd, vec![make_event(cmd, 0, "thread.metadata-updated", Value::Object(f.clone()))], effects, Vec::new(), Vec::new())
        }
        "thread.runtime-mode.set" => {
            if state.thread.is_read_only() {
                return Err(OrchestratorError::ReadOnlyThreadViolation {
                    thread_id: cmd.thread_id.clone(),
                    command_type: ty.to_owned(),
                });
            }
            let requested: RuntimeMode = f
                .get("runtimeMode")
                .cloned()
                .map(serde_json::from_value)
                .transpose()?
                .unwrap_or_default();
            if let Some(ceiling) = cmd.max_runtime_mode_ceiling
                && requested > ceiling
            {
                return Err(OrchestratorError::RuntimeModeAboveCeiling { requested, ceiling });
            }
            let follow_ups = if cmd.max_runtime_mode_ceiling.is_some() {
                vec![FollowUpTrigger::StartNextQueuedRun]
            } else {
                Vec::new()
            };
            build_outcome(
                state,
                cmd,
                vec![make_event(cmd, 0, "thread.runtime-mode-updated", Value::Object(f.clone()))],
                vec![make_effect(cmd, 0, OutboxEffectType::ProviderSessionApplyRuntimePolicy, Value::Object(f.clone()))],
                Vec::new(),
                follow_ups,
            )
        }
        "thread.interaction-mode.set" => build_outcome(
            state,
            cmd,
            vec![make_event(cmd, 0, "thread.interaction-mode-updated", Value::Object(f.clone()))],
            vec![make_effect(cmd, 0, OutboxEffectType::ProviderSessionApplyRuntimePolicy, Value::Object(f.clone()))],
            Vec::new(),
            Vec::new(),
        ),
        "thread.model-selection.set" => {
            let mut next = state.thread.clone();
            let selection = f.get("modelSelection").cloned();
            let next_instance = selection
                .as_ref()
                .and_then(|m| m.get("instanceId"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let provider_changed = next_instance
                .as_deref()
                .is_some_and(|inst| state.thread.provider_instance_id.as_deref() != Some(inst));
            if let Some(inst) = next_instance {
                next.provider_instance_id = Some(inst);
            }
            next.model_selection = selection;
            next.updated_at.clone_from(&cmd.occurred_at);
            let event_name = if provider_changed {
                "thread.provider-switched"
            } else {
                "thread.model-selection-updated"
            };
            build_outcome(
                state,
                cmd,
                vec![make_event(cmd, 0, event_name, next.to_wire_value())],
                vec![make_effect(cmd, 0, OutboxEffectType::ProviderSessionApplyModelSelection, Value::Object(f.clone()))],
                Vec::new(),
                Vec::new(),
            )
        }
        "provider.switch" => {
            let mut next = state.thread.clone();
            let selection = f.get("modelSelection").cloned();
            if let Some(inst) = f
                .get("providerInstanceId")
                .and_then(Value::as_str)
                .or_else(|| selection.as_ref().and_then(|m| m.get("instanceId")).and_then(Value::as_str))
            {
                next.provider_instance_id = Some(inst.to_owned());
            }
            if selection.is_some() {
                next.model_selection = selection;
            }
            next.updated_at.clone_from(&cmd.occurred_at);
            build_outcome(
                state,
                cmd,
                vec![make_event(cmd, 0, "thread.provider-switched", next.to_wire_value())],
                Vec::new(),
                Vec::new(),
                Vec::new(),
            )
        }
        "provider-session.detach" => build_outcome(
            state,
            cmd,
            vec![make_event(cmd, 0, "provider-session.detached", Value::Object(f.clone()))],
            vec![make_effect(cmd, 0, OutboxEffectType::ProviderSessionDetach, Value::Object(f.clone()))],
            Vec::new(),
            Vec::new(),
        ),
        "thread.guest-share.close" => {
            if state.thread.guest_share.is_none() {
                return Ok(Some(build_outcome(state, cmd, Vec::new(), Vec::new(), Vec::new(), Vec::new())));
            }
            build_outcome(state, cmd, vec![make_event(cmd, 0, "thread.guest-share-updated", json!({ "guestShare": null }))], Vec::new(), Vec::new(), Vec::new())
        }
        "thread.guest-share.open" | "thread.guest-share.redeem" | "thread.guest-message.dismiss" | "thread.guest-message.submit" => {
            build_outcome(state, cmd, vec![make_event(cmd, 0, "thread.guest-share-updated", Value::Object(f.clone()))], Vec::new(), Vec::new(), Vec::new())
        }
        "thread.pull-request.link" | "thread.pull-request.unlink" | "thread.pull-request-link.sync" => {
            build_outcome(state, cmd, vec![make_event(cmd, 0, "thread.pull-request-link-updated", Value::Object(f.clone()))], Vec::new(), Vec::new(), Vec::new())
        }
        "thread.pull-request.watch" | "thread.pull-request.sync" | "thread.pull-request-watch.sync" => {
            build_outcome(state, cmd, vec![make_event(cmd, 0, "thread.pull-request-synced", Value::Object(f.clone()))], Vec::new(), Vec::new(), Vec::new())
        }
        "thread.pull-request-watch.checks-reopen" => {
            if state.thread.settled_at.is_none() {
                return Ok(Some(build_outcome(state, cmd, Vec::new(), Vec::new(), Vec::new(), Vec::new())));
            }
            build_outcome(state, cmd, vec![make_event(cmd, 0, "thread.unsettled", Value::Object(f.clone()))], Vec::new(), Vec::new(), Vec::new())
        }
        "thread.issue.link" | "thread.issue.unlink" => {
            build_outcome(state, cmd, vec![make_event(cmd, 0, "thread.issue-synced", Value::Object(f.clone()))], Vec::new(), Vec::new(), Vec::new())
        }
        _ => return Ok(None),
    };
    Ok(Some(out))
}

pub fn dispatch_command(
    state: &ThreadProjection,
    cmd: &CommandEnvelope,
) -> Result<DecisionOutcome, OrchestratorError> {
    if let Some(outcome) = decide_lifecycle_or_triage(state, cmd)? {
        return Ok(outcome);
    }
    require_existing_live_thread(state, cmd)?;
    if queue_commands::handles(&cmd.command.command_type) {
        return queue_commands::decide(state, cmd);
    }
    if let Some(outcome) = decide_metadata_and_links(state, cmd)? {
        return Ok(outcome);
    }
    if let Some(outcome) = crate::decider::handlers_requests::decide_runs_and_queue(state, cmd)? {
        return Ok(outcome);
    }
    if let Some(outcome) =
        crate::decider::handlers_requests::decide_requests_subagents_and_internal(state, cmd)?
    {
        return Ok(outcome);
    }
    Err(OrchestratorError::UnknownCommand {
        command_type: cmd.command.command_type.clone(),
    })
}
