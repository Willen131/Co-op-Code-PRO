use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn batch(command: &str) -> CommitCommandInput {
    CommitCommandInput {
        command_id: command.to_owned(),
        command_type: "provider.event".into(),
        aggregate_kind: "thread".into(),
        aggregate_id: "thread".into(),
        occurred_at: "2026-01-01T10:00:03Z".into(),
        actor_kind: "provider".into(),
        events: vec![],
        effects: vec![],
        cancel_outbox: None,
        barrier_threads: vec![],
    }
}

fn fixture() -> Result<Connection, Box<dyn std::error::Error>> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(
        "CREATE TABLE orchestration_v2_projection_runs(thread_id, run_id, status, ordinal);
         INSERT INTO orchestration_v2_projection_runs VALUES ('thread','r','running',1);
         CREATE TABLE orchestration_v2_projection_nodes(thread_id, run_id, node_id, kind, status, payload_json);
         CREATE TABLE orchestration_v2_projection_plans(thread_id, run_id, node_id, plan_id, kind, status, payload_json);
         CREATE TABLE orchestration_v2_projection_turn_items(thread_id, run_id, node_id, type, status, ordinal, payload_json);"
    )?;
    let steps = json!([
        {"id":"read","text":"Read","status":"completed","durationMs":321},
        {"id":"test","text":"Test","status":"running","durationAnchorAt":"2026-01-01T10:00:01Z"},
        {"id":"report","text":"Report","status":"pending"}
    ]);
    let node =
        json!({"threadId":"thread","runId":"r","id":"node","kind":"todo_list","status":"running"});
    let plan = json!({"threadId":"thread","runId":"r","nodeId":"node","id":"mcp","kind":"todo_list","status":"active","steps":steps});
    let item = json!({"threadId":"thread","runId":"r","nodeId":"node","id":"card","type":"todo_list",
        "status":"running","ordinal":4,"steps":steps,"planId":"mcp","nativeItemRef":{"nativeId":"mcp:task_plan:r"}});
    db.execute("INSERT INTO orchestration_v2_projection_nodes VALUES ('thread','r','node','todo_list','running',?1)",[node.to_string()])?;
    db.execute("INSERT INTO orchestration_v2_projection_plans VALUES ('thread','r','node','mcp','todo_list','active',?1)",[plan.to_string()])?;
    db.execute("INSERT INTO orchestration_v2_projection_turn_items VALUES ('thread','r','node','todo_list','running',4,?1)",[item.to_string()])?;
    Ok(db)
}

fn payload<'a>(input: &'a CommitCommandInput, kind: &str) -> Result<&'a Value, &'static str> {
    let mut found = input.events.iter().filter(|e| e.event_type == kind);
    let first = found.next().ok_or("missing event")?;
    assert!(found.next().is_none());
    Ok(&first.payload)
}

#[test]
fn direct_failure_and_interruption_pause_work_but_explicit_completion_finishes_it() -> TestResult {
    let db = fixture()?;
    for status in ["failed", "interrupted", "completed"] {
        let mut input = batch("direct:end");
        settle_direct_plan(&db, &mut input, "r", status)?;
        let plan = payload(&input, "plan.updated")?;
        let item = payload(&input, "turn-item.updated")?;
        assert_eq!(payload(&input, "node.updated")?["status"], status);
        assert_eq!(item["status"], status);
        assert_eq!(item["steps"], plan["steps"]);
        assert_eq!(plan["steps"][0]["durationMs"], 321);
        if status == "completed" {
            assert_eq!(plan["status"], "completed");
            assert_eq!(plan["steps"][1]["durationMs"], 2000);
            assert_eq!(plan["steps"][2]["status"], "completed");
        } else {
            assert_eq!(plan["status"], "active");
            assert_eq!(plan["steps"][1]["status"], "pending");
            assert!(plan["steps"][1].get("durationAnchorAt").is_none());
            assert_eq!(plan["steps"][2]["status"], "pending");
        }
    }
    Ok(())
}

fn native(steps: &Value) -> CommitCommandInput {
    let mut input = batch("native");
    emit(
        &mut input,
        "plan.updated",
        "r",
        json!({"id":"cached","kind":"todo_list","nodeId":"root","steps":steps,"status":"active"}),
    );
    emit(
        &mut input,
        "turn-item.updated",
        "r",
        json!({"id":"cached-card","type":"todo_list","nodeId":"root","steps":steps,"planId":"cached"}),
    );
    input
}

#[test]
fn authoritative_plan_blocks_stale_snapshots_and_cached_closes_but_accepts_progress() -> TestResult
{
    let db = fixture()?;
    let stale = json!([{"id":"step-0","text":"Read","status":"running"}]);
    let mut update = native(&stale);
    prepare_provider_plans(&db, &mut update)?;
    assert!(update.events.is_empty());
    let mut close = native(&stale);
    emit(
        &mut close,
        "run.updated",
        "r",
        json!({"id":"r","status":"completed"}),
    );
    prepare_provider_plans(&db, &mut close)?;
    let plan = payload(&close, "plan.updated")?;
    assert_eq!(plan["id"], "mcp");
    assert_eq!(plan["status"], "active");
    assert_eq!(plan["steps"][1]["status"], "pending");
    let item = payload(&close, "turn-item.updated")?;
    assert_eq!(item["status"], "interrupted");
    assert_eq!(item["steps"], plan["steps"]);
    assert_eq!(item["id"], "card");
    let mut progress = native(&json!([
        {"id":"step-0","text":"Read","status":"completed"},
        {"id":"step-1","text":"Test","status":"completed"},
        {"id":"step-2","text":"Report","status":"running"}
    ]));
    prepare_provider_plans(&db, &mut progress)?;
    let plan = payload(&progress, "plan.updated")?;
    assert_eq!(plan["id"], "mcp");
    assert_eq!(plan["steps"][0]["durationMs"], 321);
    assert_eq!(plan["steps"][1]["id"], "test");
    assert_eq!(plan["steps"][1]["durationMs"], 2000);
    assert_eq!(plan["steps"][2]["durationAnchorAt"], progress.occurred_at);
    assert_eq!(
        payload(&progress, "turn-item.updated")?["steps"],
        plan["steps"]
    );
    Ok(())
}

#[test]
fn existing_duplicate_native_card_is_superseded_even_if_it_is_newer() -> TestResult {
    let db = fixture()?;
    db.execute_batch(
        "INSERT INTO orchestration_v2_projection_plans
         SELECT thread_id,run_id,'root','old',kind,status,
           json_set(payload_json,'$.id','old','$.nodeId','root')
         FROM orchestration_v2_projection_plans WHERE plan_id='mcp';
         INSERT INTO orchestration_v2_projection_turn_items
         SELECT thread_id,run_id,'root',type,status,5,
           json_set(payload_json,'$.id','old-card','$.nodeId','root','$.planId','old','$.nativeItemRef',NULL)
         FROM orchestration_v2_projection_turn_items WHERE ordinal=4;"
    )?;
    for authoritative in ["active", "completed"] {
        db.execute(
            "UPDATE orchestration_v2_projection_plans SET status=?1 WHERE plan_id='mcp'",
            [authoritative],
        )?;
        let mut input = batch("stop");
        settle_direct_plan(&db, &mut input, "r", "interrupted")?;
        let plans: Vec<_> = input
            .events
            .iter()
            .filter(|event| event.event_type == "plan.updated")
            .map(|event| &event.payload)
            .collect();
        assert_eq!(
            plans
                .iter()
                .filter(|plan| plan["status"] == "active")
                .count(),
            usize::from(authoritative == "active")
        );
        assert!(
            plans
                .iter()
                .any(|plan| plan["id"] == "old" && plan["status"] == "superseded")
        );
    }
    Ok(())
}
