//! Read visible history keys and hydrate only the requested page.
//! Cursor positions precede conversation filtering. All reads share one SQLite snapshot.

use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};

use super::{HistoryQuery, MAX_TURN_ITEMS_PER_PAGE, PageBudget, ThreadHistoryCursor};

const MAX_FORK_ANCESTOR_DEPTH: usize = 8;

struct Segment {
    id: String,
    through: Option<i64>,
    import: bool,
    marker: Option<Value>,
}

fn segments(conn: &Connection, thread_id: &str) -> rusqlite::Result<Vec<Segment>> {
    let mut parts: Vec<Segment> = Vec::new();
    let mut id = thread_id.to_owned();
    let mut source_run: Option<String> = None;
    let mut thread = conn.prepare(
        "SELECT created_at, payload_json FROM orchestration_v2_projection_threads
         WHERE thread_id=?1 AND deleted_at IS NULL",
    )?;
    loop {
        let Some((created, payload)) = thread
            .query_row([&id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .optional()?
        else {
            if let Some(child) = parts.last_mut() {
                child.marker = None;
            }
            break;
        };
        let data = serde_json::from_str::<Value>(&payload).unwrap_or_default();
        let through = if let Some(run) = source_run {
            let ordinal = conn
                .query_row(
                    "SELECT ordinal FROM orchestration_v2_projection_runs
                     WHERE thread_id=?1 AND run_id=?2",
                    (&id, run),
                    |r| r.get(0),
                )
                .optional()?;
            // A missing source run leaves only the child's synthetic marker.
            if ordinal.is_none() {
                break;
            }
            ordinal
        } else {
            None
        };
        parts.push(Segment {
            id: id.clone(),
            through,
            import: data["historyOrigin"] == "v1_import",
            marker: None,
        });
        let fork = &data["forkedFrom"];
        if data.pointer("/lineage/sideChat") == Some(&Value::Bool(true))
            || fork["type"] != "run"
            || parts.len() > MAX_FORK_ANCESTOR_DEPTH
        {
            break;
        }
        let (Some(src), Some(run)) = (fork["threadId"].as_str(), fork["runId"].as_str()) else {
            break;
        };
        if parts.iter().any(|s| s.id == src) {
            break;
        }
        if let Some(part) = parts.last_mut() {
            part.marker = Some(json!({
                "visibility": "synthetic",
                "sourceThreadId": src,
                "sourceItemId": format!("turn-item:fork:{id}"),
                "item": {
                    "id": format!("turn-item:fork:{id}"),
                    "threadId": id,
                    "runId": null,
                    "nodeId": null,
                    "providerTurnId": null,
                    "nativeItemRef": null,
                    "parentItemId": null,
                    "ordinal": 0,
                    "status": "completed",
                    "title": "Forked from conversation",
                    "startedAt": null,
                    "completedAt": created,
                    "updatedAt": created,
                    "type": "fork",
                    "source": { "type": "run", "threadId": src, "runId": run },
                    "targetThreadId": id
                }
            }));
        }
        id = src.to_owned();
        source_run = Some(run.to_owned());
    }
    Ok(parts)
}

#[derive(Clone)]
struct Key {
    position: usize,
    rowid: Option<i64>,
    segment: usize,
    deferred: Option<Value>,
}

#[derive(Default, Clone)]
struct Window {
    keys: VecDeque<Key>,
    more: bool,
    target: Option<usize>,
    overflow_end: Option<usize>,
    total: Option<usize>,
}

#[path = "projection_sql_history_ranks.rs"]
mod ranks;
use ranks::{remember_rank, remembered_rank};

#[path = "projection_sql_history_work.rs"]
mod work;
#[path = "projection_sql_history_window/focus.rs"]
mod focus;

struct Request<'a> {
    query: &'a HistoryQuery,
    cursor: Option<&'a ThreadHistoryCursor>,
    sequence: u64,
}

impl Request<'_> {
    fn work(&self) -> bool {
        self.query.view.as_deref() == Some("work")
    }

    fn fold(&self) -> bool {
        !self.work() && self.query.defer_work
    }
}

fn local_page(
    conn: &Connection,
    id: &str,
    request: &Request<'_>,
) -> rusqlite::Result<Option<Window>> {
    let cursor = request.cursor;
    if focus::needs_visibility_scan(conn, id)? {
        return Ok(None);
    }
    let mut params: Vec<&dyn rusqlite::ToSql> = vec![&id];
    let ordinal: i64;
    let bound = if let Some(c) = cursor {
        if c.st != id {
            return Ok(None);
        }
        let Some(n) = conn
            .query_row(
                "SELECT ordinal FROM orchestration_v2_projection_turn_items
                 WHERE thread_id=?1 AND turn_item_id=?2",
                (id, &c.si),
                |r| r.get(0),
            )
            .optional()?
        else {
            return Ok(None);
        };
        ordinal = n;
        params.extend([&ordinal as &dyn rusqlite::ToSql, &c.si]);
        if c.inclusive == Some(true) {
            "AND (ordinal,turn_item_id) <= (?2,?3)"
        } else {
            "AND (ordinal,turn_item_id) < (?2,?3)"
        }
    } else {
        ""
    };
    let from = format!("FROM orchestration_v2_projection_turn_items WHERE thread_id=?1 {bound}");
    // Search returns message IDs as well as turn item IDs. Only an actual
    // visible item inside the cursor bound forces a contiguous range. Probe
    // its primary key before falling back to the full visibility scan.
    if !request.work()
        && !request.fold()
        && let Some(target) = &request.query.through_entry_id
    {
        params.push(target);
        let kind: Option<String> = conn
            .query_row(
                &format!("SELECT type {from} AND turn_item_id=?"),
                params.as_slice(),
                |r| r.get(0),
            )
            .optional()?;
        params.pop();
        if kind.is_some_and(|kind| !request.query.hides(&kind)) {
            return Ok(None);
        }
    }
    let total: usize = conn.query_row(
        "SELECT COALESCE((SELECT item_count FROM orchestration_v2_projection_thread_item_counts
         WHERE thread_id=?1),0)",
        [id],
        |r| r.get(0),
    )?;
    let count = match cursor {
        // Thread counts exclude orphan runs. Include their keys on the first page,
        // since ordinary local visibility includes them even before a run arrives.
        None => conn.query_row(
            "SELECT COALESCE(SUM(item_count),0) FROM orchestration_v2_projection_turn_item_counts
             WHERE thread_id=?1",
            [id],
            |r| r.get::<_, usize>(0),
        )?,
        Some(c) => match remembered_rank(conn, c, total) {
            Some(rank) => rank,
            None => conn.query_row(&format!("SELECT COUNT(*) {from}"), params.as_slice(), |r| {
                r.get(0)
            })?,
        },
    };
    if request.fold() {
        let mut stmt = conn.prepare(&format!(
            "SELECT rowid, turn_item_id, type {from} ORDER BY ordinal DESC,turn_item_id DESC"
        ))?;
        let mut rows = stmt.query(params.as_slice())?;
        let mut scan = work::Scan::new(conn, request, count)?;
        scan.read(&mut rows, 0, id)?;
        let mut window = scan.finish();
        window.total = Some(total);
        return Ok(Some(window));
    }
    let conversation = request.query.view.as_deref() == Some("conversation");
    let kind = if conversation { ", type" } else { "" };
    let mut stmt = conn.prepare(&format!(
        "SELECT rowid, turn_item_id{kind} {from} ORDER BY ordinal DESC,turn_item_id DESC"
    ))?;
    let mut rows = stmt.query(params.as_slice())?;
    let mut window = Window {
        total: Some(total),
        ..Default::default()
    };
    let mut remaining = count;
    while let Some(row) = rows.next()? {
        // A hidden row still occupies its absolute cursor position.
        let Some(position) = remaining.checked_sub(1) else {
            return Ok(None);
        };
        remaining = position;
        if conversation && request.query.hides(row.get_ref(2)?.as_str()?) {
            continue;
        }
        if window.keys.len() == MAX_TURN_ITEMS_PER_PAGE {
            window.more = true;
            break;
        }
        window.keys.push_front(Key {
            position,
            rowid: Some(row.get(0)?),
            segment: 0,
            deferred: None,
        });
        if request.work()
            && request.query.through_entry_id.as_deref() == Some(row.get_ref(1)?.as_str()?)
        {
            return Ok(Some(window));
        }
    }
    if !window.more && remaining != 0 {
        return Ok(None);
    }
    Ok(Some(window))
}

const VISIBLE_KEYS: &str = "
    SELECT i.rowid, i.turn_item_id, i.type
    FROM orchestration_v2_projection_turn_items i
    LEFT JOIN orchestration_v2_turn_item_positions p
      ON p.thread_id=i.thread_id AND p.turn_item_id=i.turn_item_id
    LEFT JOIN orchestration_v2_projection_runs r ON r.thread_id=i.thread_id AND r.run_id=i.run_id
    WHERE i.thread_id=?1
      AND (?2 IS NULL OR r.ordinal<=?2 OR (i.run_id IS NULL AND ?3))
      AND r.status IS NOT 'rolled_back'
      AND CASE WHEN r.status IN ('queued','cancelled') AND i.type='user_message'
          THEN CASE WHEN json_valid(i.payload_json) THEN json_extract(i.payload_json,'$.inputIntent') IS NOT 'queued_turn' ELSE 0 END
          ELSE 1 END
      AND NOT (i.type='run_interrupt_result' AND EXISTS (
        SELECT 1 FROM orchestration_v2_projection_run_attempts a
        WHERE a.thread_id=i.thread_id AND a.run_id=i.run_id AND a.root_node_id=i.node_id AND a.status='superseded'
      ) AND NOT EXISTS (
        SELECT 1 FROM orchestration_v2_projection_turn_items q
        WHERE q.thread_id=i.thread_id AND q.run_id=i.run_id AND q.type='run_interrupt_request'
      ))";

#[path = "projection_sql_history_window/visible.rs"]
mod visible;
use visible::visible_window;

fn subagents(conn: &Connection, thread_id: &str, items: &[Value]) -> rusqlite::Result<Vec<Value>> {
    let ids: HashSet<&str> = items
        .iter()
        .filter_map(|row| row["item"]["subagentId"].as_str())
        .collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT payload_json FROM orchestration_v2_projection_subagents
         WHERE thread_id=?1 AND subagent_id IN (SELECT value FROM json_each(?2))
         ORDER BY COALESCE(started_at,''),subagent_id",
    )?;
    let mut rows = stmt.query((thread_id, json!(ids).to_string()))?;
    let mut result = Vec::new();
    while let Some(row) = rows.next()? {
        if let Ok(v) = serde_json::from_slice::<Value>(row.get_ref(0)?.as_bytes()?)
            && v["id"].as_str().is_some_and(|id| ids.contains(id))
        {
            result.push(v);
        }
    }
    Ok(result)
}

pub(super) struct Page {
    pub items: Vec<Value>,
    pub more: bool,
    pub subagents: Vec<Value>,
}

pub(super) fn read_page(
    conn: &Connection,
    id: &str,
    query: &HistoryQuery,
    cursor: Option<&ThreadHistoryCursor>,
    sequence: u64,
) -> rusqlite::Result<Option<Page>> {
    let request = Request {
        query,
        cursor,
        sequence,
    };
    let parts = segments(conn, id)?;
    if parts.is_empty() {
        return Ok(None);
    }
    let forward = query.view.as_deref() == Some("newer");
    let local = if query.focused() {
        Some(focus::select(conn, &parts, &request, forward)?)
    } else if parts.len() == 1 && parts[0].marker.is_none() {
        local_page(conn, id, &request)?
    } else {
        None
    };
    let window = match local {
        Some(w) => w,
        None if request.fold() => work::visible_page(conn, &parts, &request)?,
        None => visible_window(conn, &parts, query, cursor)?,
    };
    let mut budget = PageBudget::new();
    let mut items = Vec::new();
    let mut more = window.more;
    let mut lookup = conn.prepare(
        "SELECT payload_json FROM orchestration_v2_projection_turn_items WHERE rowid=?1",
    )?;
    let mut append = |key: Key, items: &mut Vec<Value>| -> rusqlite::Result<bool> {
        let forced = !request.work() && window.target.is_some_and(|p| key.position >= p);
        if !forced && items.len() >= MAX_TURN_ITEMS_PER_PAGE {
            return Ok(false);
        }
        let mut row = if let Some(rowid) = key.rowid {
            let Some(item) = lookup.query_row([rowid], |r| {
                Ok(serde_json::from_slice::<Value>(r.get_ref(0)?.as_bytes()?).ok())
            })?
            else {
                return Ok(true);
            };
            let item = coop_orchestrator::WireProjector::project_turn_item_for_wire(&item);
            let mut row = json!({
                "visibility": if key.segment == 0 { "local" } else { "inherited" },
                "sourceThreadId": item["threadId"].as_str().unwrap_or_default(),
                "sourceItemId": item["id"].as_str().unwrap_or_default(),
            });
            row["item"] = item;
            row
        } else if let Some(mut row) = parts[key.segment].marker.clone() {
            if key.segment > 0 {
                row["visibility"] = json!("inherited");
            }
            row
        } else {
            return Ok(true);
        };
        row["position"] = json!(key.position);
        if let Some(deferred) = key.deferred {
            row["item"]["deferredWork"] = deferred;
        }
        if !budget.accepts(&row, items.len()) && !forced {
            return Ok(false);
        }
        items.push(row);
        Ok(true)
    };
    // A direct item jump must include the entire range. Stream its excess
    // straight into the response, without a second unbounded list of keys.
    if let (Some(end), Some(last)) = (window.overflow_end, window.keys.back()) {
        visible::visit(conn, &parts, |key, _, _, kind| {
            let position = key.position;
            if position > last.position && !query.hides(kind) {
                append(key, &mut items)?;
            }
            Ok(position == end)
        })?;
        items.reverse();
    }
    for key in window.keys.into_iter().rev() {
        if !append(key, &mut items)? {
            more = true;
            break;
        }
    }
    if !forward {
        items.reverse();
    }
    if more && let (Some(total), Some(row)) = (window.total, items.first()) {
        remember_rank(conn, id, row, total);
    }
    let subagents = subagents(conn, id, &items)?;
    Ok(Some(Page {
        items,
        more,
        subagents,
    }))
}

fn is_turn_item_visible(
    item: &Value,
    run_statuses: &HashMap<&str, &str>,
    superseded_roots: &HashMap<&str, HashSet<&str>>,
    interrupt_request_runs: &HashSet<&str>,
) -> bool {
    let run_id = item.get("runId").and_then(Value::as_str);
    let status = run_id.and_then(|id| run_statuses.get(id).copied());
    if status == Some("rolled_back") {
        return false;
    }
    let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
    if matches!(status, Some("queued" | "cancelled"))
        && item_type == "user_message"
        && item.get("inputIntent").and_then(Value::as_str) == Some("queued_turn")
    {
        return false;
    }
    if item_type == "run_interrupt_result"
        && let (Some(rid), Some(nid)) = (run_id, item.get("nodeId").and_then(Value::as_str))
        && superseded_roots
            .get(rid)
            .is_some_and(|set| set.contains(nid))
        && !interrupt_request_runs.contains(rid)
    {
        return false;
    }
    true
}

pub(crate) fn build_local_visible_items(
    runs: &[Value],
    attempts: &[Value],
    turn_items: &[Value],
) -> Vec<Value> {
    let mut run_statuses: HashMap<&str, &str> = HashMap::new();
    for run in runs {
        if let (Some(id), Some(st)) = (
            run.get("id").and_then(Value::as_str),
            run.get("status").and_then(Value::as_str),
        ) {
            run_statuses.insert(id, st);
        }
    }
    let mut superseded_roots: HashMap<&str, HashSet<&str>> = HashMap::new();
    for attempt in attempts {
        if attempt.get("status").and_then(Value::as_str) == Some("superseded")
            && let (Some(rid), Some(root)) = (
                attempt.get("runId").and_then(Value::as_str),
                attempt.get("rootNodeId").and_then(Value::as_str),
            )
        {
            superseded_roots.entry(rid).or_default().insert(root);
        }
    }
    let mut interrupt_request_runs: HashSet<&str> = HashSet::new();
    if !superseded_roots.is_empty() {
        for item in turn_items {
            if item.get("type").and_then(Value::as_str) == Some("run_interrupt_request")
                && let Some(rid) = item.get("runId").and_then(Value::as_str)
            {
                interrupt_request_runs.insert(rid);
            }
        }
    }
    turn_items
        .iter()
        .filter(|item| {
            is_turn_item_visible(
                item,
                &run_statuses,
                &superseded_roots,
                &interrupt_request_runs,
            )
        })
        .enumerate()
        .map(|(position, item)| {
            let source_thread_id = item.get("threadId").and_then(Value::as_str).unwrap_or("");
            let source_item_id = item.get("id").and_then(Value::as_str).unwrap_or("");
            json!({
                "position": position,
                "visibility": "local",
                "sourceThreadId": source_thread_id,
                "sourceItemId": source_item_id,
                "item": item,
            })
        })
        .collect()
}

#[cfg(test)]
#[path = "projection_sql_history_window/tests.rs"]
mod tests;
