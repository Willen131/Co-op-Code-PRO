use super::*;

struct Entry {
    id: String,
    requested: i64,
    text: Option<String>,
}

impl Entry {
    fn render(self, limit: usize) -> Option<Value> {
        let text = self.text?;
        let mut chars = text.chars();
        let prefix: String = chars.by_ref().take(limit).collect();
        Some(json!({"queuedRunId":self.id,"text":prefix,"truncated":chars.next().is_some()}))
    }
}

const QUEUED: &str = "SELECT r.run_id,unixepoch(r.requested_at,'subsec')*1000,
              json_type(m.payload_json,'$.delegatedCompletion') IS NOT NULL,
              substr(json_extract(m.payload_json,'$.text'),1,?3)
       FROM orchestration_v2_projection_threads t
       LEFT JOIN orchestration_v2_projection_runs r
         ON r.thread_id=t.thread_id AND r.status='queued' AND (?2 IS NULL OR r.run_id=?2)
       LEFT JOIN orchestration_v2_projection_messages m
         ON m.thread_id=r.thread_id AND m.message_id=json_extract(r.payload_json,'$.userMessageId')
       WHERE t.thread_id=?1 AND t.deleted_at IS NULL
       ORDER BY coalesce(json_extract(r.payload_json,'$.queuePosition'),r.ordinal),r.ordinal";

pub(super) fn read(shell: &ShellStore, tid: &str, args: &Value) -> ResultValue {
    let single = args["action"] == "read";
    let run_id = if single {
        Some(required(args, "queuedRunId")?)
    } else {
        None
    };
    let bound = if single { 16000 } else { 1000 };
    let (messages, completions) = shell
        .sqlite()
        .read(|db| {
            let mut query = db.prepare(QUEUED)?;
            let mut rows = query.query(rusqlite::params![tid, run_id, bound + 1])?;
            let mut messages = Vec::new();
            let mut completions = Vec::new();
            let mut found = false;
            while let Some(row) = rows.next()? {
                found = true;
                let Some(id) = row.get::<_, Option<String>>(0)? else {
                    continue;
                };
                let group = if row.get::<_, bool>(2)? {
                    &mut completions
                } else {
                    &mut messages
                };
                group.push(Entry {
                    id,
                    requested: row.get::<_, f64>(1)?.round() as i64,
                    text: row.get(3)?,
                });
            }
            if !found {
                return Err(rusqlite::Error::QueryReturnedNoRows.into());
            }
            Ok((messages, completions))
        })
        .map_err(|_| invalid("Thread queue unavailable."))?;
    if single {
        return messages
            .into_iter()
            .chain(completions)
            .next()
            .and_then(|e| e.render(bound))
            .ok_or_else(|| invalid("The queued message was not found."));
    }
    let len = messages.len() + completions.len();
    let start = args["cursor"].as_u64().unwrap_or(0).min(len as u64) as usize;
    let end = (start + args["limit"].as_u64().unwrap_or(20).clamp(1, 100) as usize).min(len);
    let items: Vec<_> = delivery_order(messages, completions)
        .skip(start)
        .take(end - start)
        .filter_map(|e| e.render(bound))
        .collect();
    Ok(json!({"items":items,"nextCursor":(end<len).then_some(end)}))
}

// A manual reorder changes only its own group. Compare the two heads by request time.
fn delivery_order(messages: Vec<Entry>, completions: Vec<Entry>) -> impl Iterator<Item = Entry> {
    let mut messages = messages.into_iter().peekable();
    let mut completions = completions.into_iter().peekable();
    std::iter::from_fn(move || match (messages.peek(), completions.peek()) {
        (Some(m), Some(c)) if c.requested <= m.requested => completions.next(),
        (Some(_), _) => messages.next(),
        _ => completions.next(),
    })
}

pub(super) fn write(shell: &ShellStore, tid: &str, args: &Value) -> ResultValue {
    let mut cmd = json!({"threadId":tid,"runId":required(args,"queuedRunId")?,
        "commandId":format!("mcp:queue:{}",random_hex(16))});
    cmd["type"] = match required(args, "action")? {
        "cancel" => json!("queued-run.cancel"),
        "edit" => {
            cmd["text"] = json!(required(args, "text")?);
            json!("queued-run.edit")
        }
        "reorder" => {
            cmd["beforeRunId"] = args
                .get("beforeRunId")
                .cloned()
                .ok_or_else(|| invalid("Missing beforeRunId."))?;
            json!("queued-run.reorder")
        }
        _ => return Err(invalid("Unsupported queue action.")),
    };
    shell
        .dispatch_command(&cmd)
        .map_err(|_| invalid("Queued message cannot be changed."))
}

#[cfg(test)]
#[test]
fn completions_interleave_without_resorting_user_messages() {
    let entry = |requested| Entry {
        id: String::new(),
        requested,
        text: None,
    };
    let order = delivery_order(vec![entry(30), entry(10)], vec![entry(20), entry(40)]);
    assert_eq!(
        order.map(|e| e.requested).collect::<Vec<_>>(),
        [20, 30, 10, 40]
    );
}
