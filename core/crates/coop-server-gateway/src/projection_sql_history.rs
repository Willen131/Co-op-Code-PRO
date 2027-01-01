//! Bounded thread snapshot pagination, history cursor pages, thread transcripts, and FTS + title thread search
//! Cursor wire parity with `threadHistoryPaging.ts`; returns 400 on invalid cursor and 404 on missing/deleted thread

use std::collections::HashSet;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use coop_sqlite::SqliteKernel;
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

impl HistoryQuery {
    fn focused(&self) -> bool {
        matches!(self.view.as_deref(), Some("focus" | "newer"))
    }

    fn hides(&self, kind: &str) -> bool {
        self.view.as_deref() == Some("conversation")
            && matches!(
                kind,
                "command_execution" | "reasoning" | "file_change" | "dynamic_tool"
            )
    }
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
#[path = "projection_sql_history_bodies.rs"]
mod bodies;
pub(crate) use window::build_local_visible_items;

fn is_user_turn_item(projected: &Value) -> bool {
    let item = &projected["item"];
    item["type"] == "user_message"
        && matches!(
            item["inputIntent"].as_str(),
            Some("turn_start" | "queued_turn")
        )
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
            bytes: EncodedBytes(2), // Array brackets
            turns: 0,
        }
    }

    fn accepts(&mut self, row: &Value, selected: usize) -> bool {
        if is_user_turn_item(row) {
            self.turns += 1;
        }
        self.bytes.0 += usize::from(selected != 0);
        let _ = serde_json::to_writer(&mut self.bytes, row);
        selected == 0
            || (selected < MAX_TURN_ITEMS_PER_PAGE
                && self.bytes.0 <= MAX_PAGE_ENCODED_BYTES
                && self.turns <= MAX_USER_TURNS_PER_PAGE)
    }
}

fn cursor_from_row(seq: u64, row: &Value, work: bool) -> Option<String> {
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
        inclusive: work.then_some(false),
    })
}

pub fn load_bounded_thread_snapshot(
    sqlite: &SqliteKernel,
    thread_id: &str,
    min_sequence: u64,
    query: &BoundedQuery,
) -> Result<Value, GatewayError> {
    use crate::projection_sql_thread::{
        assemble_projection, load_thread_tables, project_context_for_wire,
    };
    let (seq, projection, latest_local_ordinal, has_more_history, history_cursor) = sqlite.read(|conn| {
        let seq = read_application_sequence_conn(conn).max(min_sequence);
        let history = HistoryQuery { defer_work: query.defer_work, ..Default::default() };
        let Some(page) = window::read_page(conn, thread_id, &history, None, seq)? else { return Ok(None) };
        let ordinal: Option<i64> = conn.query_row("SELECT MAX(ordinal) FROM orchestration_v2_projection_turn_items WHERE thread_id=?1", [thread_id], |r| r.get(0))?;
        let cursor = page.items.first().filter(|_| page.more).and_then(|r| cursor_from_row(seq, r, false));
        let Some(raw) = load_thread_tables(conn, thread_id, Some(&page.items), query.compact_turn_items)?
            else { return Ok(None) };
        // read_page already projected both local and inherited turn items.
        let mut projection = assemble_projection(conn, thread_id, raw, page.items, 0)?;
        if let Some(proj) = projection.as_mut() {
            project_context_for_wire(proj);
            if query.dedupe_bodies {
                bodies::dedupe_snapshot(proj);
            }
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
    if query.compact_turn_items && response["projection"]["visibleTurnItems"].as_array()
        .is_some_and(|items| items.iter().any(|r| r["visibility"] == "local"))
    {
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
            let page = window::read_page(conn, thread_id, query, parsed_cursor.as_ref(), seq)?;
            Ok((seq, page))
        })
        .map_err(|err| GatewayError::Internal {
            reason: err.to_string(),
        })?;
    let page = page.ok_or_else(|| GatewayError::NotFound {
        reason: format!("thread `{thread_id}` not found"),
    })?;
    let forward = query.view.as_deref() == Some("newer");
    let next_cursor = if !forward && page.more {
        page.items
            .first()
            .and_then(|r| cursor_from_row(seq, r, query.view.as_deref() == Some("work")))
    } else {
        None
    };
    let mut response = json!({
        "snapshotSequence":seq,
        "nextCursor":next_cursor,
        "hasMoreHistory":next_cursor.is_some(),
    });
    if query.focused() {
        let newer = page.items.last().filter(|_| !forward || page.more)
            .and_then(|row| cursor_from_row(seq, row, false));
        response["newerCursor"] = json!(newer);
    }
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
    let start = if needle_lower.is_ascii() {
        text.as_bytes().windows(needle_lower.len())
            .position(|w| w.eq_ignore_ascii_case(needle_lower.as_bytes()))
    } else {
        let len = needle_lower.chars().count();
        text.char_indices().find_map(|(offset, _)| {
            text[offset..].chars().flat_map(char::to_lowercase).take(len)
                .eq(needle_lower.chars()).then_some(offset)
        })
    }.unwrap_or(0);
    let window_start = text[..start].char_indices().rev().nth(39).map_or(0, |(i, _)| i);
    let mut out = String::new();
    if window_start > 0 {
        out.push('…');
    }
    for (idx, ch) in text[window_start..].chars().enumerate() {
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
    let ids = |key: &str| {
        payload[key].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>()
    };
    let projects = ids("projectIds");
    let threads = ids("threadIds");
    let mut scope = String::new();
    if payload["excludeArchived"] == true {
        scope.push_str(" AND t.archived_at IS NULL");
    }
    if !projects.is_empty() {
        scope.push_str(" AND t.project_id IN (SELECT value FROM json_each(?3))");
    }
    if !threads.is_empty() {
        scope.push_str(" AND t.thread_id IN (SELECT value FROM json_each(?4))");
    }
    if payload["threadId"].is_string() {
        scope.push_str(" AND t.thread_id = ?5");
    }
    let project_ids = json!(projects).to_string();
    let thread_ids = json!(threads).to_string();
    let thread_id = payload["threadId"].as_str();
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
    let like_pattern = format!("%{}%", query_lower.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
    sqlite
        .read(|conn| {
            let seq = read_application_sequence_conn(conn).max(min_sequence);
            let mut matches: Vec<Value> = Vec::new();
            let mut seen_threads: HashSet<String> = HashSet::new();
            if !titles_only {
                let search = |fts: bool| -> rusqlite::Result<Vec<Value>> {
                    let (source, predicate, term) = if fts {
                        ("orchestration_v2_message_search s
                          JOIN orchestration_v2_projection_messages m ON m.rowid=s.rowid",
                         "s.text MATCH ?1", &escaped_fts)
                    } else {
                        ("orchestration_v2_projection_messages m",
                         "COALESCE(m.search_text, json_extract(m.payload_json,'$.text')) LIKE ?1 ESCAPE '\\'",
                         &like_pattern)
                    };
                    // SQLite takes the bare rowid from a row with the single MAX.
                    // Group narrow keys before LIMIT; fetch only each winning body.
                    let sql = format!(
                        "WITH winners AS MATERIALIZED (
                            SELECT m.rowid AS rid, m.thread_id, t.project_id,
                                   MAX(m.created_at) AS latest, COUNT(*) AS hits
                            FROM {source}
                            JOIN orchestration_v2_projection_threads t ON t.thread_id=m.thread_id
                            WHERE t.deleted_at IS NULL AND m.streaming=0 {scope} AND {predicate}
                            GROUP BY m.thread_id
                            ORDER BY latest DESC, m.thread_id LIMIT ?2
                         )
                         SELECT w.thread_id, w.project_id, m.role, m.message_id, w.latest, w.hits,
                                COALESCE(m.search_text,json_extract(m.payload_json,'$.text'),'')
                         FROM winners w CROSS JOIN orchestration_v2_projection_messages m
                         WHERE m.rowid=w.rid"
                    );
                    let mut st = conn.prepare(&sql)?;
                    let args: &[&dyn rusqlite::ToSql] =
                        &[term, &limit, &project_ids, &thread_ids, &thread_id];
                    let n = st.parameter_count();
                    let mut rows = st.query(&args[..n])?;
                    let mut out = Vec::new();
                    while let Some(row) = rows.next()? {
                        let role = row.get_ref(2)?.as_str()?;
                        out.push(json!({
                            "threadId": row.get_ref(0)?.as_str()?,
                            "projectId": row.get_ref(1)?.as_str()?,
                            "source": if role == "user" { "user" } else { "assistant" },
                            "messageId": row.get_ref(3)?.as_str()?,
                            "messageCreatedAt": row.get_ref(4)?.as_str()?,
                            "hits": row.get::<_, usize>(5)?,
                            "snippet": make_snippet(row.get_ref(6)?.as_str()?, &query_lower),
                            "quality": 1.0,
                        }));
                    }
                    Ok(out)
                };
                matches = if query.chars().take(3).count() == 3 {
                    search(true).or_else(|_| search(false))?
                } else {
                    search(false)?
                };
                seen_threads.extend(matches.iter().filter_map(|m| m["threadId"].as_str().map(str::to_owned)));
            }
            if matches.len() < limit {
                let sql = format!(
                    "SELECT thread_id, project_id, title, updated_at
                     FROM orchestration_v2_projection_threads t
                     WHERE deleted_at IS NULL {scope} AND title LIKE ?1 ESCAPE '\\'
                     ORDER BY updated_at DESC, thread_id LIMIT ?2"
                );
                let mut st = conn.prepare(&sql)?;
                let title_limit = 2 * limit;
                let args: &[&dyn rusqlite::ToSql] =
                    &[&like_pattern, &title_limit, &project_ids, &thread_ids, &thread_id];
                let n = st.parameter_count();
                let mut rows = st.query(&args[..n])?;
                while let Some(r) = rows.next()? {
                    let tid: String = r.get(0)?;
                    let pid: String = r.get(1)?;
                    let title: String = r.get(2)?;
                    let updated_at: String = r.get(3)?;
                    if seen_threads.contains(&tid) {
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
