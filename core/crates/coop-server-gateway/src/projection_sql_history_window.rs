//! @layer L3
//! @purpose Read visible history keys and hydrate only the requested page.
//! @invariants Cursor positions precede conversation filtering. All reads share one SQLite snapshot.
//! @public-surface read_page

use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::collections::{HashSet, VecDeque};

use super::{
    HistoryQuery, MAX_TURN_ITEMS_PER_PAGE, PageBudget, ThreadHistoryCursor,
};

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

#[derive(Clone, Copy)]
struct Key {
    position: usize,
    rowid: Option<i64>,
    segment: usize,
}

#[derive(Default, Clone)]
struct Window {
    keys: VecDeque<Key>,
    more: bool,
    target: Option<usize>,
}

// Ordinary local timelines can seek directly to the anchor. The count is needed
// for absolute positions even when ordinals contain gaps or ties.
fn local_window(
    conn: &Connection,
    id: &str,
    cursor: Option<&ThreadHistoryCursor>,
) -> rusqlite::Result<Option<Window>> {
    let complex: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM orchestration_v2_turn_item_positions WHERE thread_id=?1)
          OR EXISTS (SELECT 1 FROM orchestration_v2_projection_runs
                     WHERE thread_id=?1 AND status IN ('rolled_back','queued','cancelled'))
          OR EXISTS (SELECT 1 FROM orchestration_v2_projection_turn_items
                     WHERE thread_id=?1 AND type='run_interrupt_result')",
        [id],
        |r| r.get(0),
    )?;
    if complex {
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
    let count: usize = conn.query_row(
        &format!("SELECT COUNT(*) {from}"),
        params.as_slice(),
        |r| r.get(0),
    )?;
    let limit = MAX_TURN_ITEMS_PER_PAGE;
    let mut stmt = conn.prepare(&format!(
        "SELECT rowid {from} ORDER BY ordinal DESC,turn_item_id DESC LIMIT {limit}"
    ))?;
    let mut rows = stmt.query(params.as_slice())?;
    let mut window = Window {
        more: count > limit,
        ..Default::default()
    };
    while let Some(row) = rows.next()? {
        window.keys.push_front(Key {
            position: count - window.keys.len() - 1,
            rowid: Some(row.get(0)?),
            segment: 0,
        });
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
      ))
    ORDER BY COALESCE(p.ordinal,i.ordinal), i.ordinal, i.turn_item_id";

fn visible_window(
    conn: &Connection,
    parts: &[Segment],
    query: &HistoryQuery,
    cursor: Option<&ThreadHistoryCursor>,
) -> rusqlite::Result<Window> {
    let mut window = Window::default();
    // The positional fallback is used only if no visible row matches the identity.
    let mut fallback = None;
    let mut position = 0;
    let mut stmt = conn.prepare(VISIBLE_KEYS)?;
    for (idx, part) in parts.iter().enumerate().rev() {
        let mut add = |rowid, thread: &str, id: &str, kind: &str| {
            let anchor = cursor.filter(|c| c.st == thread && c.si == id);
            if anchor.is_none() && cursor.is_some_and(|c| c.p == position) {
                fallback = Some(window.clone());
            }
            if anchor.is_some_and(|c| c.inclusive != Some(true)) {
                return true;
            }
            if query.view.as_deref() != Some("conversation")
                || !matches!(
                    kind,
                    "command_execution" | "reasoning" | "file_change" | "dynamic_tool"
                )
            {
                if query.through_entry_id.as_deref() == Some(id) {
                    window.target = Some(position);
                }
                if window.keys.len() == MAX_TURN_ITEMS_PER_PAGE && window.target.is_none() {
                    window.keys.pop_front();
                    window.more = true;
                }
                window.keys.push_back(Key {
                    position,
                    rowid,
                    segment: idx,
                });
            }
            position += 1;
            anchor.is_some()
        };
        if let Some(marker) = &part.marker
            && let (Some(src), Some(mid)) = (
                marker["sourceThreadId"].as_str(),
                marker["sourceItemId"].as_str(),
            )
            && add(None, src, mid, "fork")
        {
            return Ok(window);
        }
        let mut rows = stmt.query((&part.id, part.through, part.import))?;
        while let Some(row) = rows.next()? {
            if add(
                Some(row.get(0)?),
                &part.id,
                row.get_ref(1)?.as_str()?,
                row.get_ref(2)?.as_str()?,
            ) {
                return Ok(window);
            }
        }
    }
    Ok(fallback.unwrap_or(window))
}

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
) -> rusqlite::Result<Option<Page>> {
    let mut parts = segments(conn, id)?;
    if parts.is_empty() {
        return Ok(None);
    }
    let local = if parts.len() == 1
        && parts[0].marker.is_none()
        && query.through_entry_id.is_none()
        && query.view.as_deref() != Some("conversation")
    {
        local_window(conn, id, cursor)?
    } else {
        None
    };
    let window = match local {
        Some(w) => w,
        None => visible_window(conn, &parts, query, cursor)?,
    };
    let mut budget = PageBudget::new();
    let mut items = Vec::new();
    let mut more = window.more;
    let mut lookup = conn.prepare(
        "SELECT payload_json FROM orchestration_v2_projection_turn_items WHERE rowid=?1",
    )?;
    for key in window.keys.into_iter().rev() {
        let forced = window.target.is_some_and(|p| key.position >= p);
        if !forced && items.len() >= MAX_TURN_ITEMS_PER_PAGE {
            more = true;
            break;
        }
        let mut row = if let Some(rowid) = key.rowid {
            let Some(item) = lookup.query_row([rowid], |r| {
                Ok(serde_json::from_slice::<Value>(r.get_ref(0)?.as_bytes()?).ok())
            })?
            else {
                continue;
            };
            let item = coop_orchestrator::WireProjector::project_turn_item_for_wire(&item);
            let mut row = json!({
                "visibility": if key.segment == 0 { "local" } else { "inherited" },
                "sourceThreadId": item["threadId"].as_str().unwrap_or_default(),
                "sourceItemId": item["id"].as_str().unwrap_or_default(),
            });
            row["item"] = item;
            row
        } else if let Some(mut row) = parts[key.segment].marker.take() {
            if key.segment > 0 {
                row["visibility"] = json!("inherited");
            }
            row
        } else {
            continue;
        };
        row["position"] = json!(key.position);
        if !budget.accepts(&row, items.len()) && !forced {
            more = true;
            break;
        }
        items.push(row);
    }
    items.reverse();
    let subagents = subagents(conn, id, &items)?;
    Ok(Some(Page {
        items,
        more,
        subagents,
    }))
}
