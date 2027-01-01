//! Scan in reverse display order. Retain only the page and one undecided group.
use coop_orchestrator::{DEFERRED_WORK_ITEM_TYPES, THREAD_HISTORY_INLINE_WORK_ITEM_LIMIT};
use rusqlite::{Connection, Rows};
use serde_json::json;

use super::super::encode_cursor;
use super::{
    HistoryQuery, Key, MAX_TURN_ITEMS_PER_PAGE, Request, Segment, ThreadHistoryCursor,
    VISIBLE_KEYS, Window, visible_window,
};

#[path = "projection_sql_history_eligibility.rs"]
mod eligibility;
use eligibility::{Eligibility, GroupId};

struct Group {
    id: GroupId,
    keys: Vec<Key>,
    count: usize,
    end: ThreadHistoryCursor,
    last_ordinal: i64,
    first_ordinal: i64,
}

impl Group {
    fn push(&mut self, key: Key) {
        self.count += 1;
        if self.count > THREAD_HISTORY_INLINE_WORK_ITEM_LIMIT {
            self.keys.clear();
        }
        self.keys.push(key);
    }
}

pub(super) struct Scan<'a> {
    request: &'a Request<'a>,
    eligibility: Eligibility<'a>,
    remaining: usize,
    start: Option<i64>,
    pending: Option<Group>,
    window: Window,
}

impl<'a> Scan<'a> {
    pub(super) fn new(
        conn: &'a Connection,
        request: &'a Request<'a>,
        count: usize,
    ) -> rusqlite::Result<Self> {
        Ok(Self {
            request,
            eligibility: Eligibility::new(conn)?,
            remaining: count,
            start: None,
            pending: None,
            window: Window::default(),
        })
    }

    fn emit(&mut self, key: Key) {
        if self.window.keys.len() == MAX_TURN_ITEMS_PER_PAGE {
            self.window.more = true;
        } else {
            self.window.keys.push_front(key);
        }
    }

    fn flush(&mut self) {
        let Some(mut group) = self.pending.take() else {
            return;
        };
        if group.count > THREAD_HISTORY_INLINE_WORK_ITEM_LIMIT
            && let Some(anchor) = group.keys.first_mut()
        {
            anchor.deferred = Some(json!({
                "cursor": encode_cursor(&group.end),
                "itemCount": group.count,
                "lastOrdinal": group.last_ordinal,
            }));
        }
        for key in group.keys {
            self.emit(key);
        }
    }

    fn key(&mut self, rowid: Option<i64>, segment: usize) -> rusqlite::Result<Key> {
        self.remaining = self
            .remaining
            .checked_sub(1)
            .ok_or(rusqlite::Error::InvalidQuery)?;
        Ok(Key {
            position: self.remaining,
            rowid,
            segment,
            deferred: None,
        })
    }

    fn add_candidate(
        &mut self,
        key: Key,
        thread: &str,
        id: String,
        candidate: (GroupId, i64),
    ) -> rusqlite::Result<()> {
        let (group_id, ordinal) = candidate;
        if self
            .pending
            .as_ref()
            .is_some_and(|g| g.id != group_id || ordinal > g.first_ordinal)
        {
            self.flush();
        }
        let group = self.pending.get_or_insert_with(|| Group {
            id: group_id,
            keys: Vec::new(),
            count: 0,
            end: ThreadHistoryCursor {
                v: 1,
                seq: self.request.sequence,
                st: thread.to_owned(),
                si: id,
                p: key.position,
                inclusive: Some(true),
            },
            last_ordinal: ordinal,
            first_ordinal: ordinal,
        });
        if group.count == THREAD_HISTORY_INLINE_WORK_ITEM_LIMIT
            && self.eligibility.blocked(thread, &group.id)?
        {
            self.flush();
            self.emit(key);
            return Ok(());
        }
        group.first_ordinal = ordinal;
        group.push(key);
        Ok(())
    }

    pub(super) fn read(
        &mut self,
        rows: &mut Rows<'_>,
        segment: usize,
        thread: &str,
    ) -> rusqlite::Result<bool> {
        let query = self.request.query;
        let mut batch = Vec::with_capacity(MAX_TURN_ITEMS_PER_PAGE);
        let mut ids = Vec::with_capacity(MAX_TURN_ITEMS_PER_PAGE);
        loop {
            while batch.len() < MAX_TURN_ITEMS_PER_PAGE {
                let Some(row) = rows.next()? else { break };
                let rowid = row.get(0)?;
                if self.start.is_some_and(|start| start != rowid) {
                    continue;
                }
                self.start = None;
                let id = row.get_ref(1)?.as_str()?;
                let key = self.key(Some(rowid), segment)?;
                let kind = row.get_ref(2)?.as_str()?;
                let hidden = query.hides(kind);
                if !hidden && DEFERRED_WORK_ITEM_TYPES.contains(&kind) {
                    ids.push(rowid);
                }
                batch.push((key, rowid, id.to_owned(), hidden));
            }
            let last = batch.len() < MAX_TURN_ITEMS_PER_PAGE;
            let mut candidates = self.eligibility.candidates(&ids, thread)?;
            ids.clear();
            for (key, rowid, id, hidden) in batch.drain(..) {
                if let Some(candidate) = candidates.remove(&rowid) {
                    self.add_candidate(key, thread, id, candidate)?;
                } else {
                    self.flush();
                    if !hidden {
                        self.emit(key);
                    }
                }
                if self.window.more {
                    return Ok(true);
                }
            }
            if last {
                self.flush();
                return Ok(self.window.more);
            }
        }
    }

    pub(super) fn finish(mut self) -> Window {
        self.flush();
        self.window
    }
}

// Forks, reordered items and hidden rows need the same identity-first relocation
// as ordinary history. Locate the upper key before walking backwards from it.
pub(super) fn visible_page(
    conn: &Connection,
    parts: &[Segment],
    request: &Request<'_>,
) -> rusqlite::Result<Window> {
    let mut prefix = visible_window(conn, parts, &HistoryQuery::default(), request.cursor)?;
    let Some(upper) = prefix.keys.pop_back() else {
        return Ok(Window::default());
    };
    let mut scan = Scan::new(conn, request, upper.position + 1)?;
    scan.start = upper.rowid;
    let mut stmt = conn.prepare(&format!(
        "{VISIBLE_KEYS} ORDER BY COALESCE(p.ordinal,i.ordinal) DESC, i.ordinal DESC, i.turn_item_id DESC"
    ))?;
    for (idx, part) in parts.iter().enumerate().skip(upper.segment) {
        if idx != upper.segment || upper.rowid.is_some() {
            let mut rows = stmt.query((&part.id, part.through, part.import))?;
            if scan.read(&mut rows, idx, &part.id)? {
                break;
            }
        }
        if part.marker.is_some() {
            let key = scan.key(None, idx)?;
            scan.emit(key);
            if scan.window.more {
                break;
            }
        }
    }
    Ok(scan.finish())
}
