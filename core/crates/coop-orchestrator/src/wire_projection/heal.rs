//! Outbound contract self-healing for context transfers, handoffs, and handoff turn items
//! Zero I/O; idempotent; never emits null optional keys or invalid actor/status literals

use coop_primitives::truncate_for_transport;
use serde_json::{Map, Value, json};

use super::MAX_ON_DEMAND_BYTES;
use crate::projection::reducer::timing_ms;

const FALLBACK_TIMESTAMP: &str = "1970-01-01T00:00:00.000Z";

fn is_non_blank(s: &str) -> bool {
    !s.trim().is_empty()
}

fn non_blank_str(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn is_valid_provider_slug(s: &str) -> bool {
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return false;
    }
    let mut bytes = trimmed.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn valid_slug_or_null(value: Option<&Value>) -> Value {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| is_valid_provider_slug(s))
        .map_or(Value::Null, |s| Value::String(s.to_owned()))
}

fn non_blank_or_null(value: Option<&Value>) -> Value {
    non_blank_str(value).map_or(Value::Null, Value::String)
}

fn non_blank_array(value: Option<&Value>) -> Vec<Value> {
    value
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| non_blank_str(Some(v)).map(Value::String))
                .collect()
        })
        .unwrap_or_default()
}

fn slug_array(value: Option<&Value>) -> Vec<Value> {
    value
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| {
                    v.as_str()
                        .map(str::trim)
                        .filter(|s| is_valid_provider_slug(s))
                        .map(|s| Value::String(s.to_owned()))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn is_valid_actor(s: &str) -> bool {
    matches!(s, "user" | "agent" | "system")
}

fn is_valid_transfer_type(s: &str) -> bool {
    matches!(
        s,
        "fork" | "provider_handoff" | "merge_back" | "subagent_spawn" | "subagent_result"
    )
}

fn is_valid_transfer_status(s: &str) -> bool {
    matches!(
        s,
        "pending" | "resolved_native" | "resolved_portable" | "failed" | "consumed" | "superseded"
    )
}

fn is_valid_handoff_strategy(s: &str) -> bool {
    matches!(
        s,
        "delta_since_target_last_seen"
            | "fork_delta_summary"
            | "full_thread_summary"
            | "checkpoint_summary"
            | "manual_context"
    )
}

fn is_valid_handoff_status(s: &str) -> bool {
    matches!(s, "pending" | "ready" | "failed" | "superseded")
}

fn is_valid_turn_item_status(s: &str) -> bool {
    matches!(
        s,
        "idle"
            | "pending"
            | "running"
            | "waiting"
            | "completed"
            | "failed"
            | "cancelled"
            | "interrupted"
    )
}

fn heal_provider_ref(value: &Value) -> Option<Value> {
    let obj = value.as_object()?;
    let driver = obj
        .get("driver")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| is_valid_provider_slug(s))?;
    let strength = obj
        .get("strength")
        .and_then(Value::as_str)
        .filter(|s| matches!(*s, "strong" | "weak" | "none"))?;
    let mut out = Map::new();
    out.insert(String::from("driver"), Value::String(driver.to_owned()));
    out.insert(String::from("nativeId"), non_blank_or_null(obj.get("nativeId")));
    out.insert(String::from("strength"), Value::String(strength.to_owned()));
    if let Some(fp) = non_blank_str(obj.get("fingerprint")) {
        out.insert(String::from("fingerprint"), Value::String(fp));
    }
    if let Some(ord) = obj.get("ordinal").and_then(Value::as_u64) {
        out.insert(String::from("ordinal"), json!(ord));
    }
    Some(Value::Object(out))
}

fn heal_source_point(value: Option<&Value>, fallback_thread_id: &str) -> Value {
    let fallback = if is_non_blank(fallback_thread_id) {
        fallback_thread_id.trim().to_owned()
    } else {
        String::from("thread-recovered")
    };
    let Some(obj) = value.and_then(Value::as_object) else {
        return json!({ "threadId": fallback });
    };
    let mut out = Map::new();
    let tid = non_blank_str(obj.get("threadId")).unwrap_or(fallback);
    out.insert(String::from("threadId"), Value::String(tid));
    for key in ["runId", "checkpointId", "turnItemId"] {
        if let Some(s) = non_blank_str(obj.get(key)) {
            out.insert(key.to_owned(), Value::String(s));
        }
    }
    for key in ["providerThreadRef", "providerTurnRef"] {
        if let Some(raw_ref) = obj.get(key)
            && let Some(healed) = heal_provider_ref(raw_ref)
        {
            out.insert(key.to_owned(), healed);
        }
    }
    Value::Object(out)
}

fn heal_resolution(value: Option<&Value>) -> Value {
    let Some(obj) = value.and_then(Value::as_object) else {
        return Value::Null;
    };
    let Some(strategy) = obj.get("strategy").and_then(Value::as_str) else {
        return Value::Null;
    };
    match strategy {
        "native_fork" => obj
            .get("providerThreadRef")
            .and_then(heal_provider_ref)
            .map_or(Value::Null, |r| {
                json!({ "strategy": "native_fork", "providerThreadRef": r })
            }),
        "portable_context" | "delta_context" | "fork_delta_context" | "checkpoint_context" => {
            non_blank_str(obj.get("contextHandoffId")).map_or(Value::Null, |hid| {
                json!({ "strategy": strategy, "contextHandoffId": hid })
            })
        }
        _ => Value::Null,
    }
}

fn heal_token_usage(value: &Value) -> Option<Value> {
    let obj = value.as_object()?;
    let used = obj.get("usedTokens").and_then(Value::as_u64)?;
    let updated_at = obj.get("updatedAt").and_then(Value::as_str)?;
    let mut out = Map::new();
    out.insert(String::from("usedTokens"), json!(used));
    out.insert(String::from("updatedAt"), Value::String(updated_at.to_owned()));
    if let Some(v) = obj.get("maxTokens")
        && (v.is_null() || v.as_u64().is_some())
    {
        out.insert(String::from("maxTokens"), v.clone());
    }
    for key in ["estimated", "compactsAutomatically"] {
        if let Some(b) = obj.get(key).and_then(Value::as_bool) {
            out.insert(key.to_owned(), Value::Bool(b));
        }
    }
    for key in [
        "inputTokens",
        "cachedInputTokens",
        "outputTokens",
        "reasoningOutputTokens",
    ] {
        if let Some(n) = obj.get(key).and_then(Value::as_u64) {
            out.insert(key.to_owned(), json!(n));
        }
    }
    for key in ["ttftMs", "outputDurationMs"] {
        if let Some(n) = timing_ms(value, key) {
            out.insert(key.to_owned(), Value::from(n));
        }
    }
    for key in ["promptCacheTtlMs", "autoCompactThreshold"] {
        if let Some(n) = obj.get(key).and_then(Value::as_u64).filter(|&n| n >= 1) {
            out.insert(key.to_owned(), json!(n));
        }
    }
    for key in ["autoCompactThresholdSource", "promptCacheExpiresAt"] {
        if let Some(s) = obj.get(key).and_then(Value::as_str) {
            out.insert(key.to_owned(), Value::String(s.to_owned()));
        }
    }
    Some(Value::Object(out))
}

fn heal_model_selection(value: &Value) -> Option<Value> {
    let obj = value.as_object()?;
    let inst = obj
        .get("instanceId")
        .or_else(|| obj.get("provider"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| is_valid_provider_slug(s))?;
    let model = non_blank_str(obj.get("model"))?;
    let mut out = Map::new();
    out.insert(String::from("instanceId"), Value::String(inst.to_owned()));
    out.insert(String::from("model"), Value::String(model));
    if let Some(opts) = obj.get("options").filter(|v| !v.is_null()) {
        out.insert(String::from("options"), opts.clone());
    }
    Some(Value::Object(out))
}

fn heal_covered_run_ordinals(obj: &Map<String, Value>) -> Value {
    let from_raw = obj
        .get("coveredRunOrdinals")
        .and_then(|v| v.get("from"))
        .and_then(Value::as_i64)
        .or_else(|| {
            obj.get("sourceRunRange")
                .and_then(|v| v.get("fromOrdinal").or_else(|| v.get("from")))
                .and_then(Value::as_i64)
        });
    let to_raw = obj
        .get("coveredRunOrdinals")
        .and_then(|v| v.get("to"))
        .and_then(Value::as_i64)
        .or_else(|| {
            obj.get("sourceRunRange")
                .and_then(|v| v.get("toOrdinal").or_else(|| v.get("to")))
                .and_then(Value::as_i64)
        });
    let from = from_raw.unwrap_or(1).max(1);
    let to = to_raw.unwrap_or(from).max(from);
    json!({ "from": from, "to": to })
}

pub(super) fn heal_context_transfer(transfer: &Value) -> Value {
    let Some(obj) = transfer.as_object() else {
        return transfer.clone();
    };
    let mut out = obj.clone();
    let id = non_blank_str(out.get("id")).unwrap_or_else(|| String::from("transfer:recovered"));
    let transfer_type = out
        .get("type")
        .and_then(Value::as_str)
        .filter(|s| is_valid_transfer_type(s))
        .unwrap_or("provider_handoff")
        .to_owned();
    let source_tid = non_blank_str(out.get("sourceThreadId"))
        .or_else(|| non_blank_str(out.get("targetThreadId")))
        .or_else(|| non_blank_str(out.get("sourcePoint").and_then(|p| p.get("threadId"))))
        .unwrap_or_else(|| String::from("thread-recovered"));
    let target_tid = non_blank_str(out.get("targetThreadId")).unwrap_or_else(|| source_tid.clone());
    let source_point = heal_source_point(out.get("sourcePoint"), &source_tid);
    let base_point = match out.get("basePoint") {
        Some(v) if v.is_object() => heal_source_point(Some(v), &source_tid),
        _ => Value::Null,
    };
    let consumed_at = non_blank_or_null(out.get("consumedAt"));
    let status = out
        .get("status")
        .and_then(Value::as_str)
        .filter(|s| is_valid_transfer_status(s))
        .unwrap_or(if consumed_at.is_null() { "pending" } else { "consumed" })
        .to_owned();
    let default_actor = if matches!(transfer_type.as_str(), "subagent_spawn" | "subagent_result") {
        "agent"
    } else {
        "user"
    };
    let created_by = out
        .get("createdBy")
        .and_then(Value::as_str)
        .filter(|s| is_valid_actor(s))
        .unwrap_or(default_actor)
        .to_owned();
    let error = match out.get("error") {
        Some(Value::String(s)) => Value::String(s.clone()),
        _ => Value::Null,
    };
    let updated_at = non_blank_str(out.get("updatedAt"))
        .or_else(|| non_blank_str(out.get("createdAt")))
        .unwrap_or_else(|| String::from(FALLBACK_TIMESTAMP));
    let created_at = non_blank_str(out.get("createdAt")).unwrap_or_else(|| updated_at.clone());
    let source_inst = valid_slug_or_null(out.get("sourceProviderInstanceId"));
    let target_inst = valid_slug_or_null(out.get("targetProviderInstanceId"));
    let target_run = non_blank_or_null(out.get("targetRunId"));
    let resolution = heal_resolution(out.get("resolution"));

    out.insert(String::from("id"), Value::String(id));
    out.insert(String::from("type"), Value::String(transfer_type));
    out.insert(String::from("sourceThreadId"), Value::String(source_tid));
    out.insert(String::from("targetThreadId"), Value::String(target_tid));
    out.insert(String::from("sourcePoint"), source_point);
    out.insert(String::from("basePoint"), base_point);
    out.insert(String::from("sourceProviderInstanceId"), source_inst);
    out.insert(String::from("targetProviderInstanceId"), target_inst);
    out.insert(String::from("targetRunId"), target_run);
    out.insert(String::from("status"), Value::String(status));
    out.insert(String::from("resolution"), resolution);
    out.insert(String::from("createdBy"), Value::String(created_by));
    out.insert(String::from("error"), error);
    out.insert(String::from("createdAt"), Value::String(created_at));
    out.insert(String::from("updatedAt"), Value::String(updated_at));
    out.insert(String::from("consumedAt"), consumed_at);
    if let Some(usage) = out.remove("sourceTokenUsage")
        && let Some(healed) = heal_token_usage(&usage)
    {
        out.insert(String::from("sourceTokenUsage"), healed);
    }
    Value::Object(out)
}

pub(super) fn heal_context_handoff(handoff: &Value) -> Value {
    let Some(obj) = handoff.as_object() else {
        return handoff.clone();
    };
    let mut out = obj.clone();
    let covered = heal_covered_run_ordinals(&out);
    let legacy_run_id = non_blank_str(out.get("runId"));
    for key in [
        "history",
        "delivery",
        "sourceRunRange",
        "selectedItems",
        "omittedItemCount",
        "omittedItemIds",
        "payload",
        "runId",
        "nodeId",
    ] {
        out.remove(key);
    }
    if out.get("detailInTurnItem") != Some(&Value::Bool(true)) {
        out.remove("detailInTurnItem");
    }
    if let Some(tid) = out.get("transferId")
        && !tid.is_null()
        && non_blank_str(Some(tid)).is_none()
    {
        out.remove("transferId");
    }
    let id = non_blank_str(out.get("id")).unwrap_or_else(|| String::from("handoff:recovered"));
    let thread_id =
        non_blank_str(out.get("threadId")).unwrap_or_else(|| String::from("thread-recovered"));
    let target_run_id = non_blank_str(out.get("targetRunId"))
        .or(legacy_run_id)
        .unwrap_or_else(|| String::from("run-recovered"));
    let from_pts = non_blank_array(out.get("fromProviderThreadIds"));
    let to_pt =
        non_blank_str(out.get("toProviderThreadId")).unwrap_or_else(|| String::from("pt-recovered"));
    let strategy = out
        .get("strategy")
        .and_then(Value::as_str)
        .filter(|s| is_valid_handoff_strategy(s))
        .unwrap_or("full_thread_summary")
        .to_owned();
    let status = out
        .get("status")
        .and_then(Value::as_str)
        .filter(|s| is_valid_handoff_status(s))
        .unwrap_or("ready")
        .to_owned();
    let summary_msg_id = non_blank_or_null(out.get("summaryMessageId"));
    let created_by_inst = valid_slug_or_null(out.get("createdByProviderInstanceId"));
    let updated_at = non_blank_str(out.get("updatedAt"))
        .or_else(|| non_blank_str(out.get("createdAt")))
        .unwrap_or_else(|| String::from(FALLBACK_TIMESTAMP));
    let created_at = non_blank_str(out.get("createdAt")).unwrap_or_else(|| updated_at.clone());

    out.insert(String::from("id"), Value::String(id));
    out.insert(String::from("threadId"), Value::String(thread_id));
    out.insert(String::from("targetRunId"), Value::String(target_run_id));
    out.insert(String::from("fromProviderThreadIds"), Value::Array(from_pts));
    out.insert(String::from("toProviderThreadId"), Value::String(to_pt));
    out.insert(String::from("coveredRunOrdinals"), covered);
    out.insert(String::from("strategy"), Value::String(strategy));
    out.insert(String::from("status"), Value::String(status));
    out.insert(String::from("summaryMessageId"), summary_msg_id);
    out.insert(String::from("summaryText"), Value::String(String::new()));
    out.insert(String::from("createdByProviderInstanceId"), created_by_inst);
    out.insert(String::from("createdAt"), Value::String(created_at));
    out.insert(String::from("updatedAt"), Value::String(updated_at));
    Value::Object(out)
}

pub(super) fn heal_handoff_turn_item(obj: &Map<String, Value>, strip_summary: bool) -> Value {
    let mut out = obj.clone();
    let legacy_handoff_id = non_blank_str(out.remove("handoffId").as_ref());
    let id = non_blank_str(out.get("id")).unwrap_or_else(|| String::from("item:handoff:recovered"));
    let thread_id =
        non_blank_str(out.get("threadId")).unwrap_or_else(|| String::from("thread-recovered"));
    let pt_fallback = non_blank_str(out.get("providerThreadId"));
    let context_handoff_id = non_blank_str(out.get("contextHandoffId"))
        .or(legacy_handoff_id)
        .unwrap_or_else(|| id.clone());
    let to_pt = non_blank_str(out.get("toProviderThreadId"))
        .or(pt_fallback)
        .unwrap_or_else(|| String::from("pt-recovered"));
    let from_pts = non_blank_array(out.get("fromProviderThreadIds"));
    let from_insts = slug_array(out.get("fromProviderInstanceIds"));
    let to_inst = out
        .get("toProviderInstanceId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| is_valid_provider_slug(s))
        .unwrap_or("recovered")
        .to_owned();
    let strategy = out
        .get("strategy")
        .and_then(Value::as_str)
        .filter(|s| is_valid_handoff_strategy(s))
        .unwrap_or("full_thread_summary")
        .to_owned();
    let ordinal = out.get("ordinal").and_then(Value::as_u64).unwrap_or(0);
    let status = out
        .get("status")
        .and_then(Value::as_str)
        .filter(|s| is_valid_turn_item_status(s))
        .unwrap_or("completed")
        .to_owned();
    let title = match out.get("title") {
        Some(Value::String(s)) => Value::String(s.clone()),
        _ => Value::Null,
    };
    let started_at = non_blank_or_null(out.get("startedAt"));
    let completed_at = non_blank_or_null(out.get("completedAt"));
    let updated_at = non_blank_str(out.get("updatedAt"))
        .or_else(|| non_blank_str(Some(&completed_at)))
        .or_else(|| non_blank_str(Some(&started_at)))
        .unwrap_or_else(|| String::from(FALLBACK_TIMESTAMP));
    let native_ref = out
        .get("nativeItemRef")
        .and_then(heal_provider_ref)
        .unwrap_or(Value::Null);

    out.insert(String::from("id"), Value::String(id));
    out.insert(String::from("threadId"), Value::String(thread_id));
    for key in ["runId", "nodeId", "providerThreadId", "providerTurnId", "parentItemId"] {
        let val = non_blank_or_null(out.get(key));
        out.insert(key.to_owned(), val);
    }
    out.insert(String::from("nativeItemRef"), native_ref);
    out.insert(String::from("ordinal"), json!(ordinal));
    out.insert(String::from("status"), Value::String(status));
    out.insert(String::from("title"), title);
    out.insert(String::from("startedAt"), started_at);
    out.insert(String::from("completedAt"), completed_at);
    out.insert(String::from("updatedAt"), Value::String(updated_at));
    out.insert(String::from("contextHandoffId"), Value::String(context_handoff_id));
    out.insert(String::from("fromProviderThreadIds"), Value::Array(from_pts));
    out.insert(String::from("toProviderThreadId"), Value::String(to_pt));
    out.insert(String::from("fromProviderInstanceIds"), Value::Array(from_insts));
    out.insert(String::from("toProviderInstanceId"), Value::String(to_inst));
    out.insert(String::from("strategy"), Value::String(strategy));

    if let Some(Value::Array(arr)) = out.remove("fromModelSelections") {
        let healed: Vec<Value> = arr.iter().filter_map(heal_model_selection).collect();
        out.insert(String::from("fromModelSelections"), Value::Array(healed));
    }
    if let Some(Value::String(s)) = out.remove("toModel") {
        out.insert(String::from("toModel"), Value::String(s));
    }
    if let Some(Value::String(s)) = out.remove("summary")
        && !strip_summary
    {
        let (bounded, _) = truncate_for_transport(&s, MAX_ON_DEMAND_BYTES);
        out.insert(String::from("summary"), Value::String(bounded));
    }
    Value::Object(out)
}
