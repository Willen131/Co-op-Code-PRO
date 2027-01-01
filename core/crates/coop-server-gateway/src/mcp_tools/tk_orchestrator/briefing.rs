//! Workspace-contained delegation briefing pack and authorized attachments.
use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::Path;

use coop_server_runtime::delegation_paths::{
    comparison_key, contains, relative, resolve, resolved_relative,
};
use serde_json::Value;

use super::{McpError, ShellStore, invalid};

const OUTSIDE: &str = "Focus file is outside allowedPaths.";

const MAX_BRIEFING_CHARS: usize = 2_500;
const MAX_FOCUS_FILES: usize = 12;
const MAX_FILE_BYTES: u64 = 256 * 1024;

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
    let mut rules = Vec::new();
    let mut allowed_roots = Vec::new();
    for raw in allowed_paths {
        let lexical = relative(raw).map_err(invalid)?;
        let real = resolve(&real_root, raw).map_err(invalid)?;
        allowed_roots.push((comparison_key(&lexical), comparison_key(&real)));
        rules.push(real);
    }
    let mut files = Vec::new();
    let mut seen = HashSet::new();
    for raw in focus_files {
        let rel = relative(raw).map_err(invalid)?;
        if !seen.insert(rel.clone()) {
            continue;
        }
        let target = real_root.join(&rel);
        let Ok(real_target) = target.canonicalize() else {
            if !rules.is_empty() {
                return Err(invalid(OUTSIDE));
            }
            continue;
        };
        if !real_target.is_file() || !real_target.starts_with(&real_root) {
            return Err(invalid("Focus file escapes workspace root."));
        }
        if !allowed_roots.is_empty() {
            let lexical = comparison_key(&rel);
            let resolved =
                comparison_key(&resolved_relative(&real_root, &real_target).map_err(invalid)?);
            if !allowed_roots
                .iter()
                .any(|(rule, real)| contains(rule, &lexical) && contains(real, &resolved))
            {
                return Err(invalid(OUTSIDE));
            }
        }
        files.push((rel, real_target));
    }
    let mut sections = Vec::new();
    let mut used_chars = 0usize;
    for (rel, real_target) in files.into_iter().take(MAX_FOCUS_FILES) {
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
        out.push_str(&format!("\nAllowed paths: {}", rules.join(", ")));
    }
    if !sections.is_empty() {
        out.push_str("\nFocus files:\n");
        out.push_str(&sections.join("\n"));
    }
    Ok(Some(out))
}

pub(super) fn paths(args: &Value, key: &str) -> Result<Vec<String>, McpError> {
    let Some(value) = args.get(key) else {
        return Ok(Vec::new());
    };
    value
        .as_array()
        .filter(|a| a.len() <= 32)
        .ok_or_else(|| invalid("Invalid workspace path list."))?
        .iter()
        .map(|v| {
            v.as_str()
                .map(str::to_owned)
                .ok_or_else(|| invalid("Invalid relative workspace path."))
        })
        .collect()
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
            return Err(invalid(
                "Delegated attachment is not owned by the parent thread.",
            ));
        }
        out.push(id.clone());
    }
    Ok(out)
}
