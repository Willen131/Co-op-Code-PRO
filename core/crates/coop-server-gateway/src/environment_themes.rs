//! Validate published palettes before sending the environment configuration.
use serde_json::{Value, json};
use std::path::Path;

fn allowed(id: &str) -> bool {
    !matches!(id, "system" | "light" | "dark" | "coop-code" | "coop-chat" | "grove" | "ocean" | "ember" | "iris"
        | "coop-chat-dark" | "coop-grove" | "coop-ocean" | "coop-ember" | "coop-iris")
        && id.len() <= 48 && !id.is_empty() && !id.starts_with('-')
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn palette(value: &Value) -> bool {
    value.as_object().is_some_and(|map| map.iter().all(|(key, v)| {
        key.len() <= 64 && key.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
            && key.bytes().all(|b| b.is_ascii_alphanumeric())
            && v.as_str().is_some_and(|s| !s.trim().is_empty() && s.encode_utf16().count() <= 64)
    }))
}

fn decode(id: &str, text: &str) -> Option<Value> {
    let mut value: Value = serde_json::from_str(text).ok()?;
    let fields = value.as_object_mut()?;
    fields.retain(|k,_| matches!(k.as_str(), "name" | "appearance" | "version" | "canvas" | "accent" | "colors" | "variants" | "css"));
    let name = fields.get("name")?.as_str()?.trim();
    if name.is_empty() || name.encode_utf16().count() > 48 { return None; }
    fields.insert("name".into(), json!(name));
    if !matches!(fields.get("appearance")?.as_str()?, "light" | "dark")
        || fields.get("version").is_some_and(|v| v != 1)
        || fields.get("css").is_some_and(|v| v.as_str().is_none_or(|s|s.encode_utf16().count()>100_000))
        || fields.get("colors").is_some_and(|v| !palette(v))
        || fields.get("variants").is_some_and(|v| v.as_object().is_none_or(|variants| variants.iter().any(|(k,v)| !matches!(k.as_str(),"light"|"dark") || !palette(v))))
    { return None; }
    for key in ["accent", "canvas"] {
        if let Some(color) = fields.get(key) {
            let hex = color.as_str()?.strip_prefix('#')?;
            if !matches!(hex.len(), 3 | 6) || !hex.bytes().all(|b|b.is_ascii_hexdigit()) {return None;}
        } else if fields.get("colors").and_then(Value::as_object).is_none_or(|m|m.is_empty()) {return None;}
    }
    fields.insert("id".into(), json!(id));
    Some(value)
}

pub(crate) fn published(dir: &Path) -> Vec<Value> {
    let mut result = Vec::new();
    if !crate::ws_rpc_shell_store::owned_dir(dir) { return result; }
    let Ok(entries) = dir.read_dir() else {return result};
    let mut ids = entries.flatten().filter_map(|e| {
        let name = e.file_name().into_string().ok()?;
        let id = name.strip_suffix(".json")?;
        allowed(id).then(||id.to_owned())
    }).collect::<Vec<_>>();
    ids.sort_unstable();
    let mut bytes = 0;
    for id in ids.into_iter().take(32) {
        let path = dir.join(format!("{id}.json"));
        let Ok(Some(text)) = crate::agent_sessions::bounded_text(&path, 616_384) else {continue};
        let Some(theme) = decode(&id,&text) else {continue};
        bytes += text.len();
        if bytes > 2 * 1024 * 1024 {break;}
        result.push(theme);
    }
    result
}
