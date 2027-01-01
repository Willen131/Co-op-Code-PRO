//! Keep the cursor fallback cheap even for a forced range spanning many pages.
use super::{
    Connection, HistoryQuery, Key, MAX_TURN_ITEMS_PER_PAGE, Segment, ThreadHistoryCursor,
    VISIBLE_KEYS, Window,
};

pub(super) fn visit(
    conn: &Connection,
    parts: &[Segment],
    mut visit_key: impl FnMut(Key, &str, &str, &str) -> rusqlite::Result<bool>,
) -> rusqlite::Result<bool> {
    let mut position = 0;
    let mut stmt = conn.prepare(&format!(
        "{VISIBLE_KEYS} ORDER BY COALESCE(p.ordinal,i.ordinal), i.ordinal, i.turn_item_id"
    ))?;
    for (idx, part) in parts.iter().enumerate().rev() {
        let mut add = |rowid, thread: &str, id: &str, kind: &str| {
            let key = Key {
                position,
                rowid,
                segment: idx,
                deferred: None,
            };
            position += 1;
            visit_key(key, thread, id, kind)
        };
        if let Some(marker) = &part.marker
            && let (Some(src), Some(mid)) = (
                marker["sourceThreadId"].as_str(),
                marker["sourceItemId"].as_str(),
            )
            && add(None, src, mid, "fork")?
        {
            return Ok(true);
        }
        let mut rows = stmt.query((&part.id, part.through, part.import))?;
        while let Some(row) = rows.next()? {
            if add(
                Some(row.get(0)?),
                &part.id,
                row.get_ref(1)?.as_str()?,
                row.get_ref(2)?.as_str()?,
            )? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub(super) fn visible_window(
    conn: &Connection,
    parts: &[Segment],
    query: &HistoryQuery,
    cursor: Option<&ThreadHistoryCursor>,
) -> rusqlite::Result<Window> {
    let mut window = Window::default();
    // The positional fallback is used only if no visible row matches the identity.
    let mut fallback = None;
    let anchored = visit(conn, parts, |key, thread, id, kind| {
        let position = key.position;
        let anchor = cursor.filter(|c| c.st == thread && c.si == id);
        if anchor.is_none() && cursor.is_some_and(|c| c.p == position) {
            fallback = Some(window.clone());
        }
        if anchor.is_some_and(|c| c.inclusive != Some(true)) {
            return Ok(true);
        }
        if !query.hides(kind) {
            if query.through_entry_id.as_deref() == Some(id) {
                if query.view.as_deref() == Some("work") {
                    // The work anchor is an inclusive lower bound. Rows
                    // preceding it do not count as another work page.
                    window.keys.clear();
                    window.more = false;
                } else {
                    window.target = Some(position);
                }
            }
            if window.target.is_none() && window.keys.len() == MAX_TURN_ITEMS_PER_PAGE {
                window.keys.pop_front();
                window.more = true;
            }
            // Limit older context plus forced keys to two pages in total.
            // Replay only long forced ranges after resolving the cursor identity.
            if window.keys.len() == 2 * MAX_TURN_ITEMS_PER_PAGE {
                window.overflow_end = Some(position);
            } else {
                window.keys.push_back(key);
            }
        }
        Ok(anchor.is_some())
    })?;
    if anchored {
        Ok(window)
    } else {
        Ok(fallback.unwrap_or(window))
    }
}
