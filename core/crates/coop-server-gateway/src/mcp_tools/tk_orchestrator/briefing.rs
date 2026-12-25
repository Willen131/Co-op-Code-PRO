//! Workspace-contained delegation briefing pack & preset budget metadata resolution.
use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{McpError, ShellStore, invalid};
use crate::workspace_roots::path_within;

const MAX_BRIEFING_CHARS: usize = 2_500;
const MAX_FOCUS_FILES: usize = 12;
const MAX_FILE_BYTES: u64 = 256 * 1024;

pub(crate) struct ResolvedPreset {
    pub(crate) model_selection: Option<Value>,
    pub(crate) instructions: Option<String>,
    pub(crate) skills: Vec<String>,
    pub(crate) budget: Option<Value>,
}

pub(crate) fn resolve_preset(home: &Path, preset_id: &str) -> Result<ResolvedPreset, McpError> {
    let settings = crate::ws_rpc_settings::SettingsStore::open(home).snapshot();
    let preset = settings["agentPresets"]
        .as_array()
        .and_then(|arr| arr.iter().find(|p| p["id"].as_str() == Some(preset_id)))
        .ok_or_else(|| invalid("Unknown delegation preset."))?;
    let model_selection = preset
        .get("modelSelection")
        .filter(|v| v.is_object())
        .cloned();
    let instructions = preset["instructions"]
        .as_str()
        .or_else(|| preset["systemPrompt"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let skills = preset["skills"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let max_tool_calls = preset["maxToolCalls"]
        .as_u64()
        .or_else(|| preset["budget"]["maxToolCalls"].as_u64());
    let max_context_tokens = preset["maxContextTokens"]
        .as_u64()
        .or_else(|| preset["budget"]["maxContextTokens"].as_u64());
    let max_turns = preset["maxTurnsFallback"]
        .as_u64()
        .or_else(|| preset["maxTurns"].as_u64())
        .or_else(|| preset["budget"]["maxTurnsFallback"].as_u64())
        .or_else(|| preset["budget"]["maxTurns"].as_u64());
    let budget = (max_tool_calls.is_some() || max_context_tokens.is_some() || max_turns.is_some())
        .then(|| {
            json!({
                "maxToolCalls": max_tool_calls,
                "maxContextTokens": max_context_tokens,
                "maxTurnsFallback": max_turns,
            })
        });
    Ok(ResolvedPreset {
        model_selection,
        instructions,
        skills,
        budget,
    })
}

pub(crate) fn build_briefing_pack(
    workspace_root: &Path,
    focus_files: &[String],
    allowed_paths: &[String],
) -> Result<Option<String>, McpError> {
    if focus_files.is_empty() && allowed_paths.is_empty() {
        return Ok(None);
    }
    let real_root = workspace_root
        .canonicalize()
        .map_err(|_| invalid("Workspace unavailable for briefing pack."))?;
    let mut allowed_roots: Vec<PathBuf> = Vec::new();
    for raw in allowed_paths {
        let rel = validate_rel_path(raw)?;
        let candidate = real_root.join(&rel);
        if let Ok(real) = candidate.canonicalize()
            && path_within(&real, &real_root)
        {
            allowed_roots.push(real);
        }
    }
    let mut sections = Vec::new();
    let mut used_chars = 0usize;
    let mut seen = HashSet::new();
    for raw in focus_files.iter().take(MAX_FOCUS_FILES) {
        let rel = validate_rel_path(raw)?;
        if !seen.insert(rel.clone()) {
            continue;
        }
        let target = real_root.join(&rel);
        let Ok(real_target) = target.canonicalize() else {
            continue;
        };
        if !real_target.is_file() || !path_within(&real_target, &real_root) {
            return Err(invalid("Focus file escapes workspace root."));
        }
        if !allowed_roots.is_empty()
            && !allowed_roots.iter().any(|base| path_within(&real_target, base))
        {
            return Err(invalid("Focus file is outside allowedPaths."));
        }
        let Ok(file) = fs::File::open(&real_target) else {
            continue;
        };
        let mut buf = String::new();
        let _ = file.take(MAX_FILE_BYTES).read_to_string(&mut buf);
        let sigs: Vec<&str> = buf
            .lines()
            .map(str::trim)
            .filter(|line| {
                line.starts_with("pub fn ")
                    || line.starts_with("pub struct ")
                    || line.starts_with("pub enum ")
                    || line.starts_with("pub trait ")
                    || line.starts_with("export ")
                    || line.starts_with("def ")
                    || line.starts_with("class ")
            })
            .take(16)
            .collect();
        let block = if sigs.is_empty() {
            format!("- {rel}")
        } else {
            format!("- {rel}\n  {}", sigs.join("\n  "))
        };
        if used_chars + block.len() > MAX_BRIEFING_CHARS {
            break;
        }
        used_chars += block.len();
        sections.push(block);
    }
    if sections.is_empty() && allowed_paths.is_empty() {
        return Ok(None);
    }
    let mut out = String::from("[Delegation briefing]");
    if !allowed_paths.is_empty() {
        out.push_str(&format!("\nAllowed paths: {}", allowed_paths.join(", ")));
    }
    if !sections.is_empty() {
        out.push_str("\nFocus files:\n");
        out.push_str(&sections.join("\n"));
    }
    Ok(Some(out))
}

fn validate_rel_path(raw: &str) -> Result<String, McpError> {
    let trimmed = raw.trim().replace('\\', "/");
    let p = Path::new(&trimmed);
    if trimmed.is_empty()
        || p.is_absolute()
        || p.components()
            .any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::RootDir))
    {
        return Err(invalid("Invalid relative workspace path."));
    }
    Ok(trimmed)
}

pub(super) fn authorize_parent_attachments(
    shell: &ShellStore,
    parent_thread_id: &str,
    ids: &[String],
) -> Result<Vec<String>, McpError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let allowed: HashSet<String> = shell
        .sqlite()
        .read(|db| {
            let mut stmt = db.prepare(
                "SELECT DISTINCT json_extract(a.value,'$.id') \
                 FROM orchestration_v2_projection_messages m, json_each(m.payload_json,'$.attachments') a \
                 WHERE m.thread_id=?1 AND json_type(a.value,'$.id')='text'",
            )?;
            Ok(stmt
                .query_map([parent_thread_id], |r| r.get::<_, String>(0))?
                .collect::<Result<HashSet<_>, _>>()?)
        })
        .map_err(|_| invalid("Could not verify delegated attachments."))?;
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        if !allowed.contains(id) {
            return Err(invalid("Delegated attachment is not owned by the parent thread."));
        }
        out.push(id.clone());
    }
    Ok(out)
}
