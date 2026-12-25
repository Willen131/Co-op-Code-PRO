//! @layer L3
//! @purpose Bounded thread snapshot pagination, history cursor pages, thread transcripts, and FTS + title thread search
//! @invariants Cursor wire parity with `threadHistoryPaging.ts`; returns 400 on invalid cursor and 404 on missing/deleted thread; zero unwrap/expect/todo; <= 600 LOC
//! @public-surface BoundedQuery, HistoryQuery, load_bounded_thread_snapshot, load_thread_history_page, load_thread_transcript, search_threads

use std::collections::{HashMap, HashSet};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use coop_sqlite::SqliteKernel;
use rusqlite::params_from_iter;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::GatewayError;
use crate::projection_sql_shell::{build_shell_threads_for_ids, read_application_sequence_conn};
use crate::projection_sql_thread::load_thread_projection;

const MAX_USER_TURNS_PER_PAGE: usize = 10;
const MAX_TURN_ITEMS_PER_PAGE: usize = 75;
const MAX_PAGE_ENCODED_BYTES: usize = 1_048_576;
const MAX_CURSOR_LEN: usize = 4_096;
const MAX_SEARCH_SNIPPET_CHARS: usize = 220;

#[derive(Debug, Default, Clone)]
pub struct BoundedQuery {
    pub compact_turn_items: bool,
    pub dedupe_bodies: bool,
    pub compact_ids: bool,
    pub defer_work: bool,
}

#[derive(Debug, Default, Clone)]
pub struct HistoryQuery {
    pub cursor: Option<String>,
    pub through_entry_id: Option<String>,
    pub view: Option<String>,
    pub compact_ids: bool,
    pub defer_work: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ThreadHistoryCursor {
    v: u32,
    seq: u64,
    st: String,
    si: String,
    p: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    inclusive: Option<bool>,
}

fn encode_cursor(cursor: &ThreadHistoryCursor) -> Option<String> {
    let bytes = serde_json::to_vec(cursor).ok()?;
    Some(URL_SAFE_NO_PAD.encode(bytes))
}

fn decode_cursor(raw: &str) -> Result<ThreadHistoryCursor, GatewayError> {
    if raw.is_empty() || raw.len() > MAX_CURSOR_LEN {
        return Err(GatewayError::BadRequest {
            reason: String::from("invalid_history_cursor"),
        });
    }
    let decoded = URL_SAFE_NO_PAD
        .decode(raw.as_bytes())
        .map_err(|_| GatewayError::BadRequest {
            reason: String::from("invalid_history_cursor"),
        })?;
    let parsed: ThreadHistoryCursor =
        serde_json::from_slice(&decoded).map_err(|_| GatewayError::BadRequest {
            reason: String::from("invalid_history_cursor"),
        })?;
    if parsed.v != 1 || parsed.st.trim().is_empty() || parsed.si.trim().is_empty() {
        return Err(GatewayError::BadRequest {
            reason: String::from("invalid_history_cursor"),
        });
    }
    Ok(parsed)
}

#[path = "projection_sql_history_window.rs"]
mod window;

fn is_user_turn_item(projected: &Value) -> bool {
    projected
        .get("item")
        .and_then(|v| v.get("type"))
        .and_then(Value::as_str)
        == Some("user_message")
}

#[derive(Default)]
struct EncodedBytes(usize);

impl std::io::Write for EncodedBytes {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 += buf.len();
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct PageBudget {
    bytes: EncodedBytes,
    turns: usize,
}

impl PageBudget {
    fn new() -> Self {
        Self {
            bytes: EncodedBytes::default(),
            turns: 0,
        }
    }

    fn accepts(&mut self, row: &Value, selected: usize) -> bool {
        if is_user_turn_item(row) {
            self.turns += 1;
        }
        let _ = serde_json::to_writer(&mut self.bytes, row);
        selected == 0
            || (selected < MAX_TURN_ITEMS_PER_PAGE
                && self.bytes.0 <= MAX_PAGE_ENCODED_BYTES
                && self.turns <= MAX_USER_TURNS_PER_PAGE)
    }
}

fn cursor_from_row(seq: u64, row: &Value) -> Option<String> {
    let st = row
        .get("sourceThreadId")
        .and_then(Value::as_str)?
        .to_owned();
    let si = row.get("sourceItemId").and_then(Value::as_str)?.to_owned();
    let p = row.get("position").and_then(Value::as_u64).unwrap_or(0) as usize;
    encode_cursor(&ThreadHistoryCursor {
        v: 1,
        seq,
        st,
        si,
        p,
        inclusive: None,
    })
}

pub fn load_bounded_thread_snapshot(
    sqlite: &SqliteKernel,
    thread_id: &str,
    min_sequence: u64,
    query: &BoundedQuery,
) -> Result<Value, GatewayError> {
    use crate::projection_sql_thread::{
        assemble_projection, load_raw_thread_tables, project_projection_for_wire,
    };
    let (seq, projection, latest_local_ordinal, has_more_history, history_cursor) = sqlite.read(|conn| {
        let seq = read_application_sequence_conn(conn).max(min_sequence);
        let Some(page) = window::read_page(conn, thread_id, &HistoryQuery::default(), None)? else { return Ok(None) };
        let ordinal: Option<i64> = conn.query_row("SELECT MAX(ordinal) FROM orchestration_v2_projection_turn_items WHERE thread_id=?1", [thread_id], |r| r.get(0))?;
        let cursor = page.items.first().filter(|_| page.more).and_then(|r| cursor_from_row(seq,r));
        let Some(raw) = load_raw_thread_tables(conn, thread_id, Some(&page.items))? else { return Ok(None) };
        let mut projection = assemble_projection(conn, thread_id, raw, page.items, 0)?;
        if let Some(proj) = projection.as_mut() {
            project_projection_for_wire(proj);
        }
        Ok(Some((seq,projection,ordinal,page.more,cursor)))
    }).map_err(|e| GatewayError::Internal {reason:e.to_string()})?
        .ok_or_else(|| GatewayError::NotFound {reason:format!("thread `{thread_id}` not found")})?;
    let mut response = json!({
        "snapshotSequence": seq,
        "historyCursor": history_cursor,
        "hasMoreHistory": has_more_history,
        "latestLocalTurnOrdinal": latest_local_ordinal,
    });
    response["projection"] = projection.unwrap_or_default();
    if query.compact_turn_items && response["projection"]["turnItems"].as_array().is_some_and(|items| !items.is_empty()) {
        response["projection"]["turnItems"] = json!([]);
        response["turnItemsOmitLocalVisible"] = json!(true);
    }
    if query.compact_ids && let Some(obj) = response.as_object_mut() {
        obj.insert(String::from("idTable"), Value::Bool(true));
    }
    Ok(response)
}

pub fn load_thread_history_page(
    sqlite: &SqliteKernel,
    thread_id: &str,
    min_sequence: u64,
    query: &HistoryQuery,
) -> Result<Value, GatewayError> {
    let parsed_cursor = match query.cursor.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(raw) => Some(decode_cursor(raw)?),
        None => None,
    };
    let (seq, page) = sqlite
        .read(|conn| {
            let seq = read_application_sequence_conn(conn).max(min_sequence);
            let page = window::read_page(conn, thread_id, query, parsed_cursor.as_ref())?;
            Ok((seq, page))
        })
        .map_err(|err| GatewayError::Internal {
            reason: err.to_string(),
        })?;
    let page = page.ok_or_else(|| GatewayError::NotFound {
        reason: format!("thread `{thread_id}` not found"),
    })?;
    let next_cursor = if page.more {
        page.items.first().and_then(|r| cursor_from_row(seq, r))
    } else {
        None
    };
    let mut response = json!({
        "snapshotSequence":seq,
        "nextCursor":next_cursor,
        "hasMoreHistory":page.more,
    });
    response["items"] = Value::Array(page.items);
    response["subagents"] = Value::Array(page.subagents);
    if query.compact_ids && let Some(obj) = response.as_object_mut() {
        obj.insert(String::from("idTable"), Value::Bool(true));
    }
    Ok(response)
}

pub fn load_thread_transcript(
    sqlite: &SqliteKernel,
    thread_id: &str,
) -> Result<Value, GatewayError> {
    let (_, mut projection) = load_thread_projection(sqlite, thread_id, 0)?;
    let title = projection
        .pointer("/thread/title")
        .and_then(Value::as_str)
        .unwrap_or("New thread");
    let updated_at = projection
        .get("updatedAt")
        .and_then(Value::as_str)
        .unwrap_or("2026-01-01T00:00:00Z");
    let mut result = json!({
        "threadId": thread_id,
        "title": title,
        "updatedAt": updated_at,
    });
    result["items"] = projection["visibleTurnItems"].take();
    Ok(result)
}

fn make_snippet(text: &str, needle_lower: &str) -> String {
    let lower = text.to_lowercase();
    let start_byte = lower.find(needle_lower).unwrap_or(0);
    let prefix_chars = lower[..start_byte].chars().count();
    let window_start = prefix_chars.saturating_sub(40);
    let mut out = String::new();
    if window_start > 0 {
        out.push('…');
    }
    for (idx, ch) in text.chars().skip(window_start).enumerate() {
        if idx >= MAX_SEARCH_SNIPPET_CHARS {
            out.push('…');
            break;
        }
        out.push(if ch.is_control() { ' ' } else { ch });
    }
    out
}

pub fn search_threads(
    sqlite: &SqliteKernel,
    min_sequence: u64,
    payload: &Value,
) -> Result<Value, GatewayError> {
    let query = payload
        .get("query")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let limit = payload
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(20)
        .clamp(1, 50) as usize;
    let titles_only = payload
        .get("titlesOnly")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let project_filter: HashSet<String> = payload
        .get("projectIds")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    if query.len() < 2 {
        let seq = sqlite
            .read(|c| Ok(read_application_sequence_conn(c).max(min_sequence)))
            .map_err(|e| GatewayError::Internal {
                reason: e.to_string(),
            })?;
        return Ok(json!({
            "matches": [],
            "truncated": false,
            "snapshotSequence": seq,
            "threads": [],
        }));
    }
    let query_lower = query.to_lowercase();
    let escaped_fts = format!("\"{}\"", query.replace('"', "\"\""));
    let like_pattern = format!("%{}%", query_lower.replace('%', "\\%").replace('_', "\\_"));
    sqlite
        .read(|conn| {
            let seq = read_application_sequence_conn(conn).max(min_sequence);
            let mut matches: Vec<Value> = Vec::new();
            let mut seen_threads: HashSet<String> = HashSet::new();
            let mut hit_counts: HashMap<String, usize> = HashMap::new();
            if !titles_only {
                let fts_rows = if query.chars().count() >= 3 {
                    let sql = "SELECT m.thread_id, t.project_id, m.role, m.message_id, \
                               m.created_at, COALESCE(m.search_text, json_extract(m.payload_json, '$.text'), '') \
                               FROM orchestration_v2_message_search s \
                               JOIN orchestration_v2_projection_messages m ON m.rowid = s.rowid \
                               JOIN orchestration_v2_projection_threads t ON t.thread_id = m.thread_id \
                               WHERE s.text MATCH ?1 AND t.deleted_at IS NULL \
                               ORDER BY m.created_at DESC LIMIT ?2";
                    conn.prepare(sql).and_then(|mut st| {
                        let mut rows = st.query(params_from_iter([
                            escaped_fts.clone(),
                            ((limit * 4) as i64).to_string(),
                        ]))?;
                        let mut out = Vec::new();
                        while let Some(r) = rows.next()? {
                            out.push((
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, String>(2)?,
                                r.get::<_, String>(3)?,
                                r.get::<_, String>(4)?,
                                r.get::<_, String>(5)?,
                            ));
                        }
                        Ok(out)
                    })
                    .ok()
                } else {
                    None
                };
                let rows_to_use = if let Some(rows) = fts_rows {
                    rows
                } else {
                    let mut st = conn.prepare(
                        "SELECT m.thread_id, t.project_id, m.role, m.message_id, \
                         m.created_at, COALESCE(m.search_text, json_extract(m.payload_json, '$.text')) \
                         FROM orchestration_v2_projection_messages m \
                         JOIN orchestration_v2_projection_threads t ON t.thread_id = m.thread_id \
                         WHERE t.deleted_at IS NULL \
                           AND lower(COALESCE(m.search_text, json_extract(m.payload_json, '$.text'))) LIKE ?1 ESCAPE '\\' \
                         ORDER BY m.created_at DESC LIMIT ?2",
                    )?;
                    let mut rows = st.query((&like_pattern, (limit * 4) as i64))?;
                    let mut out = Vec::new();
                    while let Some(r) = rows.next()? {
                        out.push((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, String>(5)?,
                        ));
                    }
                    out
                };
                for (tid, pid, role, mid, created_at, text_src) in rows_to_use {
                    if !project_filter.is_empty() && !project_filter.contains(&pid) {
                        continue;
                    }
                    *hit_counts.entry(tid.clone()).or_insert(0) += 1;
                    if seen_threads.contains(&tid) || matches.len() >= limit {
                        continue;
                    }
                    let source = if role == "user" { "user" } else { "assistant" };
                    seen_threads.insert(tid.clone());
                    matches.push(json!({
                        "threadId": tid,
                        "projectId": pid,
                        "source": source,
                        "snippet": make_snippet(&text_src, &query_lower),
                        "messageCreatedAt": created_at,
                        "quality": 1.0,
                        "hits": 1,
                        "messageId": mid,
                    }));
                }
            }
            if matches.len() < limit {
                let mut st = conn.prepare(
                    "SELECT thread_id, project_id, title, updated_at \
                     FROM orchestration_v2_projection_threads \
                     WHERE deleted_at IS NULL AND lower(title) LIKE ?1 ESCAPE '\\' \
                     ORDER BY updated_at DESC LIMIT ?2",
                )?;
                let mut rows = st.query((&like_pattern, (limit * 2) as i64))?;
                while let Some(r) = rows.next()? {
                    let tid: String = r.get(0)?;
                    let pid: String = r.get(1)?;
                    let title: String = r.get(2)?;
                    let updated_at: String = r.get(3)?;
                    if (!project_filter.is_empty() && !project_filter.contains(&pid))
                        || seen_threads.contains(&tid)
                    {
                        continue;
                    }
                    seen_threads.insert(tid.clone());
                    matches.push(json!({
                        "threadId": tid,
                        "projectId": pid,
                        "source": "user",
                        "snippet": make_snippet(&title, &query_lower),
                        "messageCreatedAt": updated_at,
                        "quality": 0.9,
                        "hits": 1,
                    }));
                    if matches.len() >= limit {
                        break;
                    }
                }
            }
            for m in &mut matches {
                if let Some(tid) = m.get("threadId").and_then(Value::as_str)
                    && let Some(&count) = hit_counts.get(tid)
                    && let Some(obj) = m.as_object_mut()
                {
                    obj.insert(String::from("hits"), json!(count));
                }
            }
            let matched_ids: Vec<String> = seen_threads.into_iter().collect();
            let threads = build_shell_threads_for_ids(conn, &matched_ids)?;
            let mut result = json!({
                "truncated": matches.len() >= limit,
                "snapshotSequence": seq,
            });
            result["matches"] = Value::Array(matches);
            result["threads"] = Value::Array(threads);
            Ok(result)
        })
        .map_err(|err| GatewayError::Internal {
            reason: err.to_string(),
        })
}
