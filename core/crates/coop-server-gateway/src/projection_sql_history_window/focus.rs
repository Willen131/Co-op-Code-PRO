//! A search result is a separate, bounded window. Never advance the live history
//! cursor across the unloaded interval between this window and the latest turn.
use super::{
    Connection, Key, MAX_TURN_ITEMS_PER_PAGE, OptionalExtension, Request, Segment, Window, visible,
};

pub(super) fn needs_visibility_scan(conn: &Connection, id: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM orchestration_v2_turn_item_positions WHERE thread_id=?1)
          OR EXISTS (SELECT 1 FROM orchestration_v2_projection_runs
                     WHERE thread_id=?1 AND status IN ('rolled_back','queued','cancelled'))
          OR EXISTS (SELECT 1 FROM orchestration_v2_projection_turn_items
                     WHERE thread_id=?1 AND type='run_interrupt_result')",
        [id],
        |r| r.get(0),
    )
}

// Search identifies messages by messageId and plans by turn_item_id. Keep the
// predicate identical to the partial message_ordinal index, including json_valid.
fn target(conn: &Connection, thread: &str, entry: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT turn_item_id FROM orchestration_v2_projection_turn_items
          WHERE thread_id=?1 AND type IN ('user_message', 'assistant_message')
            AND json_valid(payload_json) AND json_extract(payload_json, '$.messageId')=?2
         UNION ALL
         SELECT turn_item_id FROM orchestration_v2_projection_turn_items
          WHERE thread_id=?1 AND turn_item_id=?2 LIMIT 1",
        (thread, entry),
        |r| r.get(0),
    )
    .optional()
}

pub(super) fn select(
    conn: &Connection,
    parts: &[Segment],
    request: &Request<'_>,
    forward: bool,
) -> rusqlite::Result<Window> {
    let mut window = Window::default();
    let mut anchor = None;
    let inclusive = !forward && request.query.through_entry_id.is_some();
    if let Some(entry) = request
        .query
        .through_entry_id
        .as_deref()
        .filter(|_| inclusive)
    {
        for part in parts {
            if let Some(item) = target(conn, &part.id, entry)? {
                anchor = Some((part.id.as_str(), item));
                break;
            }
        }
    } else if let Some(cursor) = request.cursor {
        anchor = Some((cursor.st.as_str(), cursor.si.clone()));
    }
    let Some((thread, item)) = anchor else {
        return Ok(window);
    };
    if parts.len() == 1
        && parts[0].marker.is_none()
        && parts[0].id == thread
        && !needs_visibility_scan(conn, thread)?
    {
        let Some(ordinal) = conn.query_row(
            "SELECT ordinal FROM orchestration_v2_projection_turn_items WHERE thread_id=?1 AND turn_item_id=?2",
            (thread, &item), |r| r.get::<_, i64>(0),
        ).optional()? else {
            return Ok(window);
        };
        let args = (thread, ordinal, &item);
        // Count only covering index keys. Cursor ranks supplied by clients are untrusted.
        let rank: usize = conn.query_row(
            "SELECT COUNT(*) FROM orchestration_v2_projection_turn_items
             WHERE thread_id=?1 AND (ordinal,turn_item_id)<(?2,?3)",
            args,
            |r| r.get(0),
        )?;
        let (op, order) = match (forward, inclusive) {
            (true, _) => (">", "ASC"),
            (false, true) => ("<=", "DESC"),
            (false, false) => ("<", "DESC"),
        };
        let mut stmt = conn.prepare(&format!(
            "SELECT rowid FROM orchestration_v2_projection_turn_items
             WHERE thread_id=?1 AND (ordinal,turn_item_id){op}(?2,?3)
             ORDER BY ordinal {order},turn_item_id {order}"
        ))?;
        let mut rows = stmt.query(args)?;
        while let Some(row) = rows.next()? {
            let offset = window.keys.len();
            if offset == MAX_TURN_ITEMS_PER_PAGE {
                window.more = true;
                break;
            }
            let position = if forward {
                rank + offset + 1
            } else {
                rank + usize::from(inclusive) - offset - 1
            };
            window.keys.push_front(Key {
                position,
                rowid: Some(row.get(0)?),
                segment: 0,
                deferred: None,
            });
        }
        return Ok(window);
    }
    // Fork cutoffs, rollbacks, reordered items and synthetic markers use the
    // ordinary visibility rules. Only the chosen page's payloads are hydrated.
    let mut found = false;
    visible::visit(conn, parts, |key, st, si, _| {
        let hit = st == thread && si == item;
        if forward {
            if found {
                if window.keys.len() == MAX_TURN_ITEMS_PER_PAGE {
                    window.more = true;
                    return Ok(true);
                }
                window.keys.push_front(key);
            }
        } else if !hit || inclusive {
            if window.keys.len() == MAX_TURN_ITEMS_PER_PAGE {
                window.keys.pop_front();
                window.more = true;
            }
            window.keys.push_back(key);
        }
        found |= hit;
        Ok(found && !forward)
    })?;
    if !found {
        return Ok(Window::default());
    }
    Ok(window)
}
