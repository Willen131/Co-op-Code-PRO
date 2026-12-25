use rusqlite::Connection;
use std::collections::BTreeMap;

fn decode(input: &str) -> Option<String> {
    let mut out = Vec::new();
    let mut bytes = input.bytes();
    while let Some(byte) = bytes.next() {
        out.push(match byte {
            b'+' => b' ',
            b'%' => {
                let high = char::from(bytes.next()?).to_digit(16)?;
                let low = char::from(bytes.next()?).to_digit(16)?;
                (high * 16 + low) as u8
            }
            other => other,
        });
    }
    String::from_utf8(out).ok()
}

fn citation(href: &str) -> Option<String> {
    let (path, query) = href.split_once('?')?;
    if path.split('/').count() != 3 || href.contains('#') || href.contains(char::is_whitespace) {
        return None;
    }
    for id in path.split('/') {
        if id.is_empty() || decode(id)?.encode_utf16().count() > 4096 {
            return None;
        }
    }
    let mut params = BTreeMap::new();
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=')?;
        if params.insert(key, decode(value)?).is_some() {
            return None;
        }
    }
    let mut text = params.remove("text")?;
    let start: u64 = params.remove("start")?.parse().ok()?;
    let end: u64 = params.remove("end")?.parse().ok()?;
    if start >= end
        || end > 9_007_199_254_740_991
        || text.trim().is_empty()
        || text.encode_utf16().count() > 8000
        || params.remove("prefix")?.encode_utf16().count() > 32
        || params.remove("suffix")?.encode_utf16().count() > 32
    {
        return None;
    }
    if let Some(comment) = params.remove("comment") {
        if comment.encode_utf16().count() > 8000 {
            return None;
        }
        text.push_str("\nComment: ");
        text.push_str(&comment);
    }
    params.is_empty().then_some(text)
}

fn readable(mut input: &str) -> String {
    let mut output = String::new();
    while let Some((prefix, link)) = input.split_once('[') {
        output.push_str(prefix);
        input = link;
        if let Some((label, target)) = link.split_once("](")
            && !label.contains([']', '\n'])
            && let Some((url, tail)) = target.split_once(')')
            && !url.contains(char::is_whitespace)
        {
            if label == "Assistant quote"
                && let Some(text) = url.strip_prefix("coop-citation://v1/").and_then(citation)
            {
                output.push_str(&text);
            } else {
                output.push('[');
                output.push_str(&label.replace("\\_", "_").replace("\\*", "*"));
                output.push_str("](");
                output.push_str(url);
                output.push(')');
            }
            input = tail;
        } else {
            output.push('[');
        }
    }
    output.push_str(input);
    output
}

pub(super) fn migrate(db: &Connection) -> rusqlite::Result<()> {
    let mut scan = db.prepare(
        "SELECT message_id,json_extract(payload_json,'$.text')
        FROM orchestration_v2_projection_messages WHERE message_id>?1
        AND payload_json LIKE '%coop-citation://%' AND json_type(payload_json,'$.text')='text'
        ORDER BY message_id LIMIT 500",
    )?;
    let mut update = db.prepare(
        "UPDATE orchestration_v2_projection_messages
        SET search_text=?2 WHERE message_id=?1",
    )?;
    let mut after = String::new();
    loop {
        let rows = scan
            .query_map([&after], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if rows.is_empty() {
            break;
        }
        for (id, text) in rows {
            let plain = readable(&text);
            if plain != text {
                update.execute((&id, plain))?;
            }
            after = id;
        }
    }
    Ok(())
}
