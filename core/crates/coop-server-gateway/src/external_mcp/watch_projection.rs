//! Resolve the active plan, associated activities and provider identities.
use super::*;
use rusqlite::{Connection, OptionalExtension};

const PLAN_SQL: &str = "SELECT p.run_id, p.payload_json, i.payload_json
    FROM orchestration_v2_projection_plans p
    LEFT JOIN orchestration_v2_projection_runs r ON r.thread_id=p.thread_id AND r.run_id=p.run_id
    LEFT JOIN orchestration_v2_projection_turn_items i ON i.thread_id=p.thread_id AND i.node_id=p.node_id
      AND i.type='todo_list' AND json_extract(i.payload_json,'$.planId')=p.plan_id
    WHERE p.thread_id=?1 AND p.kind='todo_list' AND p.status<>'superseded' AND COALESCE(r.status,'')<>'rolled_back'
      AND COALESCE(r.ordinal,0)>=(SELECT COALESCE(MAX(ordinal),0) FROM orchestration_v2_projection_runs
        WHERE thread_id=?1 AND json_extract(payload_json,'$.freshContext')=1 AND status NOT IN ('queued','rolled_back')
          AND NOT (status='cancelled' AND json_extract(payload_json,'$.startedAt') IS NULL))
    ORDER BY COALESCE(r.ordinal,0) DESC, (json_extract(i.payload_json,'$.nativeItemRef.nativeId') GLOB 'mcp:task_plan:*') DESC,
             COALESCE(i.ordinal,0) DESC, p.rowid DESC LIMIT 1";

const TODO_ITEM_SQL: &str = "SELECT i.run_id, i.payload_json FROM orchestration_v2_projection_turn_items i
    LEFT JOIN orchestration_v2_projection_runs r ON r.thread_id=i.thread_id AND r.run_id=i.run_id
    WHERE i.thread_id=?1 AND i.type='todo_list' AND i.parent_item_id IS NULL AND COALESCE(r.status,'')<>'rolled_back'
      AND COALESCE(r.ordinal,0)>=(SELECT COALESCE(MAX(ordinal),0) FROM orchestration_v2_projection_runs
        WHERE thread_id=?1 AND json_extract(payload_json,'$.freshContext')=1 AND status NOT IN ('queued','rolled_back')
          AND NOT (status='cancelled' AND json_extract(payload_json,'$.startedAt') IS NULL))
      AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_plans p
        WHERE p.thread_id=i.thread_id AND p.plan_id=json_extract(i.payload_json,'$.planId') AND p.status='superseded')
    ORDER BY COALESCE(r.ordinal,0) DESC, i.ordinal DESC, i.rowid DESC LIMIT 1";

const ACTIVITY_SQL: &str = "SELECT type, updated_at, payload_json FROM orchestration_v2_projection_turn_items
    WHERE thread_id=?1 AND (?2 IS NULL OR run_id=?2) AND parent_item_id IS NULL
      AND type IN ('command_execution','dynamic_tool','file_change','file_search','web_search','subagent')
    ORDER BY ordinal DESC, updated_at DESC, rowid DESC LIMIT 64";

// Select only keys before joining child metadata. Show the earliest active tasks first,
// then the newest remaining history in chronological order.
const SUBAGENTS_SQL: &str = "WITH active AS (
      SELECT rowid AS id FROM orchestration_v2_projection_subagents
      WHERE thread_id=?1 AND status IN ('pending','running','waiting')
      ORDER BY COALESCE(started_at,''), subagent_id LIMIT ?2
    ), recent AS (
      SELECT rowid AS id FROM orchestration_v2_projection_subagents
      WHERE thread_id=?1 AND status NOT IN ('pending','running','waiting')
      ORDER BY COALESCE(started_at,'') DESC, subagent_id DESC
      LIMIT (?2 - (SELECT count(*) FROM active))
    ), selected AS (
      SELECT id, 0 AS priority FROM active UNION ALL SELECT id, 1 FROM recent
    )
    SELECT s.payload_json, s.driver, s.provider, s.provider_instance_id,
      ct.default_provider, ct.provider_instance_id, json_extract(ct.payload_json,'$.modelSelection.model'),
      (SELECT json_extract(cr.payload_json,'$.modelSelection.model') FROM orchestration_v2_projection_runs cr
       WHERE cr.thread_id=s.child_thread_id ORDER BY cr.ordinal DESC LIMIT 1)
    FROM selected JOIN orchestration_v2_projection_subagents s ON s.rowid=selected.id
    LEFT JOIN orchestration_v2_projection_threads ct ON ct.thread_id=s.child_thread_id
    ORDER BY selected.priority, COALESCE(s.started_at,''), s.subagent_id";

struct WorkActivity {
    ts: String,
    subtitle: String,
}

struct RawSubagentRow {
    payload: Value,
    col_driver: Option<String>,
    col_provider: Option<String>,
    col_instance: Option<String>,
    child_default_provider: Option<String>,
    child_instance: Option<String>,
    child_thread_model: Option<String>,
    child_run_model: Option<String>,
}

fn parse_json(raw: &str) -> Value {
    serde_json::from_str(raw).unwrap_or(Value::Null)
}

fn non_empty(val: Option<&str>) -> Option<&str> {
    val.map(str::trim).filter(|s| !s.is_empty())
}

fn load_raw_plan(
    conn: &Connection,
    id: &str,
) -> rusqlite::Result<Option<(Option<String>, Vec<Value>)>> {
    if let Some((run_id, plan_raw, item_raw)) = conn
        .query_row(PLAN_SQL, [id], |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })
        .optional()?
    {
        let (plan_val, item_val) = (
            parse_json(&plan_raw),
            item_raw.as_deref().map(parse_json).unwrap_or(Value::Null),
        );
        let steps = plan_val["steps"]
            .as_array()
            .or_else(|| item_val["steps"].as_array())
            .cloned()
            .unwrap_or_default();
        if !steps.is_empty() {
            return Ok(Some((run_id, steps)));
        }
    }
    let Some((run_id, item_raw)) = conn
        .query_row(TODO_ITEM_SQL, [id], |r| {
            Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?))
        })
        .optional()?
    else {
        return Ok(None);
    };
    let steps = parse_json(&item_raw)["steps"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    Ok((!steps.is_empty()).then_some((run_id, steps)))
}

fn load_work_activities(
    conn: &Connection,
    id: &str,
    run_id: Option<&str>,
) -> rusqlite::Result<Vec<WorkActivity>> {
    let mut stmt = conn.prepare(ACTIVITY_SQL)?;
    let mut rows = stmt.query((id, run_id))?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let (kind, updated_at, raw): (String, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
        let payload = parse_json(&raw);
        if let Some(subtitle) = extract_activity_subtitle(&kind, &payload) {
            let ts = non_empty(payload["updatedAt"].as_str())
                .or_else(|| non_empty(payload["startedAt"].as_str()))
                .unwrap_or(&updated_at)
                .to_owned();
            out.push(WorkActivity { ts, subtitle });
        }
    }
    Ok(out)
}

fn load_subagent_rows(conn: &Connection, id: &str) -> rusqlite::Result<Vec<RawSubagentRow>> {
    let mut stmt = conn.prepare(SUBAGENTS_SQL)?;
    stmt.query_map((id, MAX_SUBAGENTS_SUMMARY), |r| {
        Ok(RawSubagentRow {
            payload: parse_json(&r.get::<_, String>(0)?),
            col_driver: r.get(1)?,
            col_provider: r.get(2)?,
            col_instance: r.get(3)?,
            child_default_provider: r.get(4)?,
            child_instance: r.get(5)?,
            child_thread_model: r.get(6)?,
            child_run_model: r.get(7)?,
        })
    })?
    .collect()
}

pub(in crate::external_mcp::tools_watch) fn enrich(
    ctx: &ExternalMcpContext,
    id: &str,
    out: &mut Value,
) -> Result<(), McpError> {
    let (raw_plan, activities, subagent_rows) = ctx
        .shell
        .sqlite()
        .read(|conn| {
            let plan = load_raw_plan(conn, id)?;
            let acts = match &plan {
                Some((run_id, steps)) if !steps.is_empty() => {
                    load_work_activities(conn, id, run_id.as_deref())?
                }
                _ => Vec::new(),
            };
            Ok((plan, acts, load_subagent_rows(conn, id)?))
        })
        .map_err(error)?;
    out["plan"] = match raw_plan {
        Some((_, steps)) if !steps.is_empty() => build_plan_value(&steps, &activities),
        _ => Value::Null,
    };
    out["subagents"] = Value::Array(summarize_enriched_subagents(ctx, subagent_rows));
    Ok(())
}

fn summarize_enriched_subagents(ctx: &ExternalMcpContext, rows: Vec<RawSubagentRow>) -> Vec<Value> {
    let mut settings_cache: Option<Value> = None;
    rows.into_iter().map(|row| {
        let s = &row.payload;
        let instance_id = non_empty(s["providerInstanceId"].as_str())
            .or_else(|| non_empty(row.col_instance.as_deref()))
            .or_else(|| non_empty(row.child_instance.as_deref()))
            .or_else(|| non_empty(row.col_provider.as_deref()))
            .map(str::to_owned);
        let driver = non_empty(s["driver"].as_str())
            .or_else(|| non_empty(row.col_driver.as_deref()))
            .map(str::to_owned)
            .or_else(|| {
                let inst = instance_id.as_deref()?;
                let settings = settings_cache.get_or_insert_with(|| {
                    ctx.state.ws_rpc.dispatcher.settings().map(|st| st.snapshot()).unwrap_or_else(|| {
                        crate::ws_rpc_settings::SettingsStore::open(ctx.shell.home_dir()).snapshot()
                    })
                });
                Some(crate::workspace_roots::resolve_driver_kind(settings, inst))
            })
            .or_else(|| {
                non_empty(row.col_provider.as_deref())
                    .or_else(|| non_empty(row.child_default_provider.as_deref()))
                    .map(str::to_owned)
            });
        let model = non_empty(s["executedModel"].as_str())
            .or_else(|| non_empty(s["model"].as_str()))
            .or_else(|| non_empty(s["modelSelection"]["model"].as_str()))
            .or_else(|| non_empty(row.child_run_model.as_deref()))
            .or_else(|| non_empty(row.child_thread_model.as_deref()))
            .map(str::to_owned);
        json!({
            "id": s["id"], "title": s["title"], "status": s["status"], "origin": s["origin"],
            "driver": driver, "providerInstanceId": instance_id, "model": model,
            "childThreadId": s["childThreadId"], "progress": s["progress"],
            "startedAt": s["startedAt"], "completedAt": s["completedAt"], "updatedAt": s["updatedAt"]
        })
    }).collect()
}

fn normalize_step_status(raw: Option<&str>) -> &'static str {
    match raw.map(str::trim) {
        Some("completed") => "completed",
        Some("running" | "in_progress" | "waiting" | "starting" | "preparing" | "queued") => {
            "in_progress"
        }
        Some("failed" | "cancelled" | "interrupted") => "failed",
        _ => "pending",
    }
}

fn compact_clip(raw: &str, max_chars: usize) -> Option<String> {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    if collapsed.chars().count() <= max_chars {
        return Some(collapsed);
    }
    let prefix: String = collapsed
        .chars()
        .take(max_chars.saturating_sub(3))
        .collect();
    Some(format!("{prefix}..."))
}

fn is_ignored_subtitle_tool(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    let tail = lower.rsplit("__").next().unwrap_or(&lower);
    let base = tail.rsplit(['/', ':', '.']).next().unwrap_or(tail);
    matches!(
        base,
        "task_plan"
            | "todowrite"
            | "update_plan"
            | "update_steps"
            | "taskcreate"
            | "taskupdate"
            | "request_secret"
    )
}

fn extract_activity_subtitle(kind: &str, p: &Value) -> Option<String> {
    let text = match kind {
        "command_execution" => non_empty(p["input"].as_str())
            .or_else(|| non_empty(p["command"].as_str()))
            .or_else(|| non_empty(p["title"].as_str()))?
            .to_owned(),
        "file_change" => non_empty(p["title"].as_str())
            .map(str::to_owned)
            .or_else(|| non_empty(p["fileName"].as_str()).map(|f| format!("Edit {f}")))
            .or_else(|| non_empty(p["changes"][0]["path"].as_str()).map(|f| format!("Edit {f}")))?,
        "file_search" => non_empty(p["pattern"].as_str())
            .map(|q| format!("search: {q}"))
            .or_else(|| non_empty(p["title"].as_str()).map(str::to_owned))?,
        "web_search" => non_empty(p["patterns"][0].as_str())
            .map(|q| format!("web: {q}"))
            .or_else(|| non_empty(p["title"].as_str()).map(str::to_owned))?,
        "subagent" => non_empty(p["title"].as_str())
            .or_else(|| non_empty(p["progress"].as_str()))
            .or_else(|| non_empty(p["prompt"].as_str()))?
            .to_owned(),
        "dynamic_tool" => {
            let raw_tool =
                non_empty(p["toolName"].as_str()).or_else(|| non_empty(p["title"].as_str()))?;
            if is_ignored_subtitle_tool(raw_tool) {
                return None;
            }
            let short = raw_tool.rsplit("__").next().unwrap_or(raw_tool);
            let parsed_input = p["input"].as_str().map(parse_json);
            let input = parsed_input.as_ref().unwrap_or(&p["input"]);
            let detail = [
                "toolSummary",
                "command",
                "path",
                "file_path",
                "filePath",
                "query",
                "pattern",
                "title",
            ]
            .iter()
            .find_map(|k| non_empty(input[*k].as_str()));
            match detail {
                Some(d)
                    if matches!(
                        short.to_ascii_lowercase().as_str(),
                        "bash" | "sh" | "shell" | "exec" | "run_command" | "terminal"
                    ) =>
                {
                    d.to_owned()
                }
                Some(d) => format!("{short}: {d}"),
                None => non_empty(p["title"].as_str()).unwrap_or(short).to_owned(),
            }
        }
        _ => return None,
    };
    compact_clip(&text, MAX_SUBTITLE_CHARS)
}

fn build_plan_value(raw_steps: &[Value], activities: &[WorkActivity]) -> Value {
    let parsed: Vec<(String, &'static str, Option<String>, Option<&str>)> = raw_steps
        .iter()
        .filter_map(|s| {
            let raw_text = non_empty(s["text"].as_str())
                .or_else(|| non_empty(s["step"].as_str()))
                .or_else(|| non_empty(s["title"].as_str()))?;
            let text = truncate_utf8(raw_text, MAX_STEP_TEXT_BYTES).0;
            let status = normalize_step_status(s["status"].as_str());
            let explicit = non_empty(s["subtitle"].as_str())
                .or_else(|| non_empty(s["activeForm"].as_str()))
                .or_else(|| non_empty(s["detail"].as_str()))
                .and_then(|sub| compact_clip(sub, MAX_SUBTITLE_CHARS));
            Some((
                text,
                status,
                explicit,
                non_empty(s["durationAnchorAt"].as_str()),
            ))
        })
        .collect();
    if parsed.is_empty() {
        return Value::Null;
    }
    let any_in_progress = parsed.iter().any(|(_, st, _, _)| *st == "in_progress");
    let (mut completed, mut steps) = (0usize, Vec::with_capacity(parsed.len()));
    for (idx, (text, status, explicit, anchor)) in parsed.iter().enumerate() {
        if *status == "completed" {
            completed += 1;
        }
        let subtitle = explicit.clone().or_else(|| match *status {
            "in_progress" => activities
                .iter()
                .find(|a| anchor.is_none_or(|s| a.ts.as_str() >= s))
                .or_else(|| activities.first())
                .map(|a| a.subtitle.clone()),
            "failed" => activities
                .iter()
                .find(|a| anchor.is_none_or(|s| a.ts.as_str() >= s))
                .or_else(|| (!any_in_progress).then(|| activities.first()).flatten())
                .map(|a| a.subtitle.clone()),
            "completed" => anchor.and_then(|start| {
                let end = parsed[idx + 1..]
                    .iter()
                    .find_map(|(_, _, _, a)| a.filter(|e| *e >= start));
                activities
                    .iter()
                    .find(|a| a.ts.as_str() >= start && end.is_none_or(|e| a.ts.as_str() <= e))
                    .map(|a| a.subtitle.clone())
            }),
            _ => None,
        });
        let mut step = json!({"step": text, "status": status});
        if let Some(sub) = subtitle {
            step["subtitle"] = json!(sub);
        }
        steps.push(step);
    }
    json!({"completed": completed, "total": steps.len(), "steps": steps})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subagent_query_limits_rows_before_enrichment_and_preserves_order() -> rusqlite::Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!(
            "../../../coop-sqlite/src/migrations/tables.sql"
        ))?;
        let insert = |thread: &str, id: &str, status: &str, started: Option<&str>| {
            db.execute(
                "INSERT INTO orchestration_v2_projection_subagents
                 (thread_id,subagent_id,status,started_at,parent_node_id,provider,origin,updated_at,payload_json)
                 VALUES (?1,?2,?3,?4,'root','test','provider_native','now',json_object('id',?2,'status',?3))",
                (thread, id, status, started),
            )
        };
        insert("other", "unrelated", "running", None)?;
        insert("t", "waiting", "waiting", Some("2026-02-01"))?;
        insert("t", "pending", "pending", None)?;
        insert("t", "running", "running", Some("2026-01-01"))?;
        for i in 1..=100 {
            insert(
                "t",
                &format!("done-{i:03}"),
                "completed",
                Some("2025-01-01"),
            )?;
        }
        let rows = load_subagent_rows(&db, "t")?;
        assert_eq!(rows.len(), 50);
        assert_eq!(rows[0].payload["id"], "pending");
        assert_eq!(rows[1].payload["id"], "running");
        assert_eq!(rows[2].payload["id"], "waiting");
        for (i, row) in rows[3..].iter().enumerate() {
            assert_eq!(row.payload["id"], format!("done-{:03}", i + 54));
        }

        for i in 1..=60 {
            insert("t", &format!("active-{i:03}"), "running", None)?;
        }
        let rows = load_subagent_rows(&db, "t")?;
        assert_eq!(rows.len(), 50);
        for (i, row) in rows.iter().enumerate() {
            assert_eq!(row.payload["id"], format!("active-{:03}", i + 1));
        }
        Ok(())
    }

    #[test]
    fn plan_projection_attaches_subtitles_and_budget_preserves_plan() -> Result<(), McpError> {
        let steps = vec![
            json!({"id":"1","text":"Inspect code","status":"completed","durationAnchorAt":"2026-01-01T00:00:01Z"}),
            json!({"id":"2","text":"Run tests","status":"running","durationAnchorAt":"2026-01-01T00:00:05Z"}),
            json!({"id":"3","text":"Report","status":"pending"}),
        ];
        let acts = vec![
            WorkActivity {
                ts: "2026-01-01T00:00:06Z".into(),
                subtitle: "cargo test -p gw".into(),
            },
            WorkActivity {
                ts: "2026-01-01T00:00:02Z".into(),
                subtitle: "Edit src/lib.rs".into(),
            },
        ];
        let plan = build_plan_value(&steps, &acts);
        assert_eq!(plan["completed"], 1);
        assert_eq!(plan["total"], 3);
        assert_eq!(plan["steps"][0]["subtitle"], "Edit src/lib.rs");
        assert_eq!(plan["steps"][1]["status"], "in_progress");
        assert_eq!(plan["steps"][1]["subtitle"], "cargo test -p gw");
        assert!(plan["steps"][2].get("subtitle").is_none());
        let big = "x".repeat(16_000);
        let batch = json!({
            "threads": [
                {"threadId":"t1","plan":plan,"subagents":[{"id":"s1"},{"id":"s2"}],"assistantSummary":{"text":big,"truncated":false},"pendingApprovals":[]},
                {"threadId":"t2","plan":plan,"subagents":[{"id":"s3"}],"assistantSummary":{"text":big,"truncated":false},"pendingApprovals":[]}
            ],
            "sequence": 10, "changed": true, "timedOut": false, "wakeReason": "terminal", "truncated": false
        });
        let trimmed = fit_batch_watch_budget(batch)?;
        assert!(serde_json::to_vec(&trimmed)?.len() <= 29 * 1024);
        let response = crate::external_mcp::render(trimmed.clone())?;
        let text = response["content"][0]["text"]
            .as_str()
            .ok_or_else(|| error("missing text"))?;
        assert_eq!(serde_json::from_str::<Value>(text)?, trimmed);
        assert_eq!(response["structuredContent"], trimmed);
        assert!(serde_json::to_vec(&response)?.len() <= 30 * 1024);
        assert_eq!(trimmed["truncated"], true);
        assert_eq!(trimmed["threads"][0]["plan"]["total"], 3);
        assert_eq!(
            trimmed["threads"][1]["plan"]["steps"][1]["subtitle"],
            "cargo test -p gw"
        );
        Ok(())
    }
}
