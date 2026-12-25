use super::CommitCommandInput;
use crate::event_sink::command::reject;
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_orchestrator::CommandEnvelope;
use coop_sqlite::SqliteError;
use rusqlite::Connection;
use serde_json::{Value, json};

pub(crate) fn handles(kind: &str) -> bool {
    matches!(
        kind,
        "thread.issue.link"
            | "thread.issue.unlink"
            | "thread.pull-request.link"
            | "thread.pull-request.unlink"
            | "thread.pull-request.watch"
            | "thread.pull-request.sync"
            | "thread.pull-request-link.sync"
    )
}

fn same(a: &Value, b: &Value, k: &str) -> bool {
    matches!((a[k].as_str(),b[k].as_str()),(Some(l),Some(r)) if l.trim().eq_ignore_ascii_case(r.trim()))
}

fn matches_pr(a: &Value, b: &Value) -> bool {
    same(a, b, "host") && same(a, b, "repository") && a["number"] == b["number"]
}

fn legacy(data: &Value, now: &str) -> Value {
    let host = data["url"]
        .as_str()
        .and_then(|v| v.split_once("://"))
        .and_then(|(_, v)| v.split(['/', ':']).next())
        .unwrap_or("unknown");
    json!({"host":host.to_lowercase(),"repository":data["repository"].as_str().unwrap_or_default().trim().to_lowercase(),
        "number":data["number"],"url":data["url"],"source":"manual","linkedAt":now,"snapshot":null,"stack":null})
}

fn links(thread: &Value) -> Vec<Value> {
    if let Some(rows) = thread["pullRequests"].as_array() {
        return rows.clone();
    }
    if thread["linkedPullRequest"].is_object() {
        return vec![legacy(
            &thread["linkedPullRequest"],
            "1970-01-01T00:00:00.000Z",
        )];
    }
    Vec::new()
}

fn copy_fields(to: &mut Value, from: &Value, fields: &[&str]) {
    for &k in fields {
        if let Some(v) = from.get(k) {
            to[k] = v.clone();
        }
    }
}

fn take(data: &mut Value, k: &str) -> Option<Value> {
    data.as_object_mut()?.remove(k)
}

fn set_watch(link: &mut Value, fields: &Value, now: &str) {
    if fields["watching"] != true {
        if let Some(old) = take(link, "watch") {
            link["endedWatch"] = old;
        }
        return;
    }
    let ended = take(link, "endedWatch");
    if !link["watch"].is_object() {
        let mut watch = json!({"startedAt":now,"headSha":null,"failedChecks":[],"passed":false,"passedChecks":[],
            "conflicting":false,"remarksThrough":now,"remarkIds":[],"wakes":0});
        if let Some(old) = &ended {
            copy_fields(
                &mut watch,
                old,
                &[
                    "headSha",
                    "failedChecks",
                    "passed",
                    "passedChecks",
                    "conflicting",
                    "rebaseRequired",
                    "awaitingBaseline",
                    "owedChecks",
                    "awaitingApproval",
                    "approvalAnnounced",
                    "checksAwaitedSince",
                ],
            );
        } else {
            watch["awaitingBaseline"] = json!("all");
        }
        if fields["checksPending"].as_bool().unwrap_or_else(|| {
            link["snapshot"]["checksState"] == "pending"
                || ended.is_some_and(|w| w["checksPending"] == true)
        }) {
            watch["checksPending"] = json!(true);
        }
        link["watch"] = watch;
    }
    if fields["until"] == "merged" {
        link["watch"]["until"] = json!("merged");
    }
    if fields["until"] == "checks" {
        take(&mut link["watch"], "until");
    }
}

fn linked(fields: &Value, info: &Value, now: &str) -> Value {
    let mut result = json!({"linkedAt":now,"snapshot":null,"stack":null});
    copy_fields(&mut result, fields, &["host", "repository", "number"]);
    copy_fields(&mut result, info, &["source", "url", "repositoryWebUrl"]);
    result
}

fn update_pr(thread: &mut Value, kind: &str, f: &Value, now: &str) -> bool {
    let mut rows = links(thread);
    let index = rows.iter().position(|v| matches_pr(v, f));
    match kind {
        "thread.pull-request.link" => {
            let link = if let Some(i) = index {
                if rows[i]["source"] != "stack-dismissed"
                    || matches!(f["source"].as_str(), Some("stack" | "stack-dismissed"))
                {
                    return false;
                }
                let mut entry = rows.remove(i);
                copy_fields(&mut entry, f, &["source", "url", "repositoryWebUrl"]);
                entry
            } else {
                linked(f, f, now)
            };
            if f["source"] == "manual"
                && thread["branchPullRequest"].is_object()
                && rows.iter().all(|v| v["source"] == "stack-dismissed")
            {
                let branch = legacy(&thread["branchPullRequest"], now);
                if !matches_pr(&branch, f) && !rows.iter().any(|v| matches_pr(v, &branch)) {
                    rows.insert(0, branch);
                }
            }
            rows.push(link);
        }
        "thread.pull-request.unlink" => {
            let Some(i) = index else { return false };
            if rows[i]["source"] == "stack"
                || rows[i]["stack"].is_object()
                || rows.iter().any(|v| {
                    same(v, f, "host")
                        && same(v, f, "repository")
                        && v["stack"]["layers"]
                            .as_array()
                            .is_some_and(|layers| layers.iter().any(|l| l["number"] == f["number"]))
                })
            {
                rows[i]["source"] = json!("stack-dismissed");
                set_watch(&mut rows[i], &json!({"watching":false}), now);
            } else {
                rows.remove(i);
            }
        }
        "thread.pull-request.watch" => {
            let idx = if let Some(i) = index.filter(|i| rows[*i]["source"] != "stack-dismissed") {
                i
            } else if f["watching"] == true && f["link"].is_object() {
                let mut link = linked(f, &f["link"], now);
                if let Some(i) = index {
                    let old = rows.remove(i);
                    copy_fields(&mut link, &old, &["endedWatch"]);
                    if link.get("repositoryWebUrl").is_none() {
                        copy_fields(&mut link, &old, &["repositoryWebUrl"]);
                    }
                }
                rows.push(link);
                rows.len() - 1
            } else {
                return false;
            };
            let before = rows[idx].clone();
            set_watch(&mut rows[idx], f, now);
            if before == rows[idx] {
                return false;
            }
        }
        _ => return false,
    }
    if kind != "thread.pull-request.watch" {
        let old = legacy(&thread["linkedPullRequest"], now);
        if !rows
            .iter()
            .any(|v| v["source"] != "stack-dismissed" && matches_pr(v, &old))
        {
            thread["linkedPullRequest"] = Value::Null;
        }
    }
    thread["pullRequests"] = Value::Array(rows);
    true
}

fn update_issue(thread: &mut Value, kind: &str, f: &Value, now: &str) -> bool {
    let mut rows = thread["issues"].as_array().cloned().unwrap_or_default();
    let idx = rows.iter().position(|v| {
        v["tracker"] == f["tracker"]
            && same(v, f, "host")
            && same(v, f, "scope")
            && v["key"] == f["key"]
    });
    match (kind, idx) {
        ("thread.issue.link", None) => {
            let mut record = json!({"linkedAt":now});
            copy_fields(
                &mut record,
                f,
                &[
                    "host",
                    "tracker",
                    "scope",
                    "key",
                    "url",
                    "projectId",
                    "displayKey",
                    "title",
                    "source",
                ],
            );
            rows.push(record);
        }
        ("thread.issue.unlink", Some(i)) => {
            rows.remove(i);
        }
        _ => return false,
    }
    thread["issues"] = Value::Array(rows);
    true
}

fn discover(db: &Connection, thread: &mut Value, f: &Value, now: &str) -> Result<(), SqliteError> {
    let expected = &f["expected"];
    let valid:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM projection_projects WHERE project_id=?1 AND workspace_root=?2 AND deleted_at IS NULL)
        AND (?3 IS NULL OR NOT EXISTS(SELECT 1 FROM orchestration_events WHERE aggregate_kind='thread' AND stream_id=?4 AND sequence>?3))",
        (f["projectId"].as_str(),expected["workspaceRoot"].as_str(),f.get("linkedPullRequest").and(f["snapshotSequence"].as_i64()),thread["id"].as_str()),|r|r.get(0))?;
    if !valid
        || !thread["archivedAt"].is_null()
        || thread["projectId"] != f["projectId"]
        || [
            "branch",
            "worktreePath",
            "linkedPullRequest",
            "branchPullRequest",
        ]
        .iter()
        .any(|k| thread[k] != expected[k])
    {
        return Err(reject("thread changed before pull request discovery"));
    }
    thread["branchPullRequest"] = f["branchPullRequest"].clone();
    if let Some(value) = f.get("linkedPullRequest") {
        let mut rows = links(thread);
        let previous = legacy(&thread["linkedPullRequest"], now);
        let mut replacement = legacy(value, now);
        if let Some(old) = rows.iter().find(|v| matches_pr(v, &replacement)) {
            copy_fields(
                &mut replacement,
                old,
                &["repositoryWebUrl", "watch", "endedWatch"],
            );
        }
        rows.retain(|v| !matches_pr(v, &previous) && !matches_pr(v, &replacement));
        rows.push(replacement);
        thread["linkedPullRequest"] = value.clone();
        thread["pullRequests"] = Value::Array(rows);
    }
    Ok(())
}

fn guard_agent(db: &Connection, tid: &str, caller: &Value) -> Result<(), SqliteError> {
    let allowed:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_threads t
        JOIN projection_projects p ON p.project_id=t.project_id
        JOIN orchestration_v2_projection_runs r ON r.thread_id=t.thread_id
        WHERE t.thread_id=?1 AND t.project_id=?2 AND p.workspace_root=?3 AND t.runtime_mode=?4
        AND t.interaction_mode='default' AND t.archived_at IS NULL AND p.archived_at IS NULL AND p.deleted_at IS NULL
        AND COALESCE(t.provider_instance_id,json_extract(t.payload_json,'$.providerInstanceId'),t.default_provider)=?5
        AND COALESCE(r.provider_instance_id,r.provider)=?5 AND r.run_id=?6 AND r.completed_at IS NULL
        AND r.status IN ('preparing','starting','running','waiting'))",
        (tid,caller["project"].as_str(),caller["root"].as_str(),caller["mode"].as_str(),caller["provider"].as_str(),caller["run"].as_str()),|r|r.get(0))?;
    if !allowed {
        return Err(reject("SCM caller no longer active"));
    }
    Ok(())
}

pub(crate) fn apply(
    db: &Connection,
    input: &mut CommitCommandInput,
    cmd: &CommandEnvelope,
    thread: &Value,
) -> Result<(), SqliteError> {
    let kind = cmd.command.command_type.as_str();
    let f = Value::Object(cmd.command.fields.clone());
    let now = &cmd.occurred_at;
    let mut next = thread.clone();
    if let Some(caller) = f.get("_agent") {
        guard_agent(db, &cmd.thread_id, caller)?;
        input.actor_kind = "agent".into();
    }
    let ty = match kind {
        "thread.issue.link" | "thread.issue.unlink" => {
            if update_issue(&mut next, kind, &f, now) {
                next["updatedAt"] = json!(now);
            }
            "thread.issue-synced"
        }
        "thread.pull-request-link.sync" => {
            let Some(mut row) = links(thread).into_iter().find(|v| matches_pr(v, &f)) else {
                return Ok(());
            };
            copy_fields(&mut row, &f, &["snapshot", "stack"]);
            next = row;
            "thread.pull-request-link-updated"
        }
        "thread.pull-request.sync" => {
            discover(db, &mut next, &f, now)?;
            "thread.pull-request-synced"
        }
        "thread.pull-request.link" | "thread.pull-request.unlink" | "thread.pull-request.watch" => {
            if kind == "thread.pull-request.watch" && f["watching"] == true {
                if thread["lineage"]["relationshipToParent"] == "subagent"
                    || thread["settledOverride"] == "settled"
                    || !thread["settledAt"].is_null()
                    || !thread["archivedAt"].is_null()
                {
                    return Err(reject("thread cannot watch pull requests"));
                }
                if f["link"]["source"]=="agent" && db.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items
                    WHERE thread_id=?1 AND type='run_interrupt_request' AND run_id=(SELECT run_id FROM orchestration_v2_projection_runs
                    WHERE thread_id=?1 AND status!='queued' ORDER BY ordinal DESC LIMIT 1))",[&cmd.thread_id],|r|r.get::<_,bool>(0))?{
                    return Err(reject("thread was stopped"));
                }
            }
            if update_pr(&mut next, kind, &f, now) {
                next["updatedAt"] = json!(now);
            }
            "thread.pull-request-synced"
        }
        _ => return Err(reject("invalid thread link command")),
    };
    if f.get("_agent").is_some() && next == *thread {
        return Ok(());
    }
    input.events.push(OrchestrationDomainEvent {
        event_type: ty.into(),
        payload: next,
        base: EventBase {
            id: format!("{}:0", cmd.command_id),
            thread_id: cmd.thread_id.clone(),
            occurred_at: now.clone(),
            provider_instance_id: thread["providerInstanceId"].as_str().map(str::to_owned),
            run_id: f["_agent"]["run"].as_str().map(str::to_owned),
            driver: None,
            node_id: None,
            raw_event_id: None,
        },
    });
    Ok(())
}

pub(crate) fn project(raw: &str, event: &OrchestrationDomainEvent) -> Result<String, SqliteError> {
    let mut thread: Value = serde_json::from_str(raw).map_err(reject)?;
    let p = &event.payload;
    match event.event_type.as_str() {
        "thread.pull-request-link-updated" => {
            let mut rows = links(&thread);
            if let Some(row) = rows.iter_mut().find(|v| matches_pr(v, p)) {
                *row = p.clone();
            }
            thread["pullRequests"] = Value::Array(rows);
        }
        "thread.pull-request-synced" => copy_fields(
            &mut thread,
            p,
            &[
                "pullRequests",
                "linkedPullRequest",
                "branchPullRequest",
                "updatedAt",
            ],
        ),
        "thread.issue-synced" => copy_fields(&mut thread, p, &["issues", "updatedAt"]),
        _ => return Err(reject("invalid link projection event")),
    }
    serde_json::to_string(&thread).map_err(reject)
}
