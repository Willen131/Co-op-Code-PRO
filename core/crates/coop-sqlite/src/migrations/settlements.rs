use rusqlite::Connection;
use std::collections::HashMap;

#[derive(PartialEq, Eq, Clone, Copy)]
enum Status {
    Running,
    Completed,
    Interrupted,
}

pub(super) fn migrate(db: &Connection) -> rusqlite::Result<()> {
    let sweeps = db
        .prepare(include_str!("sweeps.sql"))?
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, cutoff) in sweeps {
        let mut latest: Option<String> = db.query_row(
            "SELECT (
            SELECT created_at FROM projection_thread_messages WHERE thread_id=?1 AND role='user'
            AND julianday(created_at)<=julianday(?2) ORDER BY julianday(created_at) DESC LIMIT 1
        )",
            (&id, &cutoff),
            |r| r.get(0),
        )?;
        let mut compare = db.prepare(
            "SELECT julianday(?1)<=julianday(?2) AND
            (?3 IS NULL OR julianday(?1)>julianday(?3))",
        )?;
        let mut record = |time: Option<String>| -> rusqlite::Result<()> {
            if time.is_some()
                && compare.query_row((&time, &cutoff, &latest), |r| r.get::<_, Option<bool>>(0))?
                    == Some(true)
            {
                latest = time;
            }
            Ok(())
        };
        let mut stmt = db.prepare("SELECT event_type,json_extract(payload_json,'$.turnId'),
            json_extract(payload_json,'$.createdAt'),json_extract(payload_json,'$.updatedAt'),
            json_extract(payload_json,'$.completedAt'),json_extract(payload_json,'$.role'),
            json_extract(payload_json,'$.streaming'),json_extract(payload_json,'$.session.status'),
            json_extract(payload_json,'$.session.activeTurnId'),
            CASE WHEN julianday(json_extract(payload_json,'$.session.updatedAt')) IS NOT NULL
                THEN json_extract(payload_json,'$.session.updatedAt') ELSE occurred_at END,
            json_extract(payload_json,'$.checkpointTurnCount'),coalesce(json_extract(payload_json,'$.turnCount'),0),occurred_at
            FROM orchestration_events WHERE aggregate_kind='thread' AND stream_id=?1
            AND application_event_version=1 AND event_type IN (
                'thread.created','thread.turn-start-requested','thread.session-set',
                'thread.message-sent','thread.turn-interrupt-requested',
                'thread.turn-diff-completed','thread.reverted')
            ORDER BY sequence")?;
        let mut rows = stmt.query([&id])?;
        let mut turns: HashMap<String, (Status, Option<i64>)> = HashMap::new();
        let mut active: Option<String> = None;
        use Status::*;
        while let Some(row) = rows.next()? {
            let turn: Option<String> = row.get(1)?;
            match row.get::<_, String>(0)?.as_str() {
                "thread.created" => {
                    turns.clear();
                    active = None;
                }
                "thread.turn-start-requested" => record(row.get(2)?)?,
                "thread.session-set" => {
                    let status: Option<String> = row.get(7)?;
                    active = if status.as_deref() == Some("running") {
                        row.get(8)?
                    } else {
                        None
                    };
                    if active.is_some()
                        || matches!(
                            status.as_deref(),
                            Some("idle" | "ready" | "error" | "interrupted" | "stopped")
                        )
                    {
                        for (key, (state, _)) in &mut turns {
                            if *state == Running && Some(key) != active.as_ref() {
                                *state =
                                    if matches!(status.as_deref(), Some("interrupted" | "stopped"))
                                    {
                                        Interrupted
                                    } else {
                                        Completed
                                    };
                                record(row.get(9)?)?;
                            }
                        }
                    }
                    if let Some(key) = &active {
                        if let Some((state, _)) = turns.get_mut(key) {
                            if *state == Interrupted {
                                *state = Running;
                            }
                        } else {
                            turns.insert(key.clone(), (Running, None));
                            record(row.get(12)?)?;
                        }
                    }
                }
                "thread.message-sent"
                    if row.get::<_, Option<String>>(5)?.as_deref() == Some("assistant") =>
                {
                    let Some(key) = turn else { continue };
                    record(row.get(2)?)?;
                    let (state, _) = turns.entry(key.clone()).or_insert((Running, None));
                    if row.get::<_, Option<bool>>(6)? == Some(false)
                        && active.as_ref() != Some(&key)
                        && *state == Running
                    {
                        *state = Completed;
                        record(row.get(3)?)?;
                    }
                }
                "thread.turn-interrupt-requested" => {
                    let Some(key) = turn else { continue };
                    record(row.get(2)?)?;
                    turns.entry(key).or_insert((Interrupted, None)).0 = Interrupted;
                }
                "thread.turn-diff-completed" => {
                    let Some(key) = turn else { continue };
                    record(row.get(4)?)?;
                    let (state, checkpoint) = turns.entry(key.clone()).or_insert((Running, None));
                    if active.as_ref() != Some(&key) && *state != Interrupted {
                        *state = Completed;
                    }
                    *checkpoint = row.get(10)?;
                }
                "thread.reverted" => {
                    let count: i64 = row.get(11)?;
                    turns.retain(|_, (_, checkpoint)| checkpoint.is_some_and(|n| n <= count));
                }
                _ => {}
            }
        }
        for sql in include_str!("repair.sql")
            .split_terminator(';')
            .filter(|s| !s.trim().is_empty())
        {
            db.execute(sql, (&id, &cutoff, &latest))?;
        }
    }
    Ok(())
}
