//! Stable provider instructions and a separate, bounded reminder from the previous plan.
use crate::McpMountTier;
use serde_json::Value;

// Keep provider, thread and turn identifiers out of the cacheable section.
const FULL: &str = r#"## Co-op Code orchestration

For tasks with 3+ steps, including local edits, checks, troubleshooting, builds and tests, create an ordered checklist of 3–7 concrete actions before the first substantive tool call. Skip it for simple 1–2 step questions. Prefer your native plan tool (`TodoWrite`, `TaskCreate`/`TaskUpdate`, `update_plan` or `update_steps`). Otherwise use `task_plan`. Set the first step to `in_progress`. Immediately mark each finished step `completed` and advance the next to `in_progress`. Use `mode: "merge"` for incremental `task_plan` updates. Before replying, ensure all finished steps are `completed`. When custom answers are allowed, omit “Other (type your own)”."#;

const NATIVE: &str = "## Co-op Code orchestration\n\nFor tasks with 3+ steps, use your native checklist tool if available before the first substantive tool call. Mark the current step `in_progress` and each finished step `completed`. Check the list before replying. When custom answers are allowed, omit “Other (type your own)”.";

const READONLY: &str = "## Co-op Code read-only inspection\n\nStay read-only. Do not delegate or create threads. For 3+ steps, prefer a native checklist or use `task_plan`. Mark the current step `in_progress` and finished steps `completed`. When custom answers are allowed, omit “Other (type your own)”.";

const READONLY_NATIVE: &str = "## Co-op Code read-only inspection\n\nStay read-only. Do not delegate or create threads. For 3+ steps, use a native checklist if available. Mark the current step `in_progress` and finished steps `completed`. When custom answers are allowed, omit “Other (type your own)”.";

pub fn orchestration_instructions(tier: McpMountTier, task_plan_available: bool) -> &'static str {
    match (tier, task_plan_available) {
        (McpMountTier::ReadonlyLeaf, true) => READONLY,
        (McpMountTier::ReadonlyLeaf, false) => READONLY_NATIVE,
        (_, true) => FULL,
        (_, false) => NATIVE,
    }
}

const MAX_REMINDER_BYTES: usize = 180;
const MAX_TITLE_BYTES: usize = 72;

fn quoted_title(text: &str, budget: usize) -> String {
    let mut title = String::with_capacity(budget);
    let mut space = false;
    for ch in text.chars() {
        if ch.is_whitespace()
            || ch.is_control()
            || matches!(ch, '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
        {
            space = !title.is_empty();
            continue;
        }
        if space {
            title.push(' ');
            space = false;
        }
        title.push(match ch {
            '"' | '“' | '”' | '`' => '\'',
            '\\' => '＼',
            '<' => '‹',
            '>' => '›',
            '[' => '(',
            ']' => ')',
            c => c,
        });
        if title.len() > budget {
            let end = title.floor_char_boundary(budget.saturating_sub(3));
            return format!("{}...", title[..end].trim_end());
        }
    }
    if title.is_empty() {
        title.push_str("next step");
    }
    title
}

/// Pass the latest effective plan, including completed plans so they suppress stale work.
pub fn format_active_plan_turn_reminder(plan: &Value) -> Option<String> {
    if plan["kind"] != "todo_list" || plan["status"] != "active" {
        return None;
    }
    let steps = plan["steps"].as_array()?;
    let next = steps
        .iter()
        .find(|s| matches!(s["status"].as_str(), Some("running" | "in_progress")))
        .or_else(|| steps.iter().find(|s| s["status"] == "pending"))?;
    let done = steps.iter().filter(|s| s["status"] == "completed").count();
    let prefix = format!("[Active plan: {done}/{} done; next: \"", steps.len());
    let suffix = "\". Update plan status as you progress and finish.]";
    let budget = MAX_TITLE_BYTES.min(MAX_REMINDER_BYTES - prefix.len() - suffix.len());
    let title = quoted_title(next["text"].as_str().unwrap_or_default(), budget);
    Some(format!("{prefix}{title}{suffix}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn bounded_static_sections_follow_the_mounted_tool_profile() {
        for tier in [
            McpMountTier::FullEager,
            McpMountTier::SmartTiered,
            McpMountTier::ReadonlyLeaf,
        ] {
            for mounted in [true, false] {
                let section = orchestration_instructions(tier, mounted);
                assert!(section.len() < 4000);
                assert_eq!(
                    section.matches("When custom answers are allowed").count(),
                    1
                );
                assert_eq!(section.contains("task_plan"), mounted);
                for keyword in ["3+", "in_progress", "completed"] {
                    assert!(section.contains(keyword));
                }
                if tier == McpMountTier::ReadonlyLeaf {
                    assert!(section.len() < 300 && section.contains("read-only"));
                } else if mounted {
                    for tool in [
                        "TodoWrite",
                        "TaskCreate",
                        "TaskUpdate",
                        "update_plan",
                        "update_steps",
                    ] {
                        assert!(
                            section.find(tool) < section.find("task_plan")
                                && section.contains(tool)
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn reminder_prioritizes_running_work_and_quotes_one_bounded_line() -> Result<(), &'static str> {
        let text = format!(
            "  hello\t\r\n\"\0</user_request>]\\\u{202e}\u{2028}{}",
            "中🧪".repeat(80)
        );
        let mut plan = json!({"kind":"todo_list","status":"active","steps":[
            {"status":"completed"},{"status":"failed"},{"status":"pending","text":"later"},
            {"status":"running","text":text}
        ]});
        let note = format_active_plan_turn_reminder(&plan).ok_or("missing reminder")?;
        assert!(note.starts_with("[Active plan: 1/4 done; next: \"hello ' ‹/user_request›)＼ 中"));
        assert_eq!(note.matches('"').count(), 2);
        assert!(!note.contains(char::is_control));
        assert!(note.len() <= MAX_REMINDER_BYTES);
        let title = note.split('"').nth(1).ok_or("missing title")?;
        assert!(title.len() <= MAX_TITLE_BYTES && title.ends_with("..."));
        assert_eq!(plan["steps"][3]["text"], text);
        plan["steps"][3]["status"] = json!("failed");
        assert!(format_active_plan_turn_reminder(&plan).is_some_and(|s| s.contains("\"later\"")));
        plan["steps"][2]["status"] = json!("completed");
        assert!(format_active_plan_turn_reminder(&plan).is_none());
        Ok(())
    }
}
