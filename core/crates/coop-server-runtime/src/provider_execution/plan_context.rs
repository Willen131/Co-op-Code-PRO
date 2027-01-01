//! Keep planning context on provider-bound prompts, including the separate retry prompt.
use super::{EventSink, Job, RuntimeError, error};
use coop_context_diet::{
    McpMountTier,
    orchestration_instructions::{format_active_plan_turn_reminder, orchestration_instructions},
};
use rusqlite::OptionalExtension;
use std::borrow::Cow;

// Recovery builds a fresh prompt from the original base plus a summary.
// Only relocate a known recovery envelope with the exact admitted suffix.
pub(super) fn provider_prompt(job: &Job) -> Cow<'_, str> {
    if let Some(summary) = job
        .text
        .strip_suffix(&job.base_prompt)
        .and_then(|prefix| prefix.strip_suffix("\n\nCurrent user message:\n"))
    {
        return Cow::Owned(format!(
            "{}\n\n[Recovery context]\n{summary}",
            job.base_prompt
        ));
    }
    Cow::Borrowed(&job.text)
}

// Match task_plan's merge baseline: an MCP checklist wins over native cards in the
// same run. Select *before* checking for completion so older work stays retired.
const PREVIOUS_PLAN: &str = "
    SELECT p.payload_json
    FROM orchestration_v2_projection_plans p
    JOIN orchestration_v2_projection_runs r ON r.thread_id=p.thread_id AND r.run_id=p.run_id
    LEFT JOIN orchestration_v2_projection_turn_items i
      ON i.thread_id=p.thread_id AND i.run_id=p.run_id AND i.node_id=p.node_id
      AND i.type='todo_list' AND json_extract(i.payload_json,'$.planId')=p.plan_id
    WHERE p.thread_id=?1 AND p.kind='todo_list' AND p.status<>'superseded'
      AND r.ordinal<?2 AND r.status NOT IN ('rolled_back','queued')
      AND NOT (r.status='cancelled' AND json_extract(r.payload_json,'$.startedAt') IS NULL)
      AND r.ordinal>=(
        SELECT coalesce(max(ordinal),0) FROM orchestration_v2_projection_runs
        WHERE thread_id=?1 AND ordinal<?2 AND json_extract(payload_json,'$.freshContext')=1
          AND status NOT IN ('queued','rolled_back')
          AND NOT (status='cancelled' AND json_extract(payload_json,'$.startedAt') IS NULL)
      )
    ORDER BY r.ordinal DESC, json_extract(i.payload_json,'$.nativeItemRef.nativeId') GLOB 'mcp:task_plan:*' DESC,
             i.ordinal DESC, p.rowid DESC LIMIT 1";

fn previous_reminder(sink: &EventSink, job: &Job) -> Result<Option<String>, RuntimeError> {
    let ordinal = job.run["ordinal"].as_i64().unwrap_or_default();
    if ordinal <= 1
        || job.access.read_only
        || job.access.subagent
        || job.run["freshContext"] == true
    {
        return Ok(None);
    }
    let payload = sink
        .kernel()
        .read(|db| {
            Ok(db
                .query_row(PREVIOUS_PLAN, (&job.thread, ordinal), |row| {
                    row.get::<_, String>(0)
                })
                .optional()?)
        })
        .map_err(error)?;
    Ok(payload
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok())
        .as_ref()
        .and_then(format_active_plan_turn_reminder))
}

pub(super) fn instructions(job: &Job, task_plan: bool) -> &'static str {
    if job.requested_compaction() || job.router.upgrade().is_none() {
        return "";
    }
    let tier = if job.access.read_only {
        McpMountTier::ReadonlyLeaf
    } else {
        McpMountTier::SmartTiered
    };
    orchestration_instructions(tier, task_plan)
}

pub(super) fn append_section(prompt: &mut String, section: &str) {
    if !section.is_empty() {
        prompt.push_str("\n\n<coop_code_orchestration_instructions>\n");
        prompt.push_str(section);
        prompt.push_str("\n</coop_code_orchestration_instructions>");
    }
}

pub(super) fn pi_has_append(args: &[String]) -> bool {
    args.iter()
        .any(|arg| arg == "--append-system-prompt" || arg.starts_with("--append-system-prompt="))
}

// Codex sends developerInstructions at thread start/resume. ACP negotiates
// after initialize. Claude and Pi use their append-system-prompt options.
pub(super) fn prompt_section(job: &Job) -> &'static str {
    match job.driver.as_str() {
        "claudeAgent" => instructions(job, true),
        "opencode" | "pi" | "muse" => instructions(job, !job.access.read_only),
        "cursor" => instructions(job, false),
        "codex" | "antigravity" | "kiro" | "grok" | "fx" | "acpRegistry" => "",
        _ => "",
    }
}

pub(super) fn prepare(sink: &EventSink, job: &mut Job) -> Result<(), RuntimeError> {
    if job.requested_compaction() {
        return Ok(());
    }
    let reminder = previous_reminder(sink, job)?;
    let section = match job.driver.as_str() {
        "claudeAgent" | "pi" => "",
        _ => prompt_section(job),
    };
    for prompt in [&mut job.text, &mut job.base_prompt] {
        if let Some(reminder) = &reminder {
            prompt.push_str("\n\n");
            prompt.push_str(reminder);
        }
        append_section(prompt, section);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
