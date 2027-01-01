//! Translate native prompts into one ordered set of live questions.
use super::*;
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use rusqlite::OptionalExtension;

fn normalize_option(option: &Value) -> Result<Value> {
    let label = option
        .as_str()
        .or_else(|| option["label"].as_str())
        .or_else(|| option["name"].as_str())
        .or_else(|| option["value"].as_str())
        .filter(|s| !s.trim().is_empty())
        .ok_or("missing option label")?;
    let mut out = json!({"label":label.trim(),"description":option["description"].as_str().unwrap_or_default()});
    if let Some(value) = option
        .get("value")
        .or_else(|| option.get("optionId"))
        .or_else(|| option.get("const"))
    {
        out["value"] = json!(value.as_str().ok_or("invalid option value")?);
    }
    if let Some(preview) = option["preview"].as_str() {
        out["preview"] = json!(preview);
    }
    if let Some(is_other) = option.get("isOther").filter(|v| !v.is_null()) {
        out["isOther"] = json!(is_other.as_bool().ok_or("invalid other option flag")?);
    }
    Ok(out)
}

pub(super) fn prompt(q: &Value) -> Option<&str> {
    q.as_str().or_else(|| {
        [
            "question",
            "prompt",
            "label",
            "title",
            "text",
            "message",
            "description",
            "placeholder",
        ]
        .iter()
        .filter_map(|key| q[*key].as_str())
        .find(|s| !s.trim().is_empty())
    })
}

fn flag(raw: &Value, aliases: &[&str]) -> Result<Option<bool>> {
    aliases
        .iter()
        .filter_map(|key| raw.get(*key))
        .find(|value| !value.is_null())
        .map(|value| {
            value
                .as_bool()
                .ok_or_else(|| "invalid question flag".into())
        })
        .transpose()
}

pub(crate) fn is_custom_placeholder(question: &Value, option: &Value) -> bool {
    question["allowCustomAnswer"] != false
        && option["isOther"] == true
        && option["preview"]
            .as_str()
            .is_none_or(|s| s.trim().is_empty())
}

pub(crate) fn custom_pattern(pattern: &str) -> Option<regex::Regex> {
    if pattern.len() > 4096 {
        return None;
    }
    regex::RegexBuilder::new(pattern)
        .size_limit(1 << 20)
        .dfa_size_limit(1 << 20)
        .build()
        .ok()
}

pub(super) fn allows_custom(raw: &Value) -> Result<Option<bool>> {
    flag(
        raw,
        &["allowCustomAnswer", "custom", "isOther", "allowOther"],
    )
}

fn apply_constraints(raw: &Value, question: &mut Value) -> Result {
    let custom = allows_custom(raw)?;
    // Several clients emit isOther:false even for a plain text field.
    if question["options"].as_array().is_some_and(Vec::is_empty) {
        question["allowCustomAnswer"] = json!(true);
    } else if let Some(value) = custom {
        question["allowCustomAnswer"] = json!(value);
    }
    for name in [
        "allowCustomAnswerWithOptions",
        "pairedOptions",
        "requireOption",
        "customValuesByLine",
    ] {
        if let Some(value) = flag(raw, &[name])? {
            question[name] = json!(value);
        }
    }
    for name in [
        "minSelections",
        "maxSelections",
        "minCustomLength",
        "maxCustomLength",
    ] {
        if let Some(value) = raw.get(name).filter(|v| !v.is_null()) {
            let bound = value
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or("invalid question bound")?;
            question[name] = json!(bound);
        }
    }
    let min = question["minSelections"].as_u64().unwrap_or_default();
    if question["maxSelections"]
        .as_u64()
        .is_some_and(|max| min > max)
        || (min > 1 && question["multiSelect"] != true)
    {
        return Err("inconsistent selection bounds".into());
    }
    for name in ["customPattern", "additionalPattern"] {
        if let Some(pattern) = raw.get(name) {
            let pattern = pattern
                .as_str()
                .filter(|s| custom_pattern(s).is_some())
                .ok_or("invalid custom answer pattern")?;
            question[name] = json!(pattern);
        }
    }
    if let Some(kind) = raw.get("customType") {
        if !matches!(kind.as_str(), Some("integer" | "number")) {
            return Err("unsupported numeric answer type".into());
        }
        question["customType"] = kind.clone();
        for name in ["minimum", "maximum"] {
            if let Some(value) = raw.get(name) {
                if !value.is_number() {
                    return Err("invalid numeric answer bound".into());
                }
                question[name] = value.clone();
            }
        }
    }
    Ok(())
}

pub(in crate::provider_execution) fn normalize_questions(raw: &Value) -> Result<Vec<Value>> {
    let questions = match raw {
        Value::Array(qs) if !qs.is_empty() && qs.len() <= 64 => qs.as_slice(),
        Value::Object(_) | Value::String(_) => std::slice::from_ref(raw),
        _ => return Err("invalid native questions".into()),
    };
    let mut ids = std::collections::HashSet::new();
    let mut normalized = Vec::with_capacity(questions.len());
    for (index, q) in questions.iter().enumerate() {
        if q["isSecret"] == true
            || q["writeOnly"] == true
            || matches!(q["format"].as_str(), Some("password" | "secret" | "token"))
            || q["secret"] == true
            || q["sensitive"] == true
            || matches!(q["type"].as_str(), Some("password" | "secret"))
        {
            return Err("secret question unsupported".into());
        }
        let text = prompt(q)
            .filter(|s| !s.trim().is_empty() && s.len() <= 8192)
            .ok_or("missing native question")?;
        let id = ["id", "questionId", "name", "key"]
            .iter()
            .find_map(|key| q[*key].as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("q{index}"));
        if id.trim().is_empty() || id.len() > 256 || !ids.insert(id.clone()) {
            return Err("ambiguous question id".into());
        }
        let options = match &q["options"] {
            Value::Null => Vec::new(),
            Value::Array(options) if options.len() <= 128 => options
                .iter()
                .map(normalize_option)
                .collect::<Result<Vec<_>>>()?,
            _ => return Err("invalid native options".into()),
        };
        let header = q["header"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(text);
        let mut question = json!({"id":id,"header":header,"question":text,
            "required":q["required"] != false,"options":options,
            "multiSelect":flag(q, &["multiSelect", "multiple", "allowMultiple"])?.unwrap_or_default()});
        apply_constraints(q, &mut question)?;
        let default = q
            .get("initialValue")
            .or_else(|| q.get("defaultValue"))
            .or_else(|| q.get("default"))
            .or_else(|| q.get("prefill"));
        if let Some(initial) = q.get("initialAnswer").or(default.filter(|v| v.is_string())) {
            question["initialAnswer"] = json!(initial.as_str().ok_or("invalid initial answer")?);
        }
        if let Some(initial) = q.get("initialAnswers").or(default.filter(|v| v.is_array())) {
            if !initial
                .as_array()
                .is_some_and(|a| a.iter().all(Value::is_string))
            {
                return Err("invalid initial answers".into());
            }
            question["initialAnswers"] = initial.clone();
        }
        normalized.push(question);
    }
    Ok(normalized)
}

pub(in crate::provider_execution) struct Answers {
    pub ordered: Vec<Vec<String>>,
    pub fields: Value,
}

pub(in crate::provider_execution) async fn ask(
    job: &Job,
    state: &mut Turn<'_>,
    raw: &Value,
) -> Result<Option<Answers>> {
    ask_normalized(job, state, normalize_questions(raw)?).await
}

// An asynchronous message can outlive the provider turn. Never hold up its stream.
pub(in crate::provider_execution) async fn ask_message(
    job: &Job,
    state: &mut Turn<'_>,
    raw: &Value,
) -> Result {
    publish(job, state, normalize_questions(raw)?, true).await?;
    Ok(())
}

pub(in crate::provider_execution) async fn ask_normalized(
    job: &Job,
    state: &mut Turn<'_>,
    questions: Vec<Value>,
) -> Result<Option<Answers>> {
    publish(job, state, questions, job.driver == "cursor").await
}

async fn publish(
    job: &Job,
    state: &mut Turn<'_>,
    questions: Vec<Value>,
    message: bool,
) -> Result<Option<Answers>> {
    if *job.cancel.borrow() {
        return Err(ProviderExecError::Interrupted);
    }
    state.mark_meaningful_progress();
    let sink = state.sink;
    let rid = job.run["id"].as_str().ok_or("missing run")?;
    let rx = sink.subscribe_thread(&job.thread);
    let (now, ordinal): (String,i64) = sink.kernel().read(|db|Ok(db.query_row(
        "SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now'),
           (SELECT coalesce(max(ordinal),-1)+1 FROM orchestration_v2_projection_turn_items WHERE thread_id=?1)
         FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2 AND status='running'
         AND json_extract(payload_json,'$.activeAttemptId')=?3",
        (&job.thread,rid,job.attempt["id"].as_str()),|r|Ok((r.get(0)?,r.get(1)?)))?))
        .map_err(|_| "inactive question")?;
    let id = format!("native-input:{:032x}", rand::random::<u128>());
    let node_id = format!("node:{id}");
    let session = format!("live:{id}");
    let capability = if message {
        json!({"type":"message"})
    } else {
        json!({"type":"live","providerSessionId":session})
    };
    let mut node = job.node.clone();
    node["id"] = json!(node_id);
    node["parentNodeId"] = job.node["id"].clone();
    node["kind"] = json!("user_input_request");
    node["runtimeRequestId"] = json!(id);
    node["status"] = json!("waiting");
    node["startedAt"] = json!(now);
    node["countsForRun"] = json!(!message);
    node["providerTurnId"] = json!(state.local_turn_id());
    let req = json!({"id":id,"nodeId":node_id,"providerTurnId":state.local_turn_id(),
        "nativeRequestRef":null,"kind":"user_input","status":"pending","responseCapability":capability,
        "createdAt":now,"resolvedAt":null});
    let mut item = json!({"id":format!("item:{id}"),"nodeId":node_id,"threadId":job.thread,"runId":rid,
        "type":"user_input_request","requestId":id,"questions":questions,"status":"waiting",
        "providerThreadId":job.run["providerThreadId"],"providerTurnId":state.local_turn_id(),
        "nativeItemRef":null,"parentItemId":null,"ordinal":ordinal,"title":null,
        "startedAt":now,"updatedAt":now,"completedAt":null});
    if message {
        item["responseMode"] = json!("message");
    }
    let (waiting, barrier_threads) = if message {
        // Message-only adapters release the turn immediately.
        (Vec::new(), Vec::new())
    } else {
        state.pending_approval = Some(id.clone());
        super::super::parent_wake::waiting_events(sink, job, &id, &now)?
    };
    let mut events: Vec<OrchestrationDomainEvent> = [
        ("node.updated", node),
        ("runtime-request.updated", req),
        ("turn-item.updated", item),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (ty, payload))| OrchestrationDomainEvent {
        base: EventBase {
            id: format!("evt:{id}:{i}"),
            thread_id: job.thread.clone(),
            run_id: Some(rid.into()),
            node_id: Some(node_id.clone()),
            driver: Some(job.driver.clone()),
            provider_instance_id: job.run["providerInstanceId"].as_str().map(str::to_owned),
            raw_event_id: None,
            occurred_at: now.clone(),
        },
        event_type: ty.into(),
        payload,
    })
    .collect();
    events.extend(waiting);
    sink.commit_command(crate::CommitCommandInput {
        command_id: id.clone(),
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
    .await
    .map_err(|_| "cannot publish question")?;
    if message {
        super::super::parent_wake::notify(sink, job, &id)?;
        return Ok(None);
    }
    let response = super::super::parent_wake::wait_for_input(state, job, &id, rx).await?;
    state.pending_approval = None;
    if response["nodeId"] != node_id
        || response["kind"] != "user_input"
        || response["responseCapability"]["type"] != "live"
        || response["responseCapability"]["providerSessionId"] != session
    {
        return Err(ProviderExecError::Interrupted);
    }
    // Dismissal also enqueues a response. Consume it before returning cancellation.
    let tid = job.thread.clone();
    // The public projection deliberately omits provider-only attachment paths.
    let payload = sink.kernel().submit_write(move |db| {
        Ok(db.query_row(
            "UPDATE orchestration_v2_effect_outbox SET status='succeeded',attempt_count=1,
               completed_at=CAST(unixepoch('subsec')*1000 AS INTEGER),updated_at=CAST(unixepoch('subsec')*1000 AS INTEGER)
             WHERE thread_id=?1 AND effect_type='runtime-request.respond' AND status='pending'
               AND json_extract(payload_json,'$.providerSessionId')=?2 AND json_extract(payload_json,'$.requestId')=?3
             RETURNING payload_json",
            (tid, session, id),
            |row| row.get::<_, String>(0),
        ).optional()?)
    }).map_err(|_| "cannot receive native answers")?;
    sink.wake_outbox();
    let Some(payload) = payload.filter(|_| !*job.cancel.borrow()) else {
        return Err(ProviderExecError::Interrupted);
    };
    let payload: Value = serde_json::from_str(&payload).map_err(|_| "invalid native response")?;
    if matches!(payload["decision"].as_str(), Some("cancel" | "decline")) {
        return Ok(None);
    }
    answers(&questions, &payload["answers"]).map(Some)
}

fn answers(questions: &[Value], response: &Value) -> Result<Answers> {
    let mut fields = json!({});
    let mut ordered = Vec::new();
    for q in questions {
        let key = q["id"].as_str().ok_or("missing question id")?;
        let values: Vec<_> = match &response[key] {
            Value::Array(v) => v
                .iter()
                .map(|v| v.as_str().map(str::to_owned).ok_or("invalid native answer"))
                .collect::<std::result::Result<_, _>>()?,
            Value::String(s) => vec![s.clone()],
            Value::Null => vec![],
            _ => return Err("invalid native answer".into()),
        };
        if values.is_empty() && q["required"] == true {
            return Err("missing required response".into());
        }
        if q["multiSelect"] != true && values.len() > 1 {
            return Err("multiple answers to single question".into());
        }
        if q["allowCustomAnswer"] == false
            && values.iter().any(|value| {
                !q["options"].as_array().into_iter().flatten().any(|option| {
                    option["value"]
                        .as_str()
                        .or_else(|| option["label"].as_str())
                        == Some(value.as_str())
                })
            })
        {
            return Err("answer was not offered".into());
        }
        fields[key] = if q["multiSelect"] == true {
            json!(values)
        } else {
            json!(values.first())
        };
        ordered.push(values);
    }
    Ok(Answers { ordered, fields })
}

// The response transaction authenticates live sessions via this projection.
pub(crate) fn project(
    db: &rusqlite::Connection,
    e: &OrchestrationDomainEvent,
) -> std::result::Result<(), coop_sqlite::SqliteError> {
    let p = &e.payload;
    let Some(sid) = p["responseCapability"]["providerSessionId"].as_str() else {
        return Ok(());
    };
    let Some(id) = p["id"].as_str() else {
        return Ok(());
    };
    if p["responseCapability"]["type"] != "live"
        || !(id.starts_with("native-input:") || id.starts_with("codex-request:"))
        || sid.strip_prefix("live:") != Some(id)
    {
        return Ok(());
    }
    let tid = &e.base.thread_id;
    if p["status"] == "pending" {
        if e.base.driver.is_none() || e.base.provider_instance_id.is_none() {
            return Ok(());
        }
        let driver = e.base.driver.as_deref();
        let instance = e.base.provider_instance_id.as_deref();
        let data = json!({"id":sid,"threadId":tid,"driver":driver,"providerInstanceId":instance,
            "status":"running","updatedAt":e.base.occurred_at});
        db.execute("INSERT INTO orchestration_v2_projection_provider_sessions
            (provider_session_id,thread_id,provider,status,updated_at,payload_json,driver,provider_instance_id)
            VALUES (?1,?2,?3,'running',?4,?5,?6,?3) ON CONFLICT(provider_session_id) DO NOTHING",
            (sid,tid,instance,&e.base.occurred_at,data.to_string(),driver))?;
    } else {
        db.execute("DELETE FROM orchestration_v2_projection_provider_sessions WHERE thread_id=?1 AND provider_session_id=?2",
            (tid,sid))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
