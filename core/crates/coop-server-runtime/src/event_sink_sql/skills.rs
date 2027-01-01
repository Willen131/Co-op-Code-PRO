//! Extract only explicit invocations and reads. Tool output can quote arbitrary
//! prompts and must never count as a second invocation.
use coop_contracts::OrchestrationDomainEvent;
use rusqlite::Connection;
use serde_json::Value;
use std::collections::BTreeMap;

mod command;
#[cfg(test)]
mod tests;
use command::command;

type Hits = BTreeMap<String, Option<String>>;
const MAX_COMMAND_BYTES: usize = 32 * 1024;
const MAX_HITS: usize = 128;
pub const SKILL_EXTRACTOR_VERSION: i64 = 2;

fn name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':')
}

fn valid_name(name: &str) -> bool {
    name.len() <= 256
        && name.split(':').all(|part| {
            part.starts_with(|c: char| c.is_ascii_alphanumeric()) && part.chars().all(name_char)
        })
}

fn named(hits: &mut Hits, name: &str) {
    if hits.len() < MAX_HITS && valid_name(name) {
        hits.entry(name.to_ascii_lowercase()).or_default();
    }
}

fn prompt(hits: &mut Hits, text: &str) {
    const MARKER: &str = "[The user invoked this skill. Follow the instructions at:";
    for part in text.split(MARKER).skip(1) {
        if let Some((path, _)) = part.split_once(']') {
            path_hit(hits, path);
        }
    }
    let text = text.trim_start();
    for (index, sigil) in text.match_indices(['$', '/']) {
        if text[..index].ends_with(|c| name_char(c) || matches!(c, '/' | '\\' | '$')) {
            continue;
        }
        let tail = &text[index + 1..];
        let explicit = sigil == "/"
            && tail
                .get(.."skill:".len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("skill:"));
        let bare_slash = sigil == "/" && !explicit;
        // Without a skill catalog, an inline /name could just be an absolute path.
        if bare_slash && index != 0 {
            continue;
        }
        let tail = if explicit {
            &tail["skill:".len()..]
        } else {
            tail
        };
        let end = tail.find(|c| !name_char(c)).unwrap_or(tail.len());
        let name = tail[..end].trim_end_matches(['.', ':']);
        if !tail[end..].starts_with(['/', '\\'])
            && !name.starts_with(|c: char| c.is_ascii_digit())
            && !(bare_slash
                && ["compact", "clear", "help", "model", "resume"]
                    .iter()
                    .any(|builtin| name.eq_ignore_ascii_case(builtin)))
            && !(sigil == "$" && name.chars().all(|c| c.is_ascii_uppercase() || c == '_'))
        {
            named(hits, name);
        }
    }
}

fn path_hit(hits: &mut Hits, path: &str) {
    if hits.len() >= MAX_HITS
        || path.len() > MAX_COMMAND_BYTES
        || path.chars().any(char::is_control)
    {
        return;
    }
    let path = path.trim().trim_matches(['"', '\'']);
    let Some((directory, file)) = path.rsplit_once(['/', '\\']) else {
        return;
    };
    if !file.eq_ignore_ascii_case("SKILL.md") {
        return;
    }
    if let Some(name) = directory
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| valid_name(s))
    {
        hits.insert(name.to_lowercase(), Some(path.to_owned()));
    }
}

fn token(s: &str) -> String {
    s.replace(['_', '-', ' '], "").to_ascii_lowercase()
}

fn paths(hits: &mut Hits, value: &Value, depth: u8) {
    if depth == 0 || hits.len() >= MAX_HITS {
        return;
    }
    match value {
        Value::String(path) => path_hit(hits, path),
        Value::Array(values) => {
            for value in values.iter().take(512) {
                paths(hits, value, depth - 1);
            }
        }
        Value::Object(fields) => {
            for (key, child) in fields.iter().take(128) {
                if key.len() > 32 {
                    continue;
                }
                match token(key).as_str() {
                    "path" | "file" | "filename" | "filepath" | "paths" | "files" | "filepaths"
                    | "locations" | "uri" | "fileuri" | "skillpath" | "absolutepath"
                    | "relativepath" | "targetfile" | "targetfilepath" | "targetpath"
                    | "filepathabsolute" => paths(hits, child, depth - 1),
                    "arguments" | "input" | "rawinput" | "toolinput" | "args" | "params" => {
                        if let Some(raw) = child.as_str() {
                            if raw.len() <= MAX_COMMAND_BYTES
                                && raw.trim_start().starts_with(['{', '['])
                                && let Ok(decoded) = serde_json::from_str::<Value>(raw)
                            {
                                paths(hits, &decoded, depth - 1);
                            }
                        } else {
                            paths(hits, child, depth - 1);
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

fn command_input(hits: &mut Hits, input: &Value) {
    if let Some(text) = input["command"]
        .as_str()
        .or_else(|| input["cmd"].as_str())
        .or_else(|| input["input"].as_str())
        .or_else(|| input.as_str())
    {
        command(hits, text);
    }
}

fn tool(hits: &mut Hits, item: &Value, input: &Value) {
    let outer = item["toolName"].as_str().filter(|s| !s.is_empty());
    let name = match outer {
        None | Some("mcp" | "mcp_tool_call" | "call_tool" | "tools/call") => input["toolName"]
            .as_str()
            .or_else(|| input["tool"].as_str())
            .or_else(|| input["name"].as_str().filter(|_| outer.is_some()))
            .or_else(|| item["title"].as_str())
            .or_else(|| item["kind"].as_str())
            .or_else(|| input["kind"].as_str()),
        other => other,
    };
    let Some(name) = name.filter(|s| s.len() <= 256) else {
        return;
    };
    let lower = name.trim().to_ascii_lowercase();
    let op = lower
        .rsplit_once("__")
        .or_else(|| lower.strip_prefix("mcp_")?.split_once('_'))
        .map_or(lower.as_str(), |(_, op)| op);
    match token(op).as_str() {
        "skill" | "useskill" | "activateskill" | "loadskill" | "invokeskill" => {
            paths(hits, input, 6);
            if hits.is_empty() {
                let args = input.get("arguments").unwrap_or(input);
                if let Some(skill) = ["skill", "skillName", "skill_name", "name"]
                    .iter()
                    .find_map(|k| args[*k].as_str())
                    .or_else(|| args.as_str())
                {
                    path_hit(hits, skill);
                    named(hits, skill.trim());
                }
            }
        }
        // FILE_READ_TOOLS from packages/shared/src/toolActivity.ts plus legacy aliases.
        "read" | "readfile" | "readtextfile" | "readmultiplefiles" | "view" | "viewfile"
        | "clientviewfile" | "open" | "openfile" | "cat" | "getfile" | "loadfile" | "fetchfile"
        | "inspectfile" | "showfile" | "fsget" | "fsreadfile" | "fsreadtextfile" | "readfiles"
        | "fileread" => {
            paths(hits, input, 6);
            paths(hits, &item["locations"], 6);
        }
        "bash" | "shell" | "powershell" | "pwsh" | "execcommand" | "runcommand" | "terminal" => {
            command_input(hits, input);
        }
        "echo" | "rm" | "git" | "gitdiff" | "diff" => {}
        _ if (item["kind"] == "read" || input["kind"] == "read")
            && ![
                "write", "edit", "delete", "remove", "patch", "replace", "move", "append", "create",
            ]
            .iter()
            .any(|s| op.contains(s)) =>
        {
            paths(hits, input, 6);
            paths(hits, &item["locations"], 6);
        }
        _ => {}
    }
}

fn extract(p: &Value, message: bool) -> Hits {
    let mut hits = Hits::new();
    if message {
        if p["role"] == "user" {
            prompt(&mut hits, p["text"].as_str().unwrap_or_default());
            if let Some(records) = p["context"]["records"].as_array() {
                for record in records {
                    if hits.len() >= MAX_HITS {
                        break;
                    }
                    // SkillContextRecord names are structured, not prompt tokens.
                    if record["kind"] == "skill"
                        && let Some(name) = record["name"].as_str().map(str::trim)
                        && !name.is_empty()
                        && name.encode_utf16().take(256).count() <= 255
                    {
                        hits.entry(name.to_lowercase()).or_default();
                    }
                }
            }
        }
        return hits;
    }
    let input = &p["input"];
    match p["type"].as_str() {
        Some("dynamic_tool" | "mcp_tool_call") => {
            if let Some(raw) = input.as_str().filter(|s| s.trim_start().starts_with('{'))
                && let Ok(parsed) = serde_json::from_str::<Value>(raw)
            {
                tool(&mut hits, p, &parsed);
            } else {
                tool(&mut hits, p, input);
            }
        }
        Some("command_execution") => command_input(&mut hits, input),
        _ => {}
    }
    hits
}

struct Usage<'a> {
    thread: &'a str,
    run: Option<&'a str>,
    turn: Option<&'a str>,
    provider: Option<&'a str>,
    at: &'a str,
    source: String,
}

impl Usage<'_> {
    fn record(&self, db: &Connection, hits: Hits) -> rusqlite::Result<()> {
        if hits.is_empty() {
            return Ok(());
        }
        let mut insert = db.prepare_cached(
            "INSERT INTO orchestration_v2_projection_skill_usages
             (thread_id, source_id, skill_key, run_id, provider_turn_id, provider_instance_id, skill_path, used_at)
             SELECT ?1, ?2, ?3, ?4, ?5, COALESCE(?6,
                 (SELECT COALESCE(provider_instance_id, provider) FROM orchestration_v2_projection_runs
                  WHERE run_id=?4 AND thread_id=?1),
                 (SELECT COALESCE(provider_instance_id, default_provider) FROM orchestration_v2_projection_threads
                  WHERE thread_id=?1)), ?7, ?8
             WHERE NOT EXISTS(SELECT 1 FROM orchestration_v2_deleted_thread_ids WHERE thread_id=?1)
             ON CONFLICT(thread_id,source_id,skill_key) DO UPDATE SET
              provider_turn_id=COALESCE(provider_turn_id,excluded.provider_turn_id),
              run_id=COALESCE(run_id,excluded.run_id),
              provider_instance_id=COALESCE(provider_instance_id,excluded.provider_instance_id),
              skill_path=COALESCE(skill_path,excluded.skill_path), used_at=MIN(used_at,excluded.used_at)")?;
        for (name, path) in hits {
            insert.execute((
                self.thread,
                &self.source,
                name,
                self.run,
                self.turn,
                self.provider,
                path,
                self.at,
            ))?;
        }
        Ok(())
    }
}

pub fn has_usage(event: &OrchestrationDomainEvent) -> bool {
    match event.event_type.as_str() {
        "message.updated" => !extract(&event.payload, true).is_empty(),
        "turn-item.updated" | "turn_item.updated" => !extract(&event.payload, false).is_empty(),
        _ => false,
    }
}

pub(crate) fn project(db: &Connection, event: &OrchestrationDomainEvent) -> rusqlite::Result<()> {
    let p = &event.payload;
    let message = event.event_type == "message.updated";
    let hits = extract(p, message);
    if hits.is_empty() {
        return Ok(());
    }
    let base = &event.base;
    let id = p["id"].as_str().unwrap_or(&base.id);
    Usage {
        thread: &base.thread_id,
        run: base.run_id.as_deref().or_else(|| p["runId"].as_str()),
        turn: p["providerTurnId"].as_str(),
        provider: base
            .provider_instance_id
            .as_deref()
            .or_else(|| p["providerInstanceId"].as_str()),
        at: &base.occurred_at,
        source: format!("{}:{id}", if message { "message" } else { "item" }),
    }
    .record(db, hits)
}

mod backfill;
pub use backfill::start_backfill;
