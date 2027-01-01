//! Per-attempt accounting. No raw tool output is retained by the guard.
use super::{
    EventSink, Job,
    exec_error::{ExecResult, ProviderExecError},
};
use coop_context_diet::{
    BudgetConfig, BudgetEvaluationInput, BudgetGuardDecision, PresetBudgetGuard,
    SubstantiveToolItem, ToolCallKind, ToolItemStatus, count_tool_rounds,
};
use coop_contracts::OrchestrationCommand;
use coop_orchestrator::CommandEnvelope;
use coop_primitives::RunId;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) struct Budget {
    by_id: HashMap<String, usize>,
    tags: Vec<String>,
    pub(super) reason: Option<String>,
    guard: PresetBudgetGuard,
    input: BudgetEvaluationInput,
}

impl Budget {
    pub(super) fn new(run: &Value) -> Option<Self> {
        let cfg = run.get("presetBudget")?.as_object()?;
        let limit = |name: &str| cfg.get(name)?.as_u64().filter(|&n| n > 0);
        let count = |name| usize::try_from(limit(name)?).ok();
        let budget = BudgetConfig {
            max_tool_calls: count("maxToolCalls").unwrap_or(usize::MAX),
            max_context_tokens: limit("maxContextTokens"),
            max_turns_fallback: limit("maxContextTokens").and_then(|_| count("maxTurnsFallback")),
        };
        Some(Self {
            by_id: HashMap::new(),
            tags: Vec::new(),
            reason: None,
            guard: PresetBudgetGuard::new(1),
            input: BudgetEvaluationInput {
                run_id: RunId::new(run["id"].as_str()?).ok()?,
                run_is_waiting: false,
                budget,
                items: vec![],
                boundary_ordinals: vec![],
                used_tokens: None,
            },
        })
    }

    pub(super) fn record(&mut self, item: &Value, now: i64) -> bool {
        let index = self.input.items.len();
        let id = ["id", "toolCallId", "itemId"]
            .iter()
            .find_map(|key| item[*key].as_str().filter(|id| !id.is_empty()))
            .map_or_else(|| format!("anonymous:{index}"), str::to_owned);
        let pending = item["status"] == "running";
        let slot = *self.by_id.entry(id.clone()).or_insert(index);
        let prior = self.input.items.get(slot);
        if prior.is_some_and(|call| call.completed_at_ms.is_some()) {
            return false;
        }
        let kind = match item["type"].as_str() {
            Some("command_execution") => ToolCallKind::CommandExecution,
            Some("file_change") => ToolCallKind::FileChange,
            Some("web_search") => ToolCallKind::WebSearch,
            _ => ToolCallKind::DynamicTool,
        };
        let input = match kind {
            ToolCallKind::FileChange => &item["changes"],
            ToolCallKind::WebSearch => &item["patterns"],
            _ => &item["input"],
        };
        let signature = signature(input);
        let name = signature
            .as_ref()
            .and_then(|_| item["toolName"].as_str())
            .map(|name| name.chars().take(128).collect());
        let call = SubstantiveToolItem {
            id,
            node_id: None,
            ordinal: item["ordinal"].as_i64().unwrap_or(slot as i64),
            kind,
            status: match item["status"].as_str() {
                Some("running") => ToolItemStatus::Running,
                Some("failed") => ToolItemStatus::Failed,
                _ => ToolItemStatus::Completed,
            },
            started_at_ms: prior.and_then(|v| v.started_at_ms).or(Some(now)),
            completed_at_ms: (!pending).then_some(now),
            tool_name: name,
            text_input: signature,
            json_input: None,
            is_background_monitor: item["monitor"] == true,
        };
        if slot == index {
            self.input.items.push(call);
        } else {
            self.input.items[slot] = call;
        }
        !pending
    }

    fn add_tags(&mut self, tags: Vec<String>) {
        for tag in tags {
            if !self.tags.contains(&tag) {
                self.tags.push(tag);
            }
        }
    }

    fn interrupt(&mut self, job: &Job, sink: &EventSink, reason: String) -> ExecResult {
        self.reason = Some(reason);
        let fields = json!({"runId":job.run["id"],"holdQueue":true,"reason":self.reason,"addTags":self.tags});
        let result = sink.decide_agent_cancellation(CommandEnvelope {
            command_id: format!("preset-interrupt:{}", self.input.run_id),
            thread_id: job.thread.clone(),
            command: OrchestrationCommand {
                command_type: "run.interrupt".into(),
                fields: serde_json::from_value(fields).map_err(|_| "invalid interrupt")?,
            },
            occurred_at: super::steering::chrono_iso_now(sink),
            existing_receipt: None,
            parent_read_only: false,
            max_runtime_mode_ceiling: None,
        });
        if result.is_err() {
            tracing::warn!("Budget interrupt unavailable, cancelling provider locally");
        }
        job.cancel.send_replace(true);
        Err(ProviderExecError::Interrupted)
    }

    pub(super) fn evaluate(
        &mut self,
        job: &Job,
        sink: &EventSink,
        item: Option<&Value>,
        used: Option<u64>,
    ) -> ExecResult {
        while let Some((id, accepted)) = job.steering.take_budget_receipt() {
            if accepted {
                let completed = self
                    .input
                    .items
                    .iter()
                    .filter(|t| t.completed_at_ms.is_some())
                    .count();
                let rounds = count_tool_rounds(&self.input.items, &self.input.boundary_ordinals);
                self.guard
                    .confirm_steer_receipt(&self.input.run_id, &id, rounds, completed);
            }
        }
        if let Some(tool) = item
            && !self.record(tool, timestamp_ms())
        {
            return Ok(());
        }
        self.input.used_tokens = used;
        match self.guard.evaluate_run(&self.input) {
            BudgetGuardDecision::Interrupt { reason, add_tags } => {
                self.add_tags(add_tags);
                return self.interrupt(job, sink, reason);
            }
            BudgetGuardDecision::Steer {
                message_id,
                steer_message,
                add_tags,
                ..
            } => {
                self.add_tags(add_tags);
                if job.steering.budget_hint(message_id.clone(), steer_message) {
                    self.guard
                        .mark_steer_pending(&self.input.run_id, &message_id);
                }
            }
            BudgetGuardDecision::None => {}
        }
        Ok(())
    }
}

pub(super) fn timestamp_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn signature(input: &Value) -> Option<String> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    match input {
        Value::Null => return None,
        Value::String(s) if s.trim().is_empty() => return None,
        Value::Array(a) if a.is_empty() => return None,
        Value::Object(o) if o.is_empty() => return None,
        _ => {}
    }
    let mut hash = DefaultHasher::new();
    input.hash(&mut hash);
    Some(format!("{:016x}", hash.finish()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_tools_are_one_round_and_empty_inputs_are_not_loops() -> Result<(), &'static str>
    {
        let mut b = Budget::new(&json!({"id":"run","presetBudget":{"maxToolCalls":10}}))
            .ok_or("missing budget")?;
        for (i, input) in [json!({}), json!([]), json!("  ")].into_iter().enumerate() {
            let mut item = json!({"toolCallId":i.to_string(),"status":"running","toolName":"read","input":input});
            assert!(!b.record(&item, i as i64));
            item["status"] = json!("completed");
            assert!(b.record(&item, 1000 + i as i64 * 500));
            assert!(!b.record(&item, 3000));
        }
        assert_eq!(b.input.items.len(), 3);
        assert_eq!(count_tool_rounds(&b.input.items, &[]), 1);
        assert_eq!(b.guard.evaluate_run(&b.input), BudgetGuardDecision::None);
        Ok(())
    }
}
