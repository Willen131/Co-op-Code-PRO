//! Resolve an invocation against one immutable settings snapshot, before any writes.
use coop_primitives::model_id::diagnostic_id;
use coop_server_runtime::{
    READ_ONLY_SUBAGENT_BRIEFING_GUARD, format_readonly_full_access_rejection,
};
use serde_json::{Value, json};
use std::cmp::Reverse;

#[cfg(test)]
mod tests;

#[derive(Clone)]
pub(crate) struct ResolvedPreset {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) read_only: bool,
    pub(crate) model_selection: Option<Value>,
    pub(crate) instructions: Option<String>,
    pub(crate) skills: Vec<String>,
    pub(crate) budget: Option<Value>,
    preload: Vec<String>,
}

impl ResolvedPreset {
    pub(crate) fn attach(&self, command: &mut Value) {
        command["presetId"] = json!(self.id);
        command["presetReadOnly"] = json!(self.read_only);
        if !self.read_only && !self.preload.is_empty() {
            command["presetPrewarmToolGroups"] = json!(self.preload);
        }
        if let Some(budget) = &self.budget {
            command["presetBudget"] = budget.clone()
        }
    }

    pub(crate) fn prompt(&self, task: &str) -> String {
        let mut parts = Vec::new();
        if self.read_only {
            parts.push(READ_ONLY_SUBAGENT_BRIEFING_GUARD.to_owned());
        }
        if let Some(instructions) = &self.instructions {
            parts.push(instructions.clone());
        }
        if !self.skills.is_empty() {
            parts.push(format!("[Skills: {}]", self.skills.join(", ")));
        }
        parts.push(task.to_owned());
        parts.join("\n\n")
    }
}

pub(crate) fn enforce_read_only(args: &mut Value, preset_id: Option<&str>) -> Result<(), String> {
    let preset_id = preset_id.map(diagnostic_id);
    if args["runtimeMode"] == "full-access" {
        return Err(format_readonly_full_access_rejection(preset_id.as_deref()));
    }
    let modes = [
        ("runtimeMode", "approval-required"),
        ("interactionMode", "plan"),
        ("approvalDelegation", "user"),
        ("isolation", "shared"),
    ];
    for (key, required) in modes {
        if args
            .get(key)
            .is_some_and(|value| value != required && value != "inherit")
        {
            return Err(format!("Read-only tasks require {key}=\"{required}\"."));
        }
    }
    if args["workspaceStrategy"]["type"] == "worktree"
        || args["workspaceStrategy"].get("delegation").is_some()
    {
        return Err("Read-only tasks cannot create a worktree.".into());
    }
    if args.get("verifyCommand").is_some_and(|v| !v.is_null()) {
        return Err("Read-only tasks cannot run verifyCommand.".into());
    }
    let fields = args.as_object_mut().ok_or("Invalid task arguments.")?;
    for (key, required) in modes {
        fields.insert(key.into(), json!(required));
    }
    Ok(())
}

fn fold(value: &str) -> String {
    value
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '-' | '_'))
        .flat_map(char::to_lowercase)
        .collect()
}

struct Candidate<'a> {
    raw: &'a Value,
    id: &'a str,
    name: &'a str,
}

impl<'a> Candidate<'a> {
    fn from(raw: &'a Value) -> Option<Self> {
        let id = raw["id"].as_str()?.trim();
        if id.is_empty() || id.contains(char::is_control) {
            return None;
        }
        let name = raw["name"]
            .as_str()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or(id);
        Some(Self { raw, id, name })
    }

    fn summary(&self) -> String {
        format!(
            "id='{}', name='{}', readOnly={}",
            diagnostic_id(self.id),
            diagnostic_id(self.name),
            self.raw["readOnly"] == true
        )
    }

    fn matches(&self, rank: usize, query: &str, key: &str) -> bool {
        match rank {
            0 => self.id == query,
            1 => self.id.eq_ignore_ascii_case(query),
            2 => self.name == query,
            _ => !key.is_empty() && (fold(self.id) == key || fold(self.name) == key),
        }
    }

    fn resolve(&self) -> Result<ResolvedPreset, String> {
        let preset = self.raw;
        if preset.get("readOnly").is_some_and(|v| !v.is_boolean()) {
            return Err("Invalid preset readOnly setting.".into());
        }
        let skills = preset["skills"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
            .collect();
        let instructions = preset["instructions"]
            .as_str()
            .or_else(|| preset["systemPrompt"].as_str())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned);
        Ok(ResolvedPreset {
            id: self.id.into(),
            name: self.name.into(),
            read_only: preset["readOnly"] == true,
            model_selection: preset
                .get("modelSelection")
                .filter(|v| v.is_object())
                .cloned(),
            instructions,
            skills,
            budget: Some(budget(preset)),
            preload: preset["preloadToolGroups"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|group| matches!(*group, "browser" | "preview" | "devices"))
                .map(str::to_owned)
                .collect(),
        })
    }
}

pub(crate) fn resolve_preset(settings: &Value, preset_id: &str) -> Result<ResolvedPreset, String> {
    let query = preset_id.trim();
    if query.is_empty() || preset_id.contains(char::is_control) {
        return Err(
            "Invalid presetId. Use orchestrator_capabilities to inspect available presets.".into(),
        );
    }
    let candidates: Vec<_> = settings["agentPresets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Candidate::from)
        .collect();
    let key = fold(query);
    for rank in 0..4 {
        let matches: Vec<_> = candidates
            .iter()
            .filter(|c| c.matches(rank, query, &key))
            .collect();
        if matches.is_empty() {
            continue;
        }
        if let [candidate] = matches.as_slice() {
            let resolved = candidate.resolve()?;
            if resolved.name.contains(char::is_control) {
                return Err("Invalid preset name.".into());
            }
            return Ok(resolved);
        }
        let conflicts = matches
            .iter()
            .map(|c| c.summary())
            .collect::<Vec<_>>()
            .join("; ");
        return Err(format!(
            "Ambiguous preset '{}'. {conflicts}. Use the exact presetId.",
            diagnostic_id(query)
        ));
    }
    let query = diagnostic_id(query);
    let mut ranked: Vec<_> = candidates
        .iter()
        .map(|c| {
            let score = similarity(&query, c.name).max(similarity(&query, c.id));
            (Reverse(score), c)
        })
        .collect();
    ranked.sort_by_key(|(score, _)| *score);
    let choices = ranked
        .iter()
        .take(3)
        .map(|(_, c)| c.summary())
        .collect::<Vec<_>>()
        .join("; ");
    let mut error = format!("Unknown delegation preset. No match for '{query}'.");
    if !choices.is_empty() {
        error.push_str(&format!(" Did you mean: {choices}?"))
    }
    error.push_str(" Use orchestrator_capabilities to inspect available presets.");
    Err(error)
}

// Score Unicode characters rather than UTF-8 bytes, including abbreviated Chinese names.
fn similarity(query: &str, label: &str) -> usize {
    let label = diagnostic_id(label);
    let key = fold(query);
    let name = fold(&label);
    if key.is_empty() || name.is_empty() {
        return 0;
    }
    let parts = |s: &str| {
        s.split(['-', '_', ' '])
            .filter(|v| !v.is_empty())
            .map(str::to_lowercase)
            .collect::<std::collections::HashSet<_>>()
    };
    let overlap = parts(query).intersection(&parts(&label)).count();
    let substring = usize::from(name.contains(&key) || key.contains(&name));
    let chars: Vec<_> = key.chars().collect();
    let mut row: Vec<_> = (0..=chars.len()).collect();
    for (i, a) in name.chars().enumerate() {
        let mut diagonal = i;
        row[0] = i + 1;
        for (j, b) in chars.iter().enumerate() {
            let prev = row[j + 1];
            row[j + 1] = (row[j].min(prev) + 1).min(diagonal + usize::from(a != *b));
            diagonal = prev;
        }
    }
    1000 * substring + 150 * overlap + 1000
        - 1000 * row[chars.len()] / chars.len().max(name.chars().count())
}

fn budget(preset: &Value) -> Value {
    const DEFAULT_MAX_TOOL_CALLS: u64 = 100;
    const DEFAULT_MAX_TURNS_FALLBACK: u64 = 15;
    let calls = preset["maxToolCalls"]
        .as_u64()
        .or_else(|| preset["budget"]["maxToolCalls"].as_u64())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_MAX_TOOL_CALLS);
    let mut result = json!({"maxToolCalls": calls});
    let Some(limit) = preset["maxContextTokens"]
        .as_u64()
        .or_else(|| preset["budget"]["maxContextTokens"].as_u64())
        .filter(|&n| n > 0)
    else {
        // The settings decoder supplies a turn fallback even on unmetered presets.
        return result;
    };
    let turns = preset["maxTurnsFallback"]
        .as_u64()
        .or_else(|| preset["maxTurns"].as_u64())
        .or_else(|| preset["budget"]["maxTurnsFallback"].as_u64())
        .or_else(|| preset["budget"]["maxTurns"].as_u64())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_MAX_TURNS_FALLBACK);
    result["maxContextTokens"] = json!(limit);
    result["maxTurnsFallback"] = json!(turns);
    result
}
