use super::*;
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_server_runtime::CommitCommandInput;
use std::collections::HashMap;

// Keep two simultaneous merges from reading the same baseline before either commits.
static UPDATES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn text_key(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn steps(previous: &Value, args: &Value) -> Result<Vec<Value>, McpError> {
    let mut merged = if args["mode"] == "merge" {
        previous["steps"].as_array().cloned().unwrap_or_default()
    } else {
        Vec::new()
    };
    let merge = !merged.is_empty();
    let mut ids = HashMap::new();
    let mut labels = HashMap::new();
    for (i, s) in merged.iter().enumerate() {
        ids.insert(required(s, "id")?.to_owned(), i);
        labels.entry(text_key(required(s, "text")?)).or_insert(i);
    }
    let mut next = merged.len() + 1;
    let incoming = args["steps"]
        .as_array()
        .filter(|steps| !steps.is_empty())
        .ok_or_else(|| invalid("Expected plan steps."))?;
    for (idx, step) in incoming.iter().enumerate() {
        let text = required(step, "title")?.trim();
        let label = text_key(text);
        let status = match required(step, "status")? {
            "in_progress" => "running",
            s @ ("pending" | "completed" | "failed") => s,
            _ => return Err(invalid("Invalid step status.")),
        };
        let explicit = step["id"].as_str().map(str::trim).filter(|s| !s.is_empty());
        let matched = explicit
            .and_then(|id| ids.get(id))
            .or_else(|| labels.get(&label))
            .copied();
        if merge && let Some(i) = matched {
            let old = text_key(required(&merged[i], "text")?);
            if labels.get(&old) == Some(&i) {
                labels.remove(&old);
            }
            labels.entry(label).or_insert(i);
            merged[i]["text"] = json!(text);
            merged[i]["status"] = json!(status);
        } else {
            let mut id = explicit.map_or_else(|| (idx + 1).to_string(), str::to_owned);
            if explicit.is_some() && ids.contains_key(&id) {
                return Err(invalid("Duplicate step id."));
            }
            while ids.contains_key(&id) {
                id = next.to_string();
                next += 1;
            }
            labels.entry(label).or_insert(merged.len());
            ids.insert(id.clone(), merged.len());
            merged.push(json!({"id":id,"text":text,"status":status}));
        }
    }
    Ok(merged)
}

fn durations(
    shell: &ShellStore,
    previous: &Value,
    steps: &mut [Value],
    now: &str,
) -> Result<(), McpError> {
    let prior: HashMap<_, _> = previous["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| Some((s["id"].as_str()?, s)))
        .collect();
    let lookup = |s: &Value| {
        prior
            .get(s["id"].as_str()?)
            .copied()
            .filter(|p| p["text"] == s["text"])
    };
    let terminal = |s: &Value| matches!(s["status"].as_str(), Some("completed" | "failed"));
    let changed = steps
        .iter()
        .any(|s| terminal(s) && lookup(s).is_none_or(|p| p["status"] != s["status"]));
    shell
        .sqlite()
        .read(|db| {
            let mut elapsed =
                db.prepare("SELECT round((unixepoch(?1,'subsec')-unixepoch(?2,'subsec'))*1000)")?;
            let mut consumed = false;
            for s in steps {
                let old = lookup(s);
                let same = old.is_some_and(|p| p["status"] == s["status"]);
                let anchor = old.and_then(|p| p["durationAnchorAt"].as_str());
                if let Some(obj) = s.as_object_mut() {
                    obj.remove("durationAnchorAt");
                    obj.remove("durationMs");
                }
                if !terminal(s) {
                    let keep = same && (s["status"] == "running" || !changed);
                    s["durationAnchorAt"] = json!(anchor.filter(|_| keep).unwrap_or(now));
                } else if same {
                    if let Some(old) = old {
                        for key in ["durationAnchorAt", "durationMs"] {
                            if let Some(v) = old.get(key) {
                                s[key] = v.clone()
                            }
                        }
                    }
                } else {
                    let running = old.is_some_and(|p| p["status"] == "running");
                    if let Some(anchor) = anchor.filter(|_| running || !consumed) {
                        let ms = elapsed
                            .query_row([now, anchor], |r| r.get::<_, Option<f64>>(0))?
                            .unwrap_or_default() as i64;
                        if ms > 0 {
                            s["durationMs"] = json!(ms)
                        }
                        if running {
                            s["durationAnchorAt"] = json!(anchor)
                        }
                    }
                    consumed = true;
                }
            }
            Ok(())
        })
        .map_err(|_| invalid("Could not time plan steps."))
}

struct Baseline {
    plan: Value,
    item: Value,
    next_ordinal: i64,
    now: String,
}

const BASELINE: &str = "SELECT p.payload_json,i.payload_json
       FROM orchestration_v2_projection_plans p
       JOIN orchestration_v2_projection_runs r ON p.thread_id=r.thread_id AND p.run_id=r.run_id
       LEFT JOIN orchestration_v2_projection_turn_items i ON i.thread_id=p.thread_id AND i.run_id=p.run_id
           AND i.node_id=p.node_id AND i.type='todo_list' AND json_extract(i.payload_json,'$.planId')=p.plan_id
       WHERE p.thread_id=?1 AND p.kind='todo_list' AND p.status<>'superseded' AND r.status<>'rolled_back'
         AND p.plan_id=json_extract(p.payload_json,'$.id')
         AND p.node_id=json_extract(p.payload_json,'$.nodeId')
         AND p.run_id=json_extract(p.payload_json,'$.runId')
         AND (i.turn_item_id IS NULL OR i.turn_item_id=json_extract(i.payload_json,'$.id'))
         AND EXISTS (SELECT 1 FROM orchestration_v2_projection_nodes n
            WHERE n.thread_id=p.thread_id AND n.run_id=p.run_id AND n.node_id=p.node_id AND n.kind='todo_list')
         AND (p.run_id=?2 OR (?3 AND r.ordinal<?4 AND r.ordinal>=(
           SELECT coalesce(max(ordinal),0) FROM orchestration_v2_projection_runs
            WHERE thread_id=?1 AND ordinal<=?4 AND json_extract(payload_json,'$.freshContext')=1
              AND status NOT IN ('queued','rolled_back')
              AND NOT (status='cancelled' AND json_extract(payload_json,'$.startedAt') IS NULL)
         )))
       ORDER BY r.ordinal DESC, json_extract(i.payload_json,'$.nativeItemRef.nativeId') GLOB 'mcp:task_plan:*' DESC,
                i.ordinal DESC,p.plan_id DESC LIMIT 1";

const ORDINAL: &str = "SELECT coalesce(max(ordinal),0)+1,strftime('%Y-%m-%dT%H:%M:%fZ','now')
       FROM orchestration_v2_projection_turn_items WHERE thread_id=?1 AND run_id=?2";

fn baseline(shell: &ShellStore, run: &Value, merge: bool) -> Result<Baseline, McpError> {
    let tid = required(run, "threadId")?;
    let rid = required(run, "id")?;
    let (data, next_ordinal, now) = shell
        .sqlite()
        .read(|db| {
            let data = db
                .query_row(
                    BASELINE,
                    rusqlite::params![tid, rid, merge, run["ordinal"].as_i64()],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
                )
                .optional()?;
            let (ordinal, now) = db.query_row(ORDINAL, [tid, rid], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })?;
            Ok((data, ordinal, now))
        })
        .map_err(|_| invalid("Plan unavailable."))?;
    let mut plan = Value::Null;
    let mut item = Value::Null;
    if let Some((p, i)) = data {
        plan = serde_json::from_str(&p)?;
        if plan["threadId"] != tid {
            return Err(denied());
        }
        if plan["runId"] == rid {
            if let Some(i) = i {
                item = serde_json::from_str(&i)?;
            }
        } else if plan["status"] == "completed"
            || plan["steps"]
                .as_array()
                .is_some_and(|s| s.iter().all(|v| v["status"] == "completed"))
        {
            plan = Value::Null;
        }
    }
    Ok(Baseline {
        plan,
        item,
        next_ordinal,
        now,
    })
}

pub(super) async fn publish(
    shell: &ShellStore,
    caller: &McpThreadScope,
    args: &Value,
) -> ResultValue {
    let _serial = UPDATES.lock().await;
    let run = live_run(shell, caller)?;
    let tid = &caller.thread_id;
    let rid = required(&run, "id")?;
    let Baseline {
        plan: previous,
        item: existing,
        next_ordinal,
        now,
    } = baseline(shell, &run, args["mode"] == "merge")?;
    let mut steps = steps(&previous, args)?;
    durations(shell, &previous, &mut steps, &now)?;
    let complete = steps.iter().all(|s| s["status"] == "completed");
    let current = previous["runId"] == rid;
    let nonce = random_hex(16);
    let id = |old: &Value, key: &str, kind: &str| {
        old[key]
            .as_str()
            .filter(|_| current)
            .map_or_else(|| format!("{kind}:mcp:{nonce}"), str::to_owned)
    };
    let node = id(&previous, "nodeId", "node");
    let plan_id = id(&previous, "id", "plan");
    let driver = run["driver"]
        .as_str()
        .or_else(|| existing["nativeItemRef"]["driver"].as_str())
        .unwrap_or(&caller.provider_instance_id);
    let mut base = json!({"threadId":tid,"runId":rid,"providerThreadId":run["providerThreadId"],
        "providerTurnId":existing["providerTurnId"],"status":if complete {"completed"} else {"running"},
        "nativeItemRef":{"driver":driver,"nativeId":format!("mcp:task_plan:{rid}"),"strength":"weak"},
        "startedAt":existing["startedAt"].as_str().unwrap_or(&now),"completedAt":complete.then_some(&now)});
    let mut plan = json!({"threadId":tid,"runId":rid,"id":plan_id,"nodeId":node,"kind":"todo_list",
        "steps":steps,"status":if complete {"completed"} else {"active"}});
    let mut item = base.clone();
    let root = required(&run, "rootNodeId")?;
    base["id"] = json!(node);
    base["kind"] = json!("todo_list");
    base["rootNodeId"] = json!(root);
    base["parentNodeId"] = json!((root != node).then_some(root));
    base["countsForRun"] = json!(false);
    base["runtimeRequestId"] = Value::Null;
    base["checkpointScopeId"] = Value::Null;
    item["id"] = json!(id(&existing, "id", "item"));
    item["nodeId"] = json!(node);
    item["type"] = json!("todo_list");
    item["planId"] = json!(plan_id);
    item["parentItemId"] = Value::Null;
    item["title"] = Value::Null;
    item["steps"] = json!(steps);
    item["updatedAt"] = json!(now);
    item["ordinal"] = json!(existing["ordinal"].as_i64().unwrap_or(next_ordinal));
    if let Some(value) = previous.get("explanation") {
        plan["explanation"] = value.clone();
        item["explanation"] = value.clone();
    }
    let command_id = format!("mcp:task_plan:{nonce}");
    let events = [
        ("node.updated", base),
        ("plan.updated", plan),
        ("turn-item.updated", item),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (kind, payload))| OrchestrationDomainEvent {
        base: EventBase {
            id: format!("evt:{command_id}:{i}"),
            thread_id: tid.clone(),
            run_id: Some(rid.to_owned()),
            node_id: Some(node.clone()),
            driver: Some(driver.to_owned()),
            provider_instance_id: Some(caller.provider_instance_id.clone()),
            raw_event_id: None,
            occurred_at: now.clone(),
        },
        event_type: kind.into(),
        payload,
    })
    .collect();
    shell
        .event_sink()
        .commit_command(CommitCommandInput {
            command_id,
            command_type: "provider.event".into(),
            aggregate_kind: "thread".into(),
            aggregate_id: tid.clone(),
            occurred_at: now,
            actor_kind: "provider".into(),
            events,
            effects: vec![],
            cancel_outbox: None,
            barrier_threads: vec![],
        })
        .await
        .map_err(|_| invalid("Could not save task plan."))?;
    Ok(json!("ok"))
}
