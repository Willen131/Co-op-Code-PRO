//! Merge sparse provider readings consistently during live projection and replay.
use super::attribute_pending_background_tasks;
use serde_json::Value;

/// Terminal status and cost frames can each omit the other's counters.
pub fn preserve_token_usage(existing: Option<&Value>, incoming: &Value) -> Value {
    merge_provider_turn(existing, incoming, false)
}

pub(super) fn merge_provider_turn(
    existing: Option<&Value>,
    incoming: &Value,
    compacted: bool,
) -> Value {
    let mut merged = incoming.clone();
    if let Some(previous) = existing.filter(|_| merged.is_object()) {
        if ["id", "model"].iter().any(|&key| {
            previous[key].is_string() && merged[key].is_string() && previous[key] != merged[key]
        }) {
            return merged;
        }
        for field in ["tokenUsage", "turnTokenUsage"] {
            if !previous[field].is_object() {
                continue;
            }
            if merged[field].is_null() {
                if compacted && field == "tokenUsage" {
                    continue;
                }
                merged[field] = previous[field].clone();
            } else {
                merge_meter(
                    &previous[field],
                    &mut merged[field],
                    compacted && field == "tokenUsage",
                );
            }
        }
    }
    merged
}

pub(super) fn merge_provider_thread(
    existing: Option<&Value>,
    incoming: &Value,
    compacted: bool,
) -> Value {
    let mut merged = attribute_pending_background_tasks(existing, incoming);
    let same_binding = existing.filter(|previous| {
        previous["providerInstanceId"] == merged["providerInstanceId"]
            && previous["driver"] == merged["driver"]
    });
    if merged["contextUsage"].is_object() {
        if let Some(previous) = same_binding {
            let compacted = compacted || merged["postCompactionPending"] == true;
            merge_context_meter(
                &previous["contextUsage"],
                &mut merged["contextUsage"],
                compacted,
            );
        }
        if let Some(fields) = merged.as_object_mut() {
            fields.remove("postCompactionPending");
        }
        return merged;
    }
    let Some(previous) = same_binding else {
        return merged;
    };
    // An auxiliary roster can omit usage or explicitly send null. Only an
    // acknowledged compaction can invalidate a reading on the same binding.
    if merged.is_object()
        && merged["contextUsage"].is_null()
        && !compacted
        && merged["postCompactionPending"] != true
    {
        if previous["contextUsage"].is_object() {
            merged["contextUsage"] = previous["contextUsage"].clone();
        } else if previous["postCompactionPending"] == true {
            merged["postCompactionPending"] = Value::Bool(true);
        }
    }
    merged
}

// The writer strips its transient compaction marker. During replay a manual
// compaction's terminal usage can precede the matching item's final update.
pub(super) fn post_compaction_estimate(
    items: &[Value],
    event: &coop_contracts::OrchestrationDomainEvent,
    field: &str,
) -> bool {
    let Some(run) = event.base.run_id.as_deref() else {
        return false;
    };
    (event.payload[field]["estimated"] == true
        || (field == "tokenUsage" && event.payload[field].is_null()))
        && items.iter().rev().any(|item| {
            item["runId"] == run
                && item["type"] == "compaction"
                && (item["status"] == "completed"
                    || (event.payload[field]["estimated"] == true && item["status"] == "running"))
        })
}

fn window_setting(key: &str) -> bool {
    matches!(
        key,
        "maxTokens"
            | "autoCompactThreshold"
            | "autoCompactThresholdSource"
            | "compactsAutomatically"
    )
}

pub(crate) fn timing_ms(usage: &Value, key: &str) -> Option<u64> {
    const JS_MAX_SAFE_INTEGER: u64 = (1_u64 << 53) - 1;
    usage[key]
        .as_u64()
        .filter(|&n| n <= JS_MAX_SAFE_INTEGER && (key == "ttftMs" || n > 0))
}

/// Both readings belong to the same provider turn, even across context refreshes.
pub fn merge_meter(previous: &Value, incoming: &mut Value, compacted: bool) {
    merge_reading(previous, incoming, compacted, true);
}

/// A thread can span many turns. A context patch cannot inherit their timings.
pub fn merge_context_meter(previous: &Value, incoming: &mut Value, compacted: bool) {
    merge_reading(previous, incoming, compacted, false);
}

fn merge_reading(previous: &Value, incoming: &mut Value, compacted: bool, same_turn: bool) {
    let changed_model = previous["model"]
        .as_str()
        .zip(incoming["model"].as_str())
        .is_some_and(|(a, b)| a != b);
    let prior = if same_turn && !compacted && !changed_model {
        previous
    } else {
        &Value::Null
    };
    // Resolve before merging counters, which may discard an entire estimate.
    let ttft = timing_ms(prior, "ttftMs").or_else(|| timing_ms(incoming, "ttftMs"));
    let output = timing_ms(prior, "outputDurationMs").max(timing_ms(incoming, "outputDurationMs"));
    if !changed_model {
        merge_counters(previous, incoming, compacted);
    }
    if let Some(fields) = incoming.as_object_mut() {
        for (key, ms) in [("ttftMs", ttft), ("outputDurationMs", output)] {
            if let Some(ms) = ms {
                fields.insert(key.into(), Value::from(ms));
            } else {
                fields.remove(key);
            }
        }
    }
}

fn merge_counters(previous: &Value, incoming: &mut Value, compacted: bool) {
    let Some(prior) = previous.as_object() else {
        return;
    };
    let previous_measured =
        previous["usedTokens"].as_u64().is_some_and(|n| n > 0) && previous["estimated"] != true;
    let incoming_used = incoming["usedTokens"].as_u64().is_some_and(|n| n > 0);
    let fresh_context =
        incoming_used && incoming["model"].is_string() && incoming["estimated"] != true;
    if !compacted && previous_measured && incoming["estimated"] == true {
        // An estimate cannot revise either a measurement or its itemized costs.
        let limit = incoming["maxTokens"].as_u64().filter(|&n| n > 0);
        *incoming = previous.clone();
        if let Some(limit) = limit {
            incoming["maxTokens"] = Value::from(limit);
        }
        return;
    }
    let Some(next) = incoming.as_object_mut() else {
        return;
    };
    for (key, old) in prior {
        if matches!(key.as_str(), "ttftMs" | "outputDurationMs")
            || ((compacted || fresh_context) && !window_setting(key))
            || (key == "estimated" && incoming_used)
        {
            continue;
        }
        let value = next.get(key);
        if value.is_none_or(Value::is_null)
            || (value.and_then(Value::as_u64) == Some(0) && old.as_u64().is_some_and(|n| n > 0))
        {
            next.insert(key.clone(), old.clone());
        }
    }
    for scope in ["otherUsage", "compactionUsage"] {
        if let Some(other) = next.get_mut(scope)
            && let Some(prior) = previous[scope].as_object()
            && !compacted
        {
            for key in [
                "inputTokens",
                "outputTokens",
                "cachedInputTokens",
                "cacheCreationTokens",
            ] {
                if let Some(old) = prior.get(key).and_then(Value::as_u64)
                    && other.is_object()
                    && other[key].as_u64().unwrap_or_default() == 0
                {
                    other[key] = Value::from(old);
                }
            }
        }
    }
}
