//! Claude reports per-request context occupancy and a separate turn-wide cost.
use super::{ClaudeSession, Event, Job, Map, Outcome, Turn, Value};
use crate::provider_execution::compaction::{Progress, TokenBreakdown};

#[derive(Default, Copy, Clone)]
struct Counts {
    input: Option<u64>,
    read: Option<u64>,
    created: Option<u64>,
    output: Option<u64>,
    reasoning: Option<u64>,
}

fn sum(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.saturating_add(b)),
        _ => a.or(b),
    }
}

impl Counts {
    fn update(&mut self, usage: &Value) {
        for (name, field) in [
            ("input_tokens", &mut self.input),
            ("cache_read_input_tokens", &mut self.read),
            ("cache_creation_input_tokens", &mut self.created),
            ("output_tokens", &mut self.output),
            ("reasoning_output_tokens", &mut self.reasoning),
        ] {
            if let Some(n) = usage[name].as_u64().filter(|v| *v > 0 || field.is_none()) {
                *field = Some(n);
            }
        }
    }

    fn breakdown(self) -> TokenBreakdown {
        TokenBreakdown {
            input_tokens: sum(sum(self.input, self.read), self.created),
            cached_input_tokens: self.read,
            cache_creation_tokens: self.created,
            output_tokens: self.output,
            reasoning_output_tokens: self.reasoning,
        }
    }

    fn used(self) -> Option<u64> {
        let input = self.breakdown().input_tokens.filter(|n| *n > 0)?;
        Some(input.saturating_add(self.output.unwrap_or_default()))
    }
}

#[derive(Default)]
struct Messages {
    seen: std::collections::HashMap<String, Counts>,
    totals: TokenBreakdown,
    latest: Option<String>,
}

impl Messages {
    fn record(&mut self, id: &str, usage: &Value) -> Outcome<Option<Counts>> {
        if id.len() > 2048 || (self.seen.len() >= 16384 && !self.seen.contains_key(id)) {
            return Err("too many Claude message identifiers".into());
        }
        if !self.seen.contains_key(id) {
            self.latest = Some(id.to_owned());
        }
        let current = self.seen.entry(id.to_owned()).or_default();
        let old = current.breakdown();
        current.update(usage);
        let now = current.breakdown();
        // Per-message counters are cumulative. A repeated envelope contributes only its revision.
        for (total, before, after) in [
            (
                &mut self.totals.input_tokens,
                old.input_tokens,
                now.input_tokens,
            ),
            (
                &mut self.totals.output_tokens,
                old.output_tokens,
                now.output_tokens,
            ),
            (
                &mut self.totals.cached_input_tokens,
                old.cached_input_tokens,
                now.cached_input_tokens,
            ),
            (
                &mut self.totals.cache_creation_tokens,
                old.cache_creation_tokens,
                now.cache_creation_tokens,
            ),
            (
                &mut self.totals.reasoning_output_tokens,
                old.reasoning_output_tokens,
                now.reasoning_output_tokens,
            ),
        ] {
            if let Some(after) = after {
                *total = Some(
                    total
                        .unwrap_or_default()
                        .saturating_sub(before.unwrap_or_default())
                        .saturating_add(after),
                );
            }
        }
        Ok((self.latest.as_deref() == Some(id)).then_some(*current))
    }
}

#[test]
fn repeated_and_late_envelopes_revise_one_message() -> Outcome<()> {
    use serde_json::json;
    let mut ledger = Messages::default();
    let usage = json!({"input_tokens":12,"cache_creation_input_tokens":5,"output_tokens":1});
    ledger.record("alpha", &usage)?;
    ledger.record("alpha", &usage)?;
    ledger.record("beta", &json!({"input_tokens":21,"output_tokens":5}))?;
    assert!(
        ledger
            .record("alpha", &json!({"output_tokens":4}))?
            .is_none()
    );
    assert_eq!(ledger.totals.input_tokens, Some(38));
    assert_eq!(ledger.totals.cache_creation_tokens, Some(5));
    assert_eq!(ledger.totals.output_tokens, Some(9));
    Ok(())
}

#[derive(Default)]
pub(super) struct Meter {
    main: Messages,
    children: Messages,
    compact: Messages,
}

impl Meter {
    pub(super) async fn assistant(
        &mut self,
        state: &mut Turn<'_>,
        extra: &Map<String, Value>,
    ) -> Outcome<()> {
        let parent = extra.get("parent_tool_use_id").and_then(Value::as_str);
        let progress = &mut state.compaction;
        if parent.is_some() {
            progress.ledger.has_subagents = true;
        } else if let Some(model) = extra
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 512)
            && progress.ledger.models.len() < 128
            && !progress.ledger.models.iter().any(|v| v == model)
        {
            progress.ledger.models.push(model.into());
        }
        let Some(usage) = extra.get("usage").filter(|u| u.is_object()) else {
            return Ok(());
        };
        let id = extra
            .get("messageId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if let Some(parent) = parent {
            self.children
                .record(&format!("{}:{parent}:{id}", parent.len()), usage)?;
            progress.ledger.other = Some(self.children.totals);
        } else if state.requested_compaction() || state.compaction.active {
            self.compact.record(id, usage)?;
            state.compaction.ledger.compact = Some(self.compact.totals);
        } else {
            let new = !self.main.seen.contains_key(id);
            if let Some(message) = self.main.record(id, usage)?
                && let Some(used) = message.used()
            {
                if new {
                    state.compaction.reset_breakdown();
                }
                state
                    .compaction
                    .record_usage(Some(used), None, message.breakdown());
            }
            state.compaction.record_turn_usage(self.main.totals);
        }
        state.publish_usage(false).await?;
        state.evaluate_budget(None)
    }

    pub(super) async fn result(
        &self,
        job: &Job,
        state: &mut Turn<'_>,
        extra: &Map<String, Value>,
    ) -> Outcome<()> {
        self.record_result(job, &mut state.compaction, extra);
        state.publish_usage(true).await?;
        state.evaluate_budget(None)
    }

    fn record_cost(
        &self,
        requested_compaction: bool,
        progress: &mut Progress,
        extra: &Map<String, Value>,
    ) {
        let mut total = Counts::default();
        if let Some(usage) = extra.get("usage") {
            total.update(usage);
        }
        let cost = total.breakdown();
        progress.record_cost(
            extra.get("total_cost_usd").and_then(Value::as_f64),
            extra.get("duration_ms").and_then(Value::as_u64),
        );
        if requested_compaction {
            if progress.completed {
                progress.ledger.compact.get_or_insert_default().merge(cost);
            }
        } else if progress.ledger.has_subagents
            || progress.ledger.other.is_some()
            || progress.active
            || progress.completed
            || progress.ledger.compact.is_some()
            || self.main.totals != TokenBreakdown::default()
        {
            // The CLI charges the entire tree. Missing main counters must stay
            // unknown even when the final bill supplies a complete pair.
            progress.ledger.main = Some(self.main.totals);
        } else if cost != TokenBreakdown::default() {
            progress.record_turn_usage(cost);
        }
    }

    fn record_result(&self, job: &Job, progress: &mut Progress, extra: &Map<String, Value>) {
        self.record_cost(job.requested_compaction(), progress, extra);
        let limit = extra.get("modelUsage").and_then(|data| {
            let models = data.as_object()?;
            let model = job.effective_selection()["model"].as_str()?;
            let selected = if models.len() == 1 {
                models.values().next()
            } else {
                models
                    .get(model)
                    .or_else(|| models.get(model.trim_end_matches("[1m]")))
            }?;
            selected["contextWindow"].as_u64()
        });
        progress.record_usage(None, limit, TokenBreakdown::default());
    }

    pub(super) async fn interrupt(
        &self,
        session: &mut ClaudeSession,
        job: &Job,
        state: &mut Turn<'_>,
    ) {
        let Some(native) = state.thread_id.as_deref() else {
            return;
        };
        let grace = state.cancel_grace();
        let drain = async {
            let id = format!("interrupt:{:032x}", rand::random::<u128>());
            session
                .send_control(&coop_provider_claude::control::interrupt(&id))
                .await?;
            // Never publish a running turn once a stop may already be committed.
            while let Some(events) = session.next_events().await? {
                for event in events {
                    if let Event::TurnTerminalCompleted {
                        provider_thread_id,
                        extra,
                        ..
                    }
                    | Event::TurnTerminalFailed {
                        provider_thread_id,
                        extra,
                        ..
                    } = event
                        && provider_thread_id.as_ref() == native
                    {
                        self.record_result(job, &mut state.compaction, &extra);
                        return Ok::<_, coop_provider_claude::ClaudeProviderError>(());
                    }
                }
            }
            Ok(())
        };
        match super::timeout(grace, drain).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => tracing::debug!("Claude interrupt pipe closed"),
            Err(_) => tracing::warn!("Claude interrupt grace elapsed"),
        }
    }
}

#[test]
fn partial_children_never_supply_main_counters_from_the_tree_bill() -> Outcome<()> {
    use serde_json::json;
    let bill = json!({"usage":{"input_tokens":9001,"output_tokens":999},
        "total_cost_usd":0.75,"duration_ms":4000});
    let extra = bill.as_object().ok_or("missing Claude result")?;
    for child in [
        json!({"input_tokens":8000}),
        json!({"output_tokens":900}),
        json!({}),
    ] {
        let mut meter = Meter::default();
        let mut progress = Progress::default();
        progress.ledger.has_subagents = true;
        if child != json!({}) {
            meter.children.record("child", &child)?;
            progress.ledger.other = Some(meter.children.totals);
        }
        meter.record_cost(false, &mut progress, extra);
        assert_eq!(
            progress.turn_usage(),
            json!({"usageScope":"main_agent","usageStatus":"unavailable","hasSubagents":true,
                "totalCostUsd":0.75,"durationMs":4000})
        );
        meter
            .main
            .record("answer", &json!({"input_tokens":31,"output_tokens":9}))?;
        meter.record_cost(false, &mut progress, extra);
        assert_eq!(
            progress.turn_usage(),
            json!({"usageScope":"main_agent","usageStatus":"complete","hasSubagents":true,
                "inputTokens":31,"outputTokens":9,"totalCostUsd":0.75,"durationMs":4000})
        );
    }
    Ok(())
}

#[test]
fn result_counts_are_only_a_fallback_for_unmetered_single_agent_turns() -> Outcome<()> {
    use serde_json::json;
    let bill = json!({"usage":{"input_tokens":220,"output_tokens":37}});
    let extra = bill.as_object().ok_or("missing Claude result")?;
    let mut meter = Meter::default();
    let mut progress = Progress::default();
    meter.record_cost(false, &mut progress, extra);
    assert_eq!(progress.turn_usage()["outputTokens"], 37);
    meter.main.record("answer", &json!({"input_tokens":50}))?;
    meter.record_cost(false, &mut progress, extra);
    assert_eq!(
        progress.turn_usage(),
        json!({"usageScope":"main_agent","usageStatus":"partial","hasSubagents":false,"inputTokens":50})
    );
    Ok(())
}

#[test]
fn automatic_compaction_without_separate_counters_keeps_the_tree_bill_out_of_main() -> Outcome<()> {
    use serde_json::json;
    let bill = json!({"usage":{"input_tokens":2400,"output_tokens":800},
        "total_cost_usd":0.25,"duration_ms":3400});
    let extra = bill.as_object().ok_or("missing Claude result")?;
    for completed in [false, true] {
        let mut progress = Progress::default();
        if completed {
            progress.finish("claudeAgent", &json!({"post_tokens":110}));
        } else {
            progress.begin("claudeAgent", &json!({}))?;
        }
        assert!(progress.ledger.compact.is_none());
        Meter::default().record_cost(false, &mut progress, extra);
        assert_eq!(
            progress.turn_usage(),
            json!({"usageScope":"main_agent","usageStatus":"unavailable","hasSubagents":false,
                "totalCostUsd":0.25,"durationMs":3400})
        );
    }
    Ok(())
}

#[test]
fn manual_compaction_result_is_idempotent_and_exclusively_accounted() -> Outcome<()> {
    use serde_json::json;
    let meter = Meter::default();
    let mut progress = Progress::default();
    progress.finish("claudeAgent", &json!({"postTokens":29}));
    let data = json!({"usage":{"input_tokens":234,"cache_read_input_tokens":50,"cache_creation_input_tokens":8,"output_tokens":30},
        "total_cost_usd":0.125,"duration_ms":2800});
    let extra = data.as_object().ok_or("missing compact result")?;
    meter.record_cost(true, &mut progress, extra);
    meter.record_cost(true, &mut progress, extra);
    assert_eq!(
        progress.turn_usage(),
        json!({"usageScope":"main_agent","usageStatus":"unavailable","hasSubagents":false,
        "totalCostUsd":0.125,"durationMs":2800,
        "compactionUsage":{"inputTokens":292,"cachedInputTokens":50,"cacheCreationTokens":8,"outputTokens":30}})
    );
    assert_eq!(progress.usage(&Value::Null), json!({"usedTokens":29}));
    Ok(())
}
