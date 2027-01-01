//! Local Claude history. Rollback selects a resume cursor without mutating the source.
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::{ClaudeProviderError as Error, win_args::TempArgFileGuard};

pub const RESUME_ENV: [(&str, &str); 2] = [
    ("CLAUDE_CODE_RESUME_INTERRUPTED_TURN", "1"),
    ("CLAUDE_CODE_RESUME_REASON", "user_resume"),
];

const INTERRUPTED: &str = "[Request interrupted by user]";
const INTERRUPTED_TOOL: &str = "[Request interrupted by user for tool use]";
const REJECTED: &str = "The user doesn't want to proceed with this tool use.";

fn interrupted_end(messages: &[Value]) -> usize {
    let mut tool = false;
    let mut end = messages.len();
    while end > 0 {
        let row = &messages[end - 1];
        if row["type"] != "user" {
            break;
        }
        match &row["message"]["content"] {
            Value::String(s) if s == INTERRUPTED || s == INTERRUPTED_TOOL => {
                tool |= s == INTERRUPTED_TOOL;
            }
            Value::Array(blocks) if !blocks.is_empty() => {
                if blocks.iter().all(|b| {
                    b["type"] == "text"
                        && matches!(b["text"].as_str(), Some(INTERRUPTED | INTERRUPTED_TOOL))
                }) {
                    tool |= blocks.iter().any(|b| b["text"] == INTERRUPTED_TOOL);
                } else if !(tool
                    && blocks.iter().all(|b| {
                        b["type"] == "tool_result"
                            && b["is_error"] == true
                            && b["content"]
                                .as_str()
                                .is_some_and(|s| s.starts_with(REJECTED))
                    }))
                {
                    break;
                }
            }
            _ => break,
        }
        end -= 1;
    }
    end
}

/// Returns a replacement cursor only when an interruption suffix was removed.
pub fn claude_resume_session_at(messages: &[Value]) -> Option<&str> {
    let end = interrupted_end(messages);
    if end == messages.len() {
        return None;
    }
    messages.get(end.checked_sub(1)?)?["uuid"].as_str()
}

fn invalid(reason: &str) -> Error {
    io::Error::new(io::ErrorKind::InvalidInput, reason).into()
}

fn validate_id(id: &str) -> Result<(), Error> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(invalid("invalid Claude history identifier"));
    }
    Ok(())
}

#[derive(Debug)]
pub struct ClaudeHistory {
    projects: PathBuf,
}

/// Public alias for L3 callers operating on local Claude JSONL session history & rollback.
pub type ClaudeHistoryStore = ClaudeHistory;

impl ClaudeHistory {
    pub fn new(config_dir: impl AsRef<Path>) -> Self {
        Self {
            projects: config_dir.as_ref().join("projects"),
        }
    }

    pub fn from_config_or_env(config_dir: Option<&Path>, cwd: &Path) -> Result<Self, Error> {
        match config_dir.filter(|p| !p.as_os_str().is_empty()) {
            Some(dir) => Ok(Self::new(cwd.join(dir))),
            None => Self::from_env(cwd),
        }
    }

    pub fn from_env(cwd: &Path) -> Result<Self, Error> {
        let root = match std::env::var_os("CLAUDE_CONFIG_DIR").filter(|dir| !dir.is_empty()) {
            Some(dir) => cwd.join(dir),
            None => std::env::home_dir()
                .ok_or_else(|| invalid("no home directory"))?
                .join(".claude"),
        };
        Ok(Self::new(root))
    }

    fn locate(&self, session: &str, task: Option<&str>) -> Result<PathBuf, Error> {
        validate_id(session)?;
        if let Some(id) = task {
            validate_id(id)?;
        }
        let mut found = None;
        for entry in fs::read_dir(&self.projects)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let dir = entry.path();
            let paths = match task {
                Some(id) => {
                    let file = format!("agent-{id}.jsonl");
                    vec![
                        dir.join(session).join("subagents").join(&file),
                        dir.join(&file),
                    ]
                }
                None => vec![dir.join(format!("{session}.jsonl"))],
            };
            for path in paths {
                if path.try_exists()? && path.symlink_metadata()?.is_file() {
                    if found.is_some() {
                        return Err(invalid("ambiguous Claude history across projects"));
                    }
                    found = Some(path);
                    break;
                }
            }
        }
        found.ok_or_else(|| io::Error::from(io::ErrorKind::NotFound).into())
    }

    pub fn read_session(&self, session: &str) -> Result<Vec<Value>, Error> {
        read_chain(&self.locate(session, None)?, session, None)
    }

    pub fn read_agent(&self, session: &str, task: &str) -> Result<Vec<Value>, Error> {
        read_chain(&self.locate(session, Some(task))?, session, None)
    }

    /// Resolve the boundary on its own branch before stripping a trailing interruption.
    pub fn rollback(&self, session: &str, boundary: Option<&str>) -> Result<String, Error> {
        let rows = read_chain(&self.locate(session, None)?, session, boundary)?;
        let end = interrupted_end(&rows);
        rows[..end]
            .last()
            .and_then(|v| v["uuid"].as_str())
            .map(str::to_owned)
            .ok_or_else(|| invalid("no retained Claude message"))
    }

    /// Publish a private, independent chain without overwriting an existing session.
    pub fn fork_session(
        &self,
        source: &str,
        destination: &str,
        boundary: Option<&str>,
    ) -> Result<String, Error> {
        validate_id(destination)?;
        let path = self.locate(source, None)?;
        let dir = path
            .parent()
            .ok_or_else(|| invalid("missing Claude project"))?;
        let mut rows = read_chain(&path, source, boundary)?;
        let head = rows
            .last()
            .and_then(|v| v["uuid"].as_str())
            .ok_or_else(|| invalid("cannot fork empty history"))?
            .to_owned();
        let (guard, file) = TempArgFileGuard::create(dir, "tmp")?;
        let mut writer = BufWriter::new(file);
        let mut parent = Value::Null;
        for row in &mut rows {
            row["parentUuid"] = parent;
            row["sessionId"] = destination.into();
            parent = row["uuid"].clone();
            serde_json::to_writer(&mut writer, row)?;
            writer.write_all(b"\n")?;
        }
        writer.flush()?;
        writer.get_ref().sync_all()?;
        drop(writer);
        fs::hard_link(guard.path(), dir.join(format!("{destination}.jsonl")))?;
        Ok(head)
    }
}

fn read_chain(path: &Path, session: &str, boundary: Option<&str>) -> Result<Vec<Value>, Error> {
    let mut rows = Vec::new();
    let mut indices = HashMap::new();
    let mut head = None;
    for (i, line) in BufReader::new(File::open(path)?).lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let row: Value = serde_json::from_str(&line).map_err(|e| Error::History {
            path: path.display().to_string(),
            reason: format!("line {}: {e}", i + 1),
        })?;
        if row["sessionId"].as_str().is_some_and(|s| s != session) {
            return Err(invalid("Claude session mismatch"));
        }
        let message = matches!(row["type"].as_str(), Some("user" | "assistant"));
        let Some(id) = row["uuid"].as_str().filter(|s| !s.is_empty()) else {
            if message {
                return Err(invalid("missing message uuid"));
            }
            continue;
        };
        if message && (boundary.is_none() || Some(id) == boundary) {
            head = Some(rows.len());
        }
        if indices.insert(id.to_owned(), rows.len()).is_some() {
            return Err(invalid("duplicate Claude message uuid"));
        }
        rows.push(row);
    }
    if boundary.is_some() && head.is_none() {
        return Err(invalid("unknown Claude message boundary"));
    }
    let mut chain = Vec::new();
    while let Some(i) = head {
        let row = rows[i].take();
        head = match row.get("parentUuid") {
            None => i.checked_sub(1),
            Some(Value::Null) => None,
            Some(Value::String(parent)) => indices.get(parent).copied(),
            _ => return Err(invalid("invalid Claude parent uuid")),
        };
        if head.is_some_and(|parent| parent >= i) {
            return Err(invalid("invalid Claude parent order"));
        }
        if matches!(row["type"].as_str(), Some("user" | "assistant")) {
            chain.push(row);
        }
    }
    chain.reverse();
    Ok(chain)
}
