use super::*;
use crate::provider_execution::{
    ProviderExecution,
    tests::{TestResult, dispatch, fixture},
};
use serde_json::json;
use std::{path::PathBuf, sync::Arc};

#[test]
fn provider_only_context_tracks_resolved_drivers_and_retries() -> TestResult {
    let (dir, sink) = fixture()?;
    let service = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    service.submit(&dispatch(&sink, "thread", "codex")?, &dir.0)?;
    let mut job = service
        .jobs
        .lock()
        .values()
        .next()
        .ok_or("no job")?
        .for_recovery("original".into());
    assert_eq!(prompt_section(&job), "");
    let router = Arc::new(coop_mcp::McpServerRouter::new(
        coop_mcp::McpSessionRegistry::new("test", "http://127.0.0.1/mcp"),
    ));
    job.router = Arc::downgrade(&router);
    job.run["providerInstanceId"] = json!("custom-instance");
    for driver in ["claudeAgent", "opencode", "pi", "muse", "cursor"] {
        job.driver = driver.into();
        assert!(prompt_section(&job).contains("3+"));
        assert_eq!(
            prompt_section(&job).contains("task_plan"),
            driver != "cursor"
        );
    }
    for driver in ["codex", "antigravity", "kiro", "grok", "fx", "acpRegistry"] {
        job.driver = driver.into();
        assert!(prompt_section(&job).is_empty());
        assert!(instructions(&job, true).contains("task_plan"));
        assert!(!instructions(&job, false).contains("task_plan"));
    }
    job.driver = "codex".into();
    job.access.read_only = true;
    prepare(&sink, &mut job)?;
    assert_eq!(job.text, "original");
    assert_eq!(job.base_prompt, "synthetic only");
    job.driver = "claudeAgent".into();
    job.one_off_selection = Some(json!({
        "instanceId": "custom-instance",
        "model": "opus",
        "options": [{"id":"effort","value":"high"}]
    }));
    assert!(prompt_section(&job).contains("read-only"));
    job.access.read_only = false;
    prepare(&sink, &mut job)?;
    assert_eq!(job.text, "original");
    assert_eq!(job.base_prompt, "synthetic only");
    for prompt in [&job.text, &job.base_prompt] {
        let attempt = job.for_recovery(prompt.clone());
        let request = crate::provider_execution::claude::request(&attempt, None)?;
        assert_eq!(request.prompt, *prompt);
        let section = request.options["appendSystemPrompt"]
            .as_str()
            .ok_or("Claude system instructions missing")?;
        assert_eq!(section.matches("## Co-op Code orchestration").count(), 1);
        assert!(section.contains("task_plan"));
    }
    assert_eq!(job.raw_text, "synthetic only");
    Ok(())
}

#[test]
fn latest_effective_plan_respects_context_boundaries_and_turn_access() -> TestResult {
    let (dir, sink) = fixture()?;
    let service = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    service.submit(&dispatch(&sink, "thread", "codex")?, &dir.0)?;
    let mut job = service
        .jobs
        .lock()
        .values()
        .next()
        .ok_or("no job")?
        .for_recovery("continue".into());
    sink.kernel().submit_write(|db| {
        db.execute_batch(r#"
            INSERT INTO orchestration_v2_projection_runs
                (run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
            VALUES ('prev','thread',2,'codex','interrupted','now','{}'),
                   ('later','thread',3,'codex','rolled_back','now','{"freshContext":true}'),
                   ('now','thread',4,'codex','starting','now','{}');
            INSERT INTO orchestration_v2_projection_plans
                (plan_id,thread_id,run_id,node_id,kind,status,payload_json)
            VALUES ('todo','thread','prev','n','todo_list','active',
                    '{"kind":"todo_list","status":"active","steps":[{"status":"pending","text":"inspect logs"}]}'),
                   ('new','thread','later','n2','todo_list','completed',
                    '{"kind":"todo_list","status":"completed","steps":[]}'),
                   ('current','thread','now','n3','todo_list','completed','{}');
        "#)?;
        Ok(())
    })?;
    job.run["ordinal"] = json!(4);
    let mut delivery = job.for_recovery(job.text.clone());
    prepare(&sink, &mut delivery)?;
    assert!(delivery.text.contains("next: \"inspect logs\""));
    assert!(delivery.base_prompt.contains("next: \"inspect logs\""));
    assert_eq!(delivery.raw_text, "synthetic only");
    for excluded in ["subagent", "read_only", "freshContext", "compact"] {
        let mut skipped = job.for_recovery(
            if excluded == "compact" {
                "/compact details"
            } else {
                "continue"
            }
            .into(),
        );
        skipped.access.subagent = excluded == "subagent";
        skipped.access.read_only = excluded == "read_only";
        skipped.run["freshContext"] = json!(excluded == "freshContext");
        let original = skipped.text.clone();
        prepare(&sink, &mut skipped)?;
        assert_eq!(skipped.text, original);
        assert_eq!(skipped.base_prompt, job.base_prompt);
    }
    sink.kernel().submit_write(|db| {
        db.execute("UPDATE orchestration_v2_projection_runs SET status='completed',payload_json='{}' WHERE run_id='later'", [])?;
        Ok(())
    })?;
    assert!(previous_reminder(&sink, &job)?.is_none());
    sink.kernel().submit_write(|db| {
        db.execute(
            "UPDATE orchestration_v2_projection_plans SET status='superseded' WHERE plan_id='new'",
            [],
        )?;
        Ok(())
    })?;
    assert!(previous_reminder(&sink, &job)?.is_some());
    sink.kernel().submit_write(|db| {
        db.execute("UPDATE orchestration_v2_projection_runs SET payload_json='{\"freshContext\":true}' WHERE run_id='later'", [])?;
        Ok(())
    })?;
    assert!(previous_reminder(&sink, &job)?.is_none());
    Ok(())
}
