//! Expose scoped project and thread reads through registered MCP tools.
use super::*;
use crate::{auth_schema::format_unix_secs_rfc3339, unix_now_secs};

pub(super) fn register(install: &impl Fn(&str, Value, &[&str])) {
    let id = json!({"type":"string","minLength":1});
    let cursor = json!({"type":"integer","minimum":0});
    let limit = json!({"type":"integer","minimum":1,"maximum":100});
    install(
        "coop_project_list",
        json!({"cursor":cursor,"limit":limit}),
        &[],
    );
    install("coop_project_read", json!({"projectId":id}), &["projectId"]);
    install(
        "coop_thread_list",
        json!({
            "projectId":id,"allProjects":{"type":"boolean"},"cursor":cursor,"limit":limit,
            "statuses":{"type":"array","maxItems":10,"items":{"type":"string"}},
            "titleContains":{"type":"string","maxLength":256},"includeSubagents":{"type":"boolean"},
            "settled":{"type":"boolean"},"snoozed":{"type":"boolean"}
        }),
        &[],
    );
    install(
        "coop_thread_search",
        json!({"projectId":id,"query":{"type":"string","minLength":2,"maxLength":200},
        "limit":{"type":"integer","minimum":1,"maximum":50}}),
        &["query"],
    );
    install(
        "coop_thread_read",
        json!({
            "threadId":id,"limit":limit,"itemId":id,"textOffset":cursor,
            "afterPosition":{"type":"integer","minimum":-1},"beforePosition":cursor,
            "runLimit":{"type":"integer","minimum":1,"maximum":50},
            "maxCharsPerItem":{"type":"integer","minimum":1,"maximum":20000},
            "view":{"type":"string","enum":["messages","activity","transcript"]}
        }),
        &["threadId"],
    );
}

pub(super) fn caller<'a>(
    snapshot: &'a Value,
    scope: &McpInvocationScope,
) -> Result<Option<&'a Value>, McpError> {
    let Some(thread) = &scope.thread else {
        return Ok(None);
    };
    let row = array(snapshot, "threads")?
        .iter()
        .find(|row| row["id"] == thread.thread_id)
        .ok_or_else(denied)?;
    Ok(Some(row))
}

fn array<'a>(data: &'a Value, key: &str) -> Result<&'a [Value], McpError> {
    data[key]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| invalid("Data unavailable."))
}

fn number(args: &Value, key: &str, default: usize, max: usize) -> usize {
    args[key]
        .as_u64()
        .map_or(default, |v| v.min(max as u64) as usize)
}

fn page(args: &Value, len: usize, default: usize) -> (std::ops::Range<usize>, Option<usize>) {
    let start = number(args, "cursor", 0, len);
    let end = (start + number(args, "limit", default, 100)).min(len);
    (start..end, (end < len).then_some(end))
}

impl Services {
    pub(super) async fn read(
        &self,
        scope: &McpInvocationScope,
        name: &str,
        args: &Value,
    ) -> ResultValue {
        let snapshot = self.snapshot(scope).await?;
        let projects = array(&snapshot, "projects")?;
        match name {
            "coop_project_list" => {
                let (range, next) = page(args, projects.len(), 20);
                return Ok(json!({"projects":projects[range],"nextCursor":next}));
            }
            "coop_project_read" => {
                return projects
                    .iter()
                    .find(|p| p["id"] == args["projectId"])
                    .cloned()
                    .ok_or_else(|| invalid("Project not found."));
            }
            _ => {}
        }
        let parent = caller(&snapshot, scope)?;
        let current = parent.map(|p| &p["id"]);
        let project = args["projectId"]
            .as_str()
            .or_else(|| parent.and_then(|p| p["projectId"].as_str()));
        match name {
            "coop_thread_list" => {
                let selected = if args["allProjects"] == true {
                    None
                } else {
                    Some(
                        project
                            .filter(|id| projects.iter().any(|p| p["id"] == *id))
                            .ok_or_else(|| invalid("Provide a valid projectId or allProjects."))?,
                    )
                };
                let title = args["titleContains"]
                    .as_str()
                    .unwrap_or("")
                    .trim()
                    .to_lowercase();
                let now = format_unix_secs_rfc3339(unix_now_secs());
                let rows: Vec<_> = array(&snapshot, "threads")?
                    .iter()
                    .filter(|t| {
                        selected.is_none_or(|p| t["projectId"] == p)
                            && (args["includeSubagents"] != false
                                || t["lineage"]["relationshipToParent"] != "subagent")
                            && args["statuses"]
                                .as_array()
                                .is_none_or(|a| a.is_empty() || a.contains(&t["status"]))
                            && args["settled"].as_bool().is_none_or(|v| v == settled(t))
                            && args["snoozed"]
                                .as_bool()
                                .is_none_or(|v| v == snoozed(t, &now))
                            && (title.is_empty()
                                || t["title"]
                                    .as_str()
                                    .is_some_and(|s| s.to_lowercase().contains(&title)))
                    })
                    .collect();
                let (range, next) = page(args, rows.len(), 10);
                let threads: Vec<_> = rows[range].iter().map(|t| summary(t, &now)).collect();
                Ok(
                    json!({"projectId":selected,"currentThreadId":current,"threads":threads,"total":rows.len(),"nextCursor":next}),
                )
            }
            "coop_thread_search" => {
                let q = args["query"].as_str().unwrap_or("").trim();
                if !(2..=200).contains(&q.chars().count()) {
                    return Err(invalid("Invalid query length."));
                }
                let result=self.rpc(scope,"orchestration.searchThreads",json!({
                    "query":q,"limit":number(args,"limit",20,50),"projectIds":project.into_iter().collect::<Vec<_>>()
                })).await?;
                let threads = array(&result, "threads")?;
                let matches:Vec<_>=array(&result,"matches")?.iter().filter_map(|m|{
                    let t=threads.iter().find(|t|t["id"]==m["threadId"] && t["projectId"]==m["projectId"])?;
                    if project.is_some_and(|p|t["projectId"]!=p){return None;}
                    let mut out=json!({"threadId":t["id"],"projectId":t["projectId"],"title":t["title"],"snippet":m["snippet"],"source":"title"});
                    if m.get("messageId").is_some() {
                        out["source"]=m["source"].clone();
                        out["messageCreatedAt"]=m["messageCreatedAt"].clone();
                    }
                    Some(out)
                }).collect();
                Ok(json!({"currentThreadId":current,"matches":matches}))
            }
            "coop_thread_read" => {
                let projection = self
                    .rpc(
                        scope,
                        "orchestration.getThreadProjection",
                        json!({"threadId":args["threadId"]}),
                    )
                    .await?;
                let shell = array(&snapshot, "threads")?
                    .iter()
                    .find(|t| t["id"] == args["threadId"]);
                thread_read(&projection, shell, args, parent.is_some())
            }
            _ => Err(denied()),
        }
    }
}

fn settled(t: &Value) -> bool {
    t["settledOverride"]
        .as_bool()
        .unwrap_or_else(|| !t["settledAt"].is_null())
}

fn snoozed(t: &Value, now: &str) -> bool {
    t["snoozedUntil"].as_str().is_some_and(|s| s > now)
}

fn summary(t: &Value, now: &str) -> Value {
    json!({
        "threadId":t["id"],"projectId":t["projectId"],"title":t["title"],"createdBy":t["createdBy"],
        "creationSource":t["creationSource"],"status":t["status"],"latestRunId":t["latestRunId"],
        "providerInstanceId":t["providerInstanceId"],"model":t["modelSelection"]["model"],
        "runtimeMode":t["runtimeMode"],"interactionMode":t["interactionMode"],
        "linkedPullRequest":t["linkedPullRequest"],"settled":settled(t),"settledAt":t["settledAt"],
        "snoozed":snoozed(t,now),"snoozedUntil":t["snoozedUntil"],
        "parentThreadId":t["lineage"]["parentThreadId"],"relationshipToParent":t["lineage"]["relationshipToParent"],
        "itemCount":t["visibleItemCount"],"createdAt":t["createdAt"],"updatedAt":t["updatedAt"]
    })
}

fn thread_read(p: &Value, shell: Option<&Value>, args: &Value, provider: bool) -> ResultValue {
    let t = &p["thread"];
    if t["id"] != args["threadId"] || !t["deletedAt"].is_null() {
        return Err(denied());
    }
    let runs = array(p, "runs")?;
    let mut recent: Vec<_> = runs.iter().collect();
    recent.sort_by_key(|r| std::cmp::Reverse(r["ordinal"].as_u64()));
    let latest = recent.first();
    let mut detail = summary(
        shell.unwrap_or(t),
        &format_unix_secs_rfc3339(unix_now_secs()),
    );
    if shell.is_none() {
        detail["status"] = json!(latest.and_then(|r| r["status"].as_str()).unwrap_or("idle"));
        detail["latestRunId"] = json!(latest.map(|r| &r["id"]));
    }
    for key in ["branch", "worktreePath", "titleRegeneration"] {
        detail[key] = t[key].clone();
    }
    detail["runCount"] = json!(runs.len());
    detail["archived"] = json!(!t["archivedAt"].is_null());
    detail["pendingRequestCount"] = json!(
        array(p, "runtimeRequests")?
            .iter()
            .filter(|r| r["status"] == "pending")
            .count()
    );
    let recent_runs:Vec<_>=recent.into_iter().take(number(args,"runLimit",10,50)).map(|r|json!({
        "runId":r["id"],"ordinal":r["ordinal"],"status":r["status"],"providerInstanceId":r["providerInstanceId"],
        "model":r["modelSelection"]["model"],"requestedAt":r["requestedAt"],"startedAt":r["startedAt"],"completedAt":r["completedAt"]
    })).collect();
    let view = args["view"].as_str().unwrap_or("messages");
    let view = if view == "transcript" { "messages" } else { view };
    let after = args["afterPosition"].as_i64().unwrap_or(-1);
    let before = args["beforePosition"].as_i64().unwrap_or(i64::MAX);
    if !matches!(view, "messages" | "activity")
        || (args.get("afterPosition").is_some() && args.get("beforePosition").is_some())
    {
        return Err(invalid("Invalid view or cursor."));
    }
    let visible = array(p, "visibleTurnItems")?;
    detail["itemCount"] = json!(visible.len());
    let rows: Vec<_> = visible
        .iter()
        .filter(|v| {
            let item = &v["item"];
            (view == "activity"
                || matches!(
                    item["type"].as_str(),
                    Some("user_message" | "assistant_message")
                ))
                && args.get("itemId").is_none_or(|id| id == &item["id"])
        })
        .collect();
    let start = rows.partition_point(|r| r["position"].as_i64().unwrap_or(-1) <= after);
    let end = rows.partition_point(|r| r["position"].as_i64().unwrap_or(-1) < before);
    let limit = number(args, "limit", 10, 100);
    let backward = args.get("beforePosition").is_some()
        || (provider && args.get("afterPosition").is_none());
    let (lo, hi) = if backward {
        (start.max(end.saturating_sub(limit)), end)
    } else {
        (start, end.min(start + limit))
    };
    let max = number(args, "maxCharsPerItem", 500, 20000);
    let offset = if args.get("itemId").is_some() {
        number(args, "textOffset", 0, usize::MAX)
    } else {
        0
    };
    let page = rows.get(lo..hi).ok_or_else(|| invalid("Invalid page."))?;
    const MAX_TOTAL_CHARS: usize = 24_000;
    let mut result = json!({"thread":detail,"recentRuns":recent_runs,"items":[],
        "hasMore":false,"nextPosition":null,"earlierPosition":null});
    // Reserve both signed 64-bit cursors before charging serialized item metadata.
    let mut remaining = MAX_TOTAL_CHARS.saturating_sub(result.to_string().chars().count() + 40);
    let mut items = Vec::new();
    for index in 0..page.len() {
        let row = page[if backward { page.len() - index - 1 } else { index }];
        let i = &row["item"];
        let raw = i["text"].as_str().or_else(|| i["markdown"].as_str());
        let mut item = json!({
            "position":row["position"],"visibility":row["visibility"],"sourceThreadId":row["sourceThreadId"],
            "itemId":i["id"],"runId":i["runId"],"messageId":i["messageId"],"createdBy":i["createdBy"],
            "creationSource":i["creationSource"],"type":i["type"],"status":i["status"],"title":i["title"],
            "text":null,"textTruncated":false,"nextTextOffset":null,"updatedAt":i["updatedAt"]
        });
        let overhead = item.to_string().chars().count() + 21;
        if remaining < overhead + 6 {
            if items.is_empty() {
                return Err(invalid("Thread metadata exceeds page budget."));
            }
            break;
        }
        if let Some(raw) = raw {
            let mut room = remaining - overhead;
            let mut text = String::new();
            for (taken, ch) in raw.chars().skip(offset).enumerate() {
                let cost = match ch {
                    '"' | '\\' => 2,
                    c if c.is_ascii_control() => 6,
                    _ => 1,
                };
                if taken == max || cost > room {
                    item["textTruncated"] = json!(true);
                    item["nextTextOffset"] = json!(offset + taken);
                    break;
                }
                text.push(ch);
                room -= cost;
            }
            item["text"] = Value::String(text);
        }
        remaining = remaining.saturating_sub(item.to_string().chars().count() + 1);
        items.push(item);
    }
    if backward {
        items.reverse();
    }
    let earlier = if backward { hi - items.len() } else { lo };
    let more = earlier + items.len() < rows.len();
    result["hasMore"] = json!(more);
    if more && let Some(last) = items.last() {
        result["nextPosition"] = last["position"].clone();
    }
    if earlier > 0 && let Some(first) = items.first() {
        result["earlierPosition"] = first["position"].clone();
    }
    result["items"] = Value::Array(items);
    Ok(result)
}

#[cfg(test)]
#[test]
fn transcript_pages_charge_escaped_text_and_resume_both_directions() -> Result<(), McpError> {
    let rows = (0..5).map(|n| json!({"position":n,"item":{
        "type":"assistant_message","id":n.to_string(),"text":"😀\"".repeat(12000)
    }})).collect::<Vec<_>>();
    let p = json!({"thread":{"id":"t"},"runs":[],"runtimeRequests":[],"visibleTurnItems":rows});
    let mut args = json!({"threadId":"t","view":"transcript","maxCharsPerItem":20000});
    let first = thread_read(&p, None, &args, false)?;
    assert!(first.to_string().chars().count() <= 24000);
    assert_eq!(first["nextPosition"], 0);
    let item = &first["items"][0];
    let head = item["text"].as_str().unwrap_or_default();
    assert_eq!(item["nextTextOffset"], head.chars().count());
    let last = thread_read(&p, None, &args, true)?;
    assert_eq!(last["earlierPosition"], 4);
    args["afterPosition"] = first["nextPosition"].clone();
    let second = thread_read(&p, None, &args, false)?;
    assert_eq!(second["items"][0]["position"], 1);
    args = json!({"threadId":"t","itemId":"0","maxCharsPerItem":20000,
        "textOffset":item["nextTextOffset"]});
    let rest = thread_read(&p, None, &args, false)?;
    let tail = rest["items"][0]["text"].as_str().unwrap_or_default();
    assert_eq!(format!("{head}{tail}"), "😀\"".repeat(12000));
    Ok(())
}
