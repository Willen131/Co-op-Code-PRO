use crate::SqliteError;
use rusqlite::Connection;
use serde_json::Value;

pub(super) fn migrate(db: &Connection) -> Result<(), SqliteError> {
    for (table, key, predicate) in [
        ("orchestration_v2_projection_turn_items", "rowid", "type='dynamic_tool'"),
        ("orchestration_events", "sequence", "application_event_version=2 AND aggregate_kind='thread'
            AND event_type='turn-item.updated' AND json_extract(payload_json,'$.type')='dynamic_tool'"),
    ] {
        let mut scan = db.prepare(&format!("SELECT {key} FROM {table} WHERE {key}>?1
            AND instr(payload_json,'image')>0 AND json_valid(payload_json) AND {predicate}
            ORDER BY {key} LIMIT 200"))?;
        let mut fetch = db.prepare(&format!("SELECT payload_json FROM {table} WHERE {key}=?1"))?;
        let mut update = db.prepare(&format!("UPDATE {table} SET payload_json=?2 WHERE {key}=?1"))?;
        let mut after = 0i64;
        loop {
            let ids = scan.query_map([after], |r| r.get::<_, i64>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            if ids.is_empty() {
                break;
            }
            for id in ids {
                after = id;
                let text: String = fetch.query_row([id], |r| r.get(0))?;
                let mut item: Value = serde_json::from_str(&text)
                    .map_err(|error| SqliteError::from_sqlite_code(0, error.to_string()))?;
                if item["type"] == "dynamic_tool"
                    && let Some(output) = item.get_mut("output")
                    && strip(output, "", 0, true, &mut 0) {
                    update.execute((id, item.to_string()))?;
                }
            }
        }
    }
    Ok(())
}

fn served(value: &Value, seen: &mut usize) -> bool {
    if *seen >= 8 || value["type"] != "image" {
        return false;
    }
    let source = &value["source"];
    let (mime, data) = if source.is_object() || source.is_array() {
        if source["type"] != "base64" {
            return false;
        }
        (&source["media_type"], &source["data"])
    } else {
        (&value["mimeType"], &value["data"])
    };
    let Some(mime) = mime.as_str() else {
        return false;
    };
    if !matches!(
        mime.to_ascii_lowercase().as_str(),
        "image/gif" | "image/jpeg" | "image/png" | "image/webp"
    ) {
        return false;
    }
    *seen += 1;
    data.as_str()
        .is_none_or(|s| s.len() <= (10_usize * 1024 * 1024).div_ceil(3) * 4)
}

fn image_mime(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|s| s.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("image/")))
}

fn body_size(value: &Value) -> Option<usize> {
    let encoded = value.as_str()?;
    let body = encoded.trim_end_matches('=');
    (encoded.len() >= 64
        && encoded.len() - body.len() <= 2
        && body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+/_-".contains(&b)))
    .then_some(body.len() * 3 / 4)
}

fn strip(value: &mut Value, key: &str, depth: usize, block: bool, seen: &mut usize) -> bool {
    if depth > 32 {
        return false;
    }
    let mut changed = false;
    if let Value::Array(entries) = value {
        for entry in entries {
            changed |= strip(entry, "", depth + 1, block, seen);
        }
        return changed;
    }
    let has_content = depth == 0 && value["content"].is_array();
    if block && !has_content && served(value, seen) {
        return false;
    }
    let Value::Object(fields) = value else {
        return false;
    };
    let kind = fields.get("type");
    let image = key == "image"
        || kind.is_some_and(|v| v == "image")
        || (kind.is_none_or(|v| v == "base64" || image_mime(v))
            && ["mimeType", "mime_type", "media_type", "type"]
                .iter()
                .any(|k| fields.get(*k).is_some_and(image_mime)));
    let mut size = None;
    fields.retain(|field, entry| {
        if image
            && matches!(field.as_str(), "data" | "blob" | "base64")
            && let Some(bytes) = body_size(entry)
        {
            size = Some(bytes);
            return false;
        }
        changed |= strip(
            entry,
            field,
            depth + 1,
            has_content && field == "content",
            seen,
        );
        true
    });
    if let Some(bytes) = size {
        fields.insert("sizeBytes".into(), bytes.into());
        changed = true;
    }
    changed
}
