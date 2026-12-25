//! @layer L3
//! @purpose Project and global Markdown memory RPCs.
//! @invariants The gateway checks session scopes before dispatch. Promotions and saves share a writer lock.

use crate::GatewayError;
use coop_sqlite::SqliteKernel;
use parking_lot::Mutex;
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::{fmt::Write, path::Path};

mod extraction;
mod storage;
pub(crate) use extraction::extract;
#[cfg(test)]
mod tests;

type Result<T> = std::result::Result<T, GatewayError>;
static WRITER: Mutex<()> = Mutex::new(());

fn invalid(reason: impl Into<String>) -> GatewayError {
    GatewayError::BadRequest {
        reason: reason.into(),
    }
}

fn required<'a>(payload: &'a Value, key: &str) -> Result<&'a str> {
    payload[key]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid(format!("Missing or invalid {key}.")))
}

fn scope(payload: &Value) -> Result<Option<&str>> {
    let legacy = payload
        .get("projectId")
        .map(|_| required(payload, "projectId"))
        .transpose()?;
    match payload.get("scope") {
        Some(s) if s["kind"] == "global" => Ok(None),
        Some(s) if s["kind"] == "project" => required(s, "projectId").map(Some),
        None if legacy.is_some() => Ok(legacy),
        _ => Err(invalid("Memory scope or projectId is required.")),
    }
}

fn filename(id: &str) -> Result<String> {
    let lower = id.to_ascii_lowercase();
    let device = lower.split('.').next().unwrap_or_default().trim_end();
    if id == "."
        || id.contains("..")
        || id.contains(['\0', '/', '\\'])
        || matches!(lower.as_str(), "_global" | "_global.md")
        || matches!(device, "con" | "prn" | "aux" | "nul")
        || matches!(
            device.as_bytes(),
            [b'c', b'o', b'm', b'0'..=b'9'] | [b'l', b'p', b't', b'0'..=b'9']
        )
    {
        return Err(invalid("Invalid project identifier for memory storage."));
    }
    let mut name = String::new();
    for b in id.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            name.push(char::from(b));
        } else {
            let _ = write!(name, "%{b:02X}");
        }
    }
    name.push_str(".md");
    Ok(name)
}

fn strip_marker(line: &str, promote: bool) -> &str {
    let line = line.trim();
    let text = line
        .strip_prefix(['-', '*', '+'])
        .filter(|s| s.starts_with(char::is_whitespace))
        .map(str::trim_start)
        .unwrap_or(line);
    let rest = text.trim_start_matches(|c: char| c.is_ascii_digit());
    if rest.len() < text.len()
        && let Some(tail) = rest
            .strip_prefix('.')
            .or_else(|| rest.strip_prefix(')').filter(|_| promote))
        && tail.starts_with(char::is_whitespace)
    {
        return tail.trim_start();
    }
    text
}

fn entries(content: &str) -> Vec<Value> {
    content
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| strip_marker(line, false))
        .enumerate()
        .map(|(i, text)| json!({"id":format!("mem-{}",i+1),"text":text}))
        .collect()
}

fn truncate(content: &str, max: usize) -> String {
    let mut out = String::new();
    for (i, line) in content.lines().enumerate() {
        if i == 0 && line.len() > max {
            return line[..line.floor_char_boundary(max)].trim_end().to_owned();
        }
        if i != 0 {
            if out.len() + 1 + line.len() > max {
                break;
            }
            out.push('\n');
        }
        out.push_str(line);
    }
    out.truncate(out.trim_end().len());
    out
}

fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn promote(payload: &Value, home: &Path) -> Result<Value> {
    filename(required(payload, "sourceProjectId")?)?;
    let text = normalize(strip_marker(required(payload, "text")?, true));
    let _guard = WRITER.lock();
    let memory = storage::Memory::new(home, None)?;
    let current = memory.get()?;
    let target = text.to_lowercase();
    if current["entries"].as_array().is_some_and(|entries| {
        entries.iter().any(|entry| {
            entry["text"]
                .as_str()
                .is_some_and(|s| normalize(s).to_lowercase() == target)
        })
    }) {
        return Ok(json!({"alreadyExists":true,"globalMemory":current}));
    }
    let prefix = current["content"].as_str().unwrap_or_default();
    let newline = if prefix.is_empty() || prefix.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    let saved = memory.save(&format!("{prefix}{newline}- {text}\n"))?;
    Ok(json!({"alreadyExists":false,"globalMemory":saved}))
}

fn substantive_work(conn: &rusqlite::Connection, thread: &str) -> rusqlite::Result<bool> {
    let (completed_run, completed_item) = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs
                       WHERE thread_id=?1 AND status='completed'),
                EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items
                       WHERE thread_id=?1 AND type!='error' AND status='completed')",
        [thread],
        |row| Ok((row.get::<_, bool>(0)?, row.get::<_, bool>(1)?)),
    )?;
    if !completed_run {
        return Ok(false);
    }
    if completed_item {
        return Ok(true);
    }
    let mut stmt = conn.prepare(
        "SELECT json_extract(payload_json,'$.text') FROM orchestration_v2_projection_messages
         WHERE thread_id=?1 AND role='assistant'",
    )?;
    let mut rows = stmt.query([thread])?;
    while let Some(row) = rows.next()? {
        if row
            .get::<_, Option<String>>(0)?
            .is_some_and(|s| !s.trim().is_empty())
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn check_thread(payload: &Value, sqlite: &SqliteKernel) -> Result<()> {
    let project = required(payload, "projectId")?;
    let thread = required(payload, "threadId")?;
    let (owner, eligible) = sqlite
        .read(|conn| {
            let owner = conn
                .query_row(
                    "SELECT project_id FROM orchestration_v2_projection_threads
             WHERE thread_id=?1 AND deleted_at IS NULL",
                    [thread],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            let eligible = owner.as_deref() == Some(project) && substantive_work(conn, thread)?;
            Ok((owner, eligible))
        })
        .map_err(|_| GatewayError::Internal {
            reason: "Could not read thread transcript records.".into(),
        })?;
    let owner = owner.ok_or_else(|| GatewayError::NotFound {
        reason: "Thread not found.".into(),
    })?;
    if owner != project {
        return Err(GatewayError::Forbidden {
            reason: "Thread belongs to a different project.".into(),
        });
    }
    if !eligible {
        return Err(invalid("Thread has not completed substantive work yet."));
    }
    filename(project)?;
    Ok(())
}

pub fn dispatch(
    method: &str,
    payload: &Value,
    home: &Path,
    _sqlite: &SqliteKernel,
) -> Result<Value> {
    match method {
        "projectMemories.get" => storage::Memory::new(home, scope(payload)?)?.get(),
        "projectMemories.save" => {
            let project = scope(payload)?;
            let content = payload["content"]
                .as_str()
                .ok_or_else(|| invalid("Expected memory content."))?;
            let allow = match payload.get("truncateToMaxBytes") {
                None => false,
                Some(v) => v
                    .as_bool()
                    .ok_or_else(|| invalid("Expected boolean truncateToMaxBytes."))?,
            };
            let _guard = WRITER.lock();
            let memory = storage::Memory::new(home, project)?;
            let truncated = allow && content.len() > memory.max;
            let mut saved = if truncated {
                memory.save(&truncate(content, memory.max))?
            } else {
                memory.save(content)?
            };
            saved["truncated"] = json!(truncated);
            Ok(saved)
        }
        "projectMemories.promoteToGlobal" => promote(payload, home),
        _ => Err(GatewayError::UnknownMethod {
            method: method.into(),
        }),
    }
}
