//! Rebuild the IPC/WS annotation from allowlisted fields. No page-provided IDs,
//! send actions, screenshots, form values, HTML attributes or arbitrary metadata.
use serde_json::{Value, json};

const INVALID: &str = "Invalid picker selection";

fn sensitive(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    [
        "password",
        "passwd",
        "secret",
        "token",
        "authorization",
        "bearer ",
        "cookie",
        "api_key",
        "api-key",
        "apikey",
        "private key",
        "ghp_",
        "github_pat_",
        "akia",
        "xoxb-",
        "sessionid",
        "session_id",
        "credential",
        "data:",
        "javascript:",
    ]
    .iter()
    .any(|key| lower.contains(key))
        || lower
            .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_'))
            .any(|part| {
                part.starts_with("sk-")
                    || part.starts_with("eyj")
                    || part.len() >= 32 && part.contains(|ch: char| ch.is_ascii_digit())
            })
        || s.split(|c: char| !c.is_ascii_digit() && !matches!(c, ' ' | '-'))
            .any(|part| part.bytes().filter(u8::is_ascii_digit).count() >= 13)
}

fn clean(v: &Value, max: usize) -> Option<&str> {
    v.as_str().map(str::trim).filter(|s| {
        !s.is_empty()
            && s.len() <= max
            && !s.chars().any(char::is_control)
            && !s.contains(['<', '>', '@', '?', '='])
            && !s.contains("://")
            && !sensitive(s)
    })
}

fn clean_text(v: &Value, max: usize) -> Option<String> {
    let raw = v.as_str()?;
    if raw.len() > max
        || raw
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return None;
    }
    let normalized = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty()
        || normalized.len() > max
        || normalized.contains("://")
        || sensitive(&normalized)
    {
        return None;
    }
    Some(normalized)
}

fn escape_html_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

fn url(v: &Value) -> Option<String> {
    let s = v.as_str()?.split(['?', '#']).next()?;
    if s == "about:blank" {
        return Some(s.into());
    }
    let (scheme, tail) = s.split_once("://")?;
    if !matches!(scheme, "http" | "https")
        || s.len() > 2048
        || s.contains(['\\', '<', '>'])
        || s.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let (authority, path) = tail.split_at(tail.find('/').unwrap_or(tail.len()));
    let host = authority.rsplit('@').next()?;
    if host.is_empty()
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-:[]_".contains(&b))
    {
        return None;
    }
    let path = if sensitive(path) || path.contains(['@', '=', '%', ';', ':']) {
        ""
    } else {
        path
    };
    if sensitive(host) {
        return None;
    }
    Some(format!("{scheme}://{host}{path}"))
}

fn selector(value: &Value) -> Option<&str> {
    let s = value
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 2048 && !sensitive(s))?;
    let simple = |s: &str| {
        s.chars()
            .all(|c| c.is_alphanumeric() || " ._:#->()+*".contains(c))
    };
    let mut parts = s.split('[');
    if !simple(parts.next()?) {
        return None;
    }
    for part in parts {
        let (attr, rest) = part.split_once(']')?;
        let (name, val) = attr.split_once('=')?;
        let val = val.strip_prefix('"')?.strip_suffix('"')?;
        if !matches!(name, "data-testid" | "data-test-id" | "data-cy")
            || !simple(val)
            || !simple(rest)
        {
            return None;
        }
    }
    Some(s)
}

fn filename(v: &Value) -> Option<String> {
    let raw = v
        .as_str()
        .filter(|s| s.len() <= 4096)?
        .split(['?', '#'])
        .next()?
        .replace('\\', "/");
    if raw.starts_with("data:") || raw.starts_with("javascript:") {
        return None;
    }
    let path = if let Some((_, src)) = raw.rsplit_once("/src/") {
        format!("src/{src}")
    } else if raw.starts_with("src/") {
        raw
    } else {
        raw.rsplit('/').next()?.to_owned()
    };
    (!path.is_empty()
        && path.len() <= 1024
        && !path.contains("..")
        && !sensitive(&path)
        && path
            .chars()
            .all(|c| c.is_alphanumeric() || "/._- ()[]".contains(c)))
    .then_some(path)
}

fn frame(v: &Value) -> Option<Value> {
    let file = filename(&v["fileName"]);
    let name = clean(&v["functionName"], 256);
    let number = |k: &str| v[k].as_u64().filter(|&n| n <= u32::MAX.into());
    (file.is_some() || name.is_some()).then(|| {
        json!({
            "functionName":name, "fileName":file, "lineNumber":number("lineNumber"),
            "columnNumber":number("columnNumber")
        })
    })
}

fn styles(v: &Value) -> String {
    let mut out = String::new();
    let Some(css) = v.as_str().filter(|s| s.len() <= 16384) else {
        return out;
    };
    for declaration in css.split([';', '\n']).take(128) {
        let Some((name, value)) = declaration.split_once(':') else {
            continue;
        };
        let name = name.trim();
        let value = value.trim();
        if !matches!(
            name,
            "display"
                | "position"
                | "box-sizing"
                | "width"
                | "height"
                | "margin"
                | "padding"
                | "border"
                | "border-radius"
                | "overflow"
                | "z-index"
                | "flex-direction"
                | "justify-content"
                | "align-items"
                | "gap"
                | "grid-template-columns"
                | "grid-template-rows"
                | "font-family"
                | "font-size"
                | "font-weight"
                | "line-height"
                | "text-align"
                | "color"
                | "background-color"
                | "opacity"
                | "box-shadow"
                | "visibility"
                | "cursor"
        ) || value.len() > 256
            || value.to_ascii_lowercase().contains("url")
            || !value
                .chars()
                .all(|c| c.is_alphanumeric() || " .#%,-()/".contains(c))
            || sensitive(declaration)
            || out.len() + name.len() + value.len() + 4 > 8000
        {
            continue;
        }
        out.push_str(name);
        out.push_str(": ");
        out.push_str(value);
        out.push_str("; ");
    }
    out.truncate(out.trim_end().len());
    out
}

fn html(tag: &str, entry: &Value) -> String {
    // A snippet can contain nested controls and event handlers. Reconstruct a
    // text-only preview instead of attempting to parse hostile markup with regex.
    let html = entry["htmlPreview"].as_str().unwrap_or_default();
    let protected = matches!(
        tag,
        "input" | "textarea" | "select" | "option" | "script" | "style" | "iframe"
    ) || html.len() > 16384
        || {
            let lower = html.to_ascii_lowercase();
            [
                "<input",
                "<textarea",
                "<select",
                "contenteditable",
                "<script",
                "<style",
                "password",
            ]
            .iter()
            .any(|s| lower.contains(s))
        };
    let text = if protected {
        String::new()
    } else {
        clean_text(&entry["text"], 1024).unwrap_or_default()
    };
    format!("<{tag}>{}</{tag}>", escape_html_text(&text))
}

fn rect(v: &Value) -> Option<Value> {
    let mut rect = json!({});
    for key in ["x", "y", "width", "height"] {
        let n = v[key].as_f64()?;
        if n.abs() > 10_000_000. || (matches!(key, "width" | "height") && n < 0.) {
            return None;
        }
        rect[key] = v[key].clone();
    }
    Some(rect)
}

/// ID and timestamp come from the host. Cancellation is a successful null result.
pub fn submission(raw: &Value, id: &str, now: &str) -> Result<Value, &'static str> {
    if raw.is_null() {
        return Ok(Value::Null);
    }
    let entries = raw["elements"]
        .as_array()
        .filter(|v| (1..=20).contains(&v.len()))
        .ok_or(INVALID)?;
    let page_url = url(&raw["url"]).unwrap_or_default();
    let title = clean_text(&raw["title"], 512);
    let mut elements = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let tag = clean(&entry["tagName"], 128)
            .filter(|s| {
                s.as_bytes()[0].is_ascii_alphabetic()
                    && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
            .ok_or(INVALID)?
            .to_ascii_lowercase();
        let selector = selector(&entry["selector"]);
        let element_url = url(&entry["url"]);
        let element_title = clean_text(&entry["title"], 512).or_else(|| title.clone());
        let stack: Vec<_> = entry["stack"]
            .as_array()
            .into_iter()
            .flatten()
            .take(16)
            .filter_map(frame)
            .collect();
        elements.push(json!({
            "id":format!("{id}-{index}"),"rect":rect(&entry["rect"]).ok_or(INVALID)?,
            "element":{"pageUrl":element_url.as_ref().unwrap_or(&page_url),"pageTitle":element_title,"tagName":tag,"selector":selector,
                "htmlPreview":html(&tag,entry),"styles":styles(&entry["styles"]),
                "componentName":clean(&entry["componentName"],256),"source":frame(&entry["source"]),
                "stack":stack,"pickedAt":now}
        }));
    }
    Ok(json!({"submission":"attach","annotation":{
        "id":id,"pageUrl":page_url,"pageTitle":title,"comment":"","elements":elements,
        "regions":[],"strokes":[],"styleChanges":[],"screenshot":null,"createdAt":now
    }}))
}
