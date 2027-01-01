use super::*;

#[tokio::test]
async fn interrupted_checklist_merges_into_a_new_run_without_duplicate_active_plans() -> TestResult
{
    let (_home, services, scope) = fixture()?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    let args = json!({"steps":[
        {"id":"read","title":"Read","status":"completed"},
        {"id":"edit","title":"Edit","status":"in_progress"},
        {"id":"test","title":"Test","status":"pending"}
    ]});
    execute(&services, &scope, "task_plan", &args).await?;
    shell
        .dispatch_command(&json!({"type":"thread.stop","commandId":"pause","threadId":"parent"}))?;
    let paused = shell.thread_projection("parent")?;
    let old = &paused["plans"][0];
    assert_eq!(old["status"], "active");
    assert_eq!(old["steps"][1]["status"], "pending");
    assert!(old["steps"][1].get("durationAnchorAt").is_none());
    shell.dispatch_command(&json!({"type":"message.dispatch","commandId":"resume","threadId":"parent",
        "messageId":"again","text":"continue","attachments":[],"dispatchMode":{"type":"start_immediately"}}))?;
    let merge =
        json!({"mode":"merge","steps":[{"id":"edit","title":"Edit","status":"in_progress"}]});
    execute(&services, &scope, "task_plan", &merge).await?;
    let resumed = shell.thread_projection("parent")?;
    let plans = resumed["plans"].as_array().ok_or("missing plans")?;
    let mut active = plans.iter().filter(|plan| plan["status"] == "active");
    let next = active.next().ok_or("missing resumed plan")?;
    assert!(active.next().is_none());
    assert_ne!(next["id"], old["id"]);
    assert_ne!(next["runId"], old["runId"]);
    assert_ne!(next["nodeId"], old["nodeId"]);
    assert_eq!(next["steps"][0], old["steps"][0]);
    assert_eq!(next["steps"][1]["status"], "running");
    assert!(next["steps"][1]["durationAnchorAt"].is_string());
    assert_eq!(next["steps"][2]["id"], "test");
    assert_eq!(next["steps"][2]["status"], "pending");
    let old_status: String = shell.sqlite().read(|db| Ok(db.query_row(
        "SELECT status FROM orchestration_v2_projection_plans WHERE thread_id='parent' AND plan_id=?1",
        [old["id"].as_str()], |row| row.get(0))?))?;
    assert_eq!(old_status, "superseded");
    Ok(())
}
