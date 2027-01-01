use super::*;
use crate::{ProviderExecution, claude_tasks::ClaudeTasks};
use coop_contracts::OrchestrationCommand;
use coop_orchestrator::{CommandEnvelope, OutboxStatus};
use coop_sqlite::SqliteKernel;
use std::{fs, path::PathBuf, process::Command, sync::Arc};

struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const FIXTURE: &str = r##"
use std::io::{self,BufRead};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let stdin=io::stdin();
    let mut input=stdin.lock().lines();
    assert!(input.next().ok_or("unexpected EOF")??.contains("\"initialize\""));
    println!("{}",r#"{"type":"control_response","response":{"request_id":"init","subtype":"success","response":{}}}"#);
    let user=input.next().ok_or("unexpected EOF")??;
    if user.contains("interrupt thread") {
        println!("{}",r#"{"type":"system","subtype":"init","session_id":"native"}
{"type":"assistant","message":{"id":"partial","content":[{"type":"text","text":"stopping"}],"usage":{"input_tokens":48,"output_tokens":2}}}"#);
        let request=input.next().ok_or("unexpected EOF")??;
        assert!(request.contains("\"subtype\":\"interrupt\""));
        println!("{}",r#"{"type":"result","subtype":"error","session_id":"native","errors":["interrupted"],"usage":{"input_tokens":150,"output_tokens":17},"modelUsage":{"test":{"contextWindow":150000}}}"#);
        return Ok(());
    }
    if user.contains("continue thread"){
        let args=std::env::args().collect::<Vec<_>>();
        assert!(args.windows(2).any(|pair|pair==["--resume","native"]));
        println!("{}",r#"{"type":"system","subtype":"init","session_id":"native"}
{"type":"stream_event","event":{"type":"message_start","message":{"id":"first","usage":{"input_tokens":80,"output_tokens":1}}}}
{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"be"}}}
{"type":"stream_event","parent_tool_use_id":"worker","event":{"type":"message_start","message":{"id":"first","usage":{"input_tokens":84000,"output_tokens":12}}}}
{"type":"assistant","parent_tool_use_id":"worker","message":{"id":"first","content":[{"type":"thinking","thinking":"child thought"},{"type":"tool_use","id":"todo","name":"TaskCreate","input":{"subject":"child only"}}]}}
{"type":"user","parent_tool_use_id":"worker","message":{"content":[{"type":"tool_result","tool_use_id":"todo","content":"Task #99 created successfully: child only"}]}}
{"type":"stream_event","parent_tool_use_id":"worker","event":{"type":"message_stop"}}
{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"fore"}}}
{"type":"stream_event","event":{"type":"content_block_delta","index":1,"delta":{"type":"thinking_delta","thinking":"step "}}}
{"type":"stream_event","event":{"type":"content_block_delta","index":1,"delta":{"type":"thinking_delta","thinking":"two"}}}
{"type":"stream_event","event":{"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"todo","name":"TodoWrite","input":{}}}}
{"type":"stream_event","event":{"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"todos\":[{\"content\":\"inspect\",\"status\":\"in_progress\"}]}"}}}
{"type":"stream_event","event":{"type":"content_block_stop","index":2}}
{"type":"stream_event","event":{"type":"message_stop"}}
{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"todo","content":"written"}]}}
{"type":"assistant","message":{"id":"next","content":[{"type":"tool_use","id":"create","name":"TaskCreate","input":{"subject":"verify"}}]}}
{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"create","content":"Task #42 created successfully: verify"}]}}
{"type":"assistant","message":{"id":"last","content":[{"type":"tool_use","id":"update","name":"TaskUpdate","input":{"taskId":"42","status":"completed"}}]}}
{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"update","content":"updated"}]}}
{"type":"stream_event","event":{"type":"message_start","message":{"id":"second","usage":{"input_tokens":160,"cache_read_input_tokens":10,"cache_creation_input_tokens":5}}}}
{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"after"}}}
{"type":"stream_event","event":{"type":"message_delta","usage":{"output_tokens":7}}}
{"type":"stream_event","event":{"type":"message_stop"}}
{"type":"result","subtype":"success","session_id":"native"}
{"type":"prompt_suggestion","session_id":"native","suggestion":"  Review the diff  "}"#);
        return Ok(());
    }
    assert!(user.contains("synthetic prompt"));
    println!("{}",r#"{"type":"system","subtype":"init","session_id":"native"}
{"type":"system","subtype":"compact_boundary","session_id":"native","uuid":"a","compact_metadata":{}}
{"type":"user","isCompactSummary":true,"session_id":"native","message":{"content":[{"type":"text","text":"first"}]}}
{"type":"system","subtype":"compact_boundary","session_id":"native","uuid":"b","compact_metadata":{}}
{"type":"user","isCompactSummary":true,"session_id":"native","message":{"content":"second"}}
{"type":"assistant","message":{"id":"message","role":"assistant","content":[{"type":"text","text":"answer"}],"usage":{"input_tokens":100,"cache_read_input_tokens":8,"cache_creation_input_tokens":4,"output_tokens":10}}}
{"type":"assistant","parent_tool_use_id":"internal","message":{"id":"child","role":"assistant","content":[{"type":"text","text":"internal"}],"usage":{"input_tokens":90000}}}
{"type":"system","subtype":"task_started","task_type":"local_workflow","task_id":"wf","session_id":"native"}
{"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"bg","task_type":"local_bash","description":"build"}],"session_id":"native"}
{"type":"result","subtype":"success","session_id":"native","duration_ms":3456,"total_cost_usd":0.13,"modelUsage":{"test":{"contextWindow":200000}},"usage":{"input_tokens":340,"cache_read_input_tokens":24,"cache_creation_input_tokens":16,"output_tokens":80}}"#);
    let req=input.next().ok_or("unexpected EOF")??;
    assert!(req.contains("stop_task") && req.contains("\"task_id\":\"wf\""));
    let id=req.split("\"request_id\":\"").nth(1).ok_or("missing request id")?.split('"').next().ok_or("empty id")?;
    println!("{}",r#"{"type":"control_response","response":{"request_id":"RID","subtype":"success","response":{}}}
{"type":"system","subtype":"task_notification","task_id":"wf","status":"stopped","session_id":"native"}
{"type":"system","subtype":"background_tasks_changed","tasks":[],"session_id":"native"}"#.replace("RID",id));
    Ok(())
}
"##;

#[tokio::test]
async fn tool_input_generation_counts_only_main_output_before_and_after_execution()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::provider_execution::tests::{dispatch, fixture};
    let (dir, sink) = fixture()?;
    let service = ProviderExecution::configured(
        sink.clone(),
        None,
        Some(PathBuf::new()),
        Default::default(),
        None,
        Default::default(),
    )?;
    let mut commit = dispatch(&sink, "meter", DRIVER_KIND)?;
    for event in &mut commit.events {
        if event.event.event_type == "run.created" {
            event.event.payload["modelSelection"]["options"] = json!([]);
        }
    }
    service.submit(&commit, &dir.0)?;
    let store = service.pool.store();
    let row = store
        .claim_next(
            "worker",
            coop_orchestrator::ClaimPlanOptions {
                now_ms: 1_800_000_000_000,
                ..Default::default()
            },
        )?
        .ok_or("missing claim")?;
    let job = service
        .jobs
        .lock()
        .remove(&row.effect_id)
        .ok_or("missing job")?;
    let ctx = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
    let mut state = Turn::new(&sink, &ctx, &job);
    let mut transcript = control::Transcript::default();
    let mut meter = usage::Meter::default();
    let now = std::time::Instant::now();
    state.set_timing_now(now);
    state.mark_prompt_dispatched();
    state.thread_id = Some("native".into());
    state.turn_id = Some("a".into());
    state.publish("running", None).await?;
    let extra = serde_json::from_value(json!({"streaming":true,"messageId":"answer"}))?;
    for (ms, item) in [
        (
            300,
            json!({"type":"tool_use","id":"tool","name":"Read","input":{}}),
        ),
        (
            500,
            json!({"type":"input_json_delta","id":"tool","partial_json":"{}"}),
        ),
        (
            600,
            json!({"type":"tool_input","id":"tool","name":"Read","input":{}}),
        ),
        (
            12000,
            json!({"type":"tool_result","tool_use_id":"tool","content":"done"}),
        ),
        (12400, json!({"type":"thinking","thinking":"done"})),
    ] {
        state.set_timing_now(now + Duration::from_millis(ms));
        transcript.activity(&mut state, &item, &extra).await?;
        if ms == 500 {
            assert_eq!(state.timing_usage(40)["outputDurationMs"], 500);
        }
    }
    for frame in [
        json!({"messageId":"answer","usage":{"input_tokens":100,"output_tokens":40}}),
        json!({"messageId":"child","parent_tool_use_id":"x","usage":{"output_tokens":1200}}),
    ] {
        meter
            .assistant(&mut state, frame.as_object().ok_or("missing metadata")?)
            .await?;
    }
    let result = json!({"usage":{"input_tokens":9999,"output_tokens":1240},"total_cost_usd":0.5});
    meter
        .result(&job, &mut state, result.as_object().ok_or("missing bill")?)
        .await?;
    let usage = state.compaction.turn_usage();
    let timing = state.timing_usage(usage["outputTokens"].as_u64().ok_or("missing output")?);
    assert_eq!(
        timing,
        json!({"outputTokens":40,"ttftMs":300,"outputDurationMs":1000})
    );
    assert_eq!(usage["totalCostUsd"], 0.5);
    Ok(())
}

#[tokio::test]
async fn background_controls_target_the_live_claude_session_after_result()
-> Result<(), Box<dyn std::error::Error>> {
    let dir =
        Fixture(std::env::temp_dir().join(format!("claude-live-{:032x}", rand::random::<u128>())));
    fs::create_dir_all(&dir.0)?;
    let executable = dir
        .0
        .join(format!("claude{}", std::env::consts::EXE_SUFFIX));
    fs::write(dir.0.join("fixture.rs"), FIXTURE)?;
    let status = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .current_dir(&dir.0)
        .arg("fixture.rs")
        .arg("-o")
        .arg(&executable)
        .status()?;
    assert!(status.success());
    let sink = EventSink::new(Arc::new(SqliteKernel::open(&dir.0.join("db.sqlite"))?));
    let tasks = ClaudeTasks::default();
    let service =
        ProviderExecution::start_with_claude(sink.clone(), None, Some(executable), tasks.clone())?;
    let dispatch = |kind: &str, fields: Value| {
        sink.decide_and_commit(CommandEnvelope {
            command_id: format!("test:{kind}"),
            thread_id: "t".into(),
            command: OrchestrationCommand {
                command_type: kind.into(),
                fields: fields.as_object().cloned().unwrap_or_default(),
            },
            occurred_at: "2026-12-01T00:00:00.000Z".into(),
            existing_receipt: None,
            max_runtime_mode_ceiling: None,
            parent_read_only: false,
        })
    };
    dispatch(
        "thread.create",
        json!({"projectId":"p","title":"test","providerInstanceId":"claudeAgent","runtimeMode":"approval-required","interactionMode":"default"}),
    )?;
    let commit = dispatch(
        "message.dispatch",
        json!({"messageId":"m","text":"synthetic prompt","attachments":[],"modelSelection":{"instanceId":"claudeAgent","model":"test"},"dispatchMode":{"type":"start_immediately"}}),
    )?;
    let mut events = sink.subscribe_thread("t");
    service.submit(&commit, &dir.0)?;
    let mut workflow = None;
    let mut starting = false;
    let mut running = false;
    let sid = loop {
        let e = events.recv().await?;
        let p = &e.event.payload;
        match e.event.event_type.as_str() {
            "subagent.updated" if p["workflow"].is_object() => {
                workflow = p["id"].as_str().map(str::to_owned)
            }
            "provider-thread.updated" if p["pendingBackgroundTasks"][0]["taskId"] == "bg" => {
                break p["providerSessionId"]
                    .as_str()
                    .ok_or("missing session")?
                    .to_owned();
            }
            "run.updated" if p["status"] == "starting" => {
                assert!(!starting && !running);
                assert_eq!(p["launchPhase"], "starting");
                starting = true;
            }
            "run.updated" if p["status"] == "running" => {
                assert!(starting);
                assert!(p.get("launchPhase").is_none());
                running = true;
            }
            "run.updated" => {
                return Err(
                    format!("unexpected run status: {} {}", p["status"], p["error"]).into(),
                );
            }
            _ => {}
        }
    };
    assert!(running, "background tasks must follow the running event");
    let wf = workflow.ok_or("missing workflow")?;
    let (running, thread, turn) = usage_snapshot(&sink, 1)?;
    assert_eq!(running, "running");
    assert_eq!(thread["contextUsage"]["usedTokens"], 122);
    assert_eq!(turn["tokenUsage"]["usedTokens"], 122);
    let summaries: String = sink.kernel().read(|db| {
        Ok(db.query_row(
        "SELECT group_concat(coalesce(json_extract(payload_json,'$.summary'),'-') ORDER BY ordinal)
         FROM orchestration_v2_projection_turn_items WHERE type='compaction'",
        [], |row| row.get(0),
    )?)
    })?;
    assert_eq!(summaries, "first,second");
    let ids = ["bg".to_owned(), "other".to_owned()];
    assert!(
        tasks
            .await_background_tasks(sink.kernel(), "wrong", &sid, DRIVER_KIND, &ids, true)
            .await
            .is_err()
    );
    let result = tasks
        .await_background_tasks(sink.kernel(), "t", &sid, DRIVER_KIND, &ids, true)
        .await?;
    assert_eq!(result, json!({"matched":["bg"],"unmatched":["other"]}));
    tasks.stop_workflow(sink.kernel(), "t", &wf, None).await?;
    timeout(Duration::from_secs(15), async {
        loop {
            let event = events.recv().await?;
            let p = &event.event.payload;
            if event.event.event_type == "run.updated"
                && matches!(
                    p["status"].as_str(),
                    Some("completed" | "interrupted" | "failed" | "cancelled" | "rolled_back")
                )
            {
                assert_eq!(p["status"], "completed", "{p}");
                assert!(p.get("launchPhase").is_none());
                return Ok::<_, tokio::sync::broadcast::error::RecvError>(());
            }
        }
    })
    .await??;
    service.drain().await?;
    assert_eq!(
        service.pool.store().list_rows()?[0].status,
        OutboxStatus::Succeeded
    );
    assert!(
        tasks
            .await_background_tasks(sink.kernel(), "t", &sid, DRIVER_KIND, &ids, true)
            .await
            .is_err()
    );
    let (status,text,session):(String,String,String)=sink.kernel().read(|db|Ok(db.query_row(
       "SELECT s.status,m.search_text,json_extract(a.payload_json,'$.nativeThreadId')
          FROM orchestration_v2_projection_subagents s JOIN orchestration_v2_projection_messages m USING(run_id)
          JOIN orchestration_v2_projection_run_attempts a USING(run_id)
          WHERE s.subagent_id=?1 AND m.role='assistant'",[&wf],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?))?;
    assert_eq!(
        (status, text, session),
        ("cancelled".into(), "answer".into(), "native".into())
    );
    let (status, thread, turn) = usage_snapshot(&sink, 1)?;
    assert_eq!(status, "completed");
    assert_eq!(thread["contextUsage"]["usedTokens"], 122);
    assert_eq!(thread["contextUsage"]["maxTokens"], 200000);
    assert!(thread.get("postCompactionPending").is_none());
    assert_eq!(turn["tokenUsage"]["inputTokens"], 112);
    assert_eq!(turn["tokenUsage"]["cachedInputTokens"], 8);
    assert_eq!(turn["tokenUsage"]["outputTokens"], 10);
    assert_eq!(thread["contextUsage"]["inputTokens"], 112);
    assert_eq!(thread["contextUsage"]["cacheCreationTokens"], 4);
    assert_eq!(turn["turnTokenUsage"]["hasSubagents"], true);
    assert_eq!(turn["turnTokenUsage"]["inputTokens"], 112);
    assert_eq!(turn["turnTokenUsage"]["outputTokens"], 10);
    assert!(turn["turnTokenUsage"].get("otherUsage").is_none());
    assert_eq!(turn["turnTokenUsage"]["cacheCreationTokens"], 4);
    assert_eq!(turn["turnTokenUsage"]["totalCostUsd"], 0.13);
    assert_eq!(turn["turnTokenUsage"]["durationMs"], 3456);
    assert!(turn["turnTokenUsage"]["ttftMs"].is_u64());
    assert!(turn["turnTokenUsage"].get("outputDurationMs").is_none());
    let follow=sink.decide_and_commit(CommandEnvelope{
        command_id:"test:follow".into(),thread_id:"t".into(),
        command:OrchestrationCommand{command_type:"message.dispatch".into(),fields:serde_json::from_value(json!({
            "messageId":"m2","text":"continue thread","attachments":[],
            "modelSelection":{"instanceId":"claudeAgent","model":"test"},"dispatchMode":{"type":"start_immediately"}
        }))?},occurred_at:"2026-12-01T00:01:00.000Z".into(),existing_receipt:None,max_runtime_mode_ceiling:None,parent_read_only:false,
    })?;
    let mut suggestions = tasks.suggestions("t");
    service.submit(&follow, &dir.0)?;
    service.drain().await?;
    suggestions.changed().await?;
    let suggestion = suggestions.borrow_and_update().clone();
    assert_eq!(suggestion["runId"], "run:test:follow");
    assert_eq!(suggestion["text"], "Review the diff");
    let (_, thread, turn) = usage_snapshot(&sink, 2)?;
    assert_eq!(thread["contextUsage"]["usedTokens"], 182);
    assert_eq!(turn["tokenUsage"]["inputTokens"], 255);
    assert_eq!(turn["tokenUsage"]["outputTokens"], 8);
    assert_eq!(turn["turnTokenUsage"]["inputTokens"], 255);
    assert_eq!(turn["turnTokenUsage"]["outputTokens"], 8);
    assert_eq!(
        turn["turnTokenUsage"]["otherUsage"],
        json!({"inputTokens":84000,"outputTokens":12})
    );
    assert_eq!(thread["contextUsage"]["inputTokens"], 175);
    assert_eq!(thread["contextUsage"]["outputTokens"], 7);
    assert_timeline(&sink)?;
    interrupt_with_final_usage(&service, &sink, &dir.0).await?;
    service.shutdown().await;
    assert_eq!(
        service.pool.store().list_rows()?[1].status,
        OutboxStatus::Succeeded
    );
    Ok(())
}

async fn interrupt_with_final_usage(
    service: &ProviderExecution,
    sink: &EventSink,
    root: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let commit = sink.decide_and_commit(CommandEnvelope {
        command_id: "test:interrupt".into(),
        thread_id: "t".into(),
        command: OrchestrationCommand {
            command_type: "message.dispatch".into(),
            fields: serde_json::from_value(json!({
                "messageId":"m3","text":"interrupt thread","attachments":[],
                "modelSelection":{"instanceId":"claudeAgent","model":"test"},
                "dispatchMode":{"type":"start_immediately"}
            }))?,
        },
        occurred_at: "2026-12-01T00:02:00.000Z".into(),
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    })?;
    let mut events = sink.subscribe_thread("t");
    service.submit(&commit, root)?;
    timeout(Duration::from_secs(15), async {
        loop {
            let e = events.recv().await?;
            if e.event.event_type == "message.updated" && e.event.payload["text"] == "stopping" {
                return Ok::<_, tokio::sync::broadcast::error::RecvError>(());
            }
        }
    })
    .await??;
    assert!(service.interrupt("t", "run:test:interrupt"));
    timeout(Duration::from_secs(15), service.drain()).await??;
    let (status, thread, turn) = usage_snapshot(sink, 3)?;
    assert_eq!(status, "interrupted");
    assert_eq!(thread["contextUsage"]["usedTokens"], 50);
    assert_eq!(thread["contextUsage"]["maxTokens"], 150000);
    assert_eq!(turn["tokenUsage"]["inputTokens"], 48);
    assert_eq!(turn["tokenUsage"]["outputTokens"], 2);
    assert_eq!(turn["turnTokenUsage"]["outputTokens"], 2);
    assert_eq!(turn["turnTokenUsage"]["inputTokens"], 48);
    assert!(turn["turnTokenUsage"]["ttftMs"].is_u64());
    Ok(())
}

fn usage_snapshot(
    sink: &EventSink,
    ordinal: i64,
) -> Result<(String, Value, Value), Box<dyn std::error::Error>> {
    let (status, thread, turn): (String, String, String) = sink.kernel().read(|db| {
        Ok(db.query_row(
            "SELECT t.status, p.payload_json, t.payload_json
         FROM orchestration_v2_projection_provider_turns t
         JOIN orchestration_v2_projection_provider_threads p USING (provider_thread_id)
         WHERE t.thread_id='t' AND t.ordinal=?1",
            [ordinal],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?)
    })?;
    Ok((
        status,
        serde_json::from_str(&thread)?,
        serde_json::from_str(&turn)?,
    ))
}

fn assert_timeline(sink: &EventSink) -> Result<(), Box<dyn std::error::Error>> {
    let (items, plan): (String, String) = sink.kernel().read(|db| Ok(db.query_row(
        "SELECT json_group_array(json(i.payload_json) ORDER BY i.ordinal),
            (SELECT payload_json FROM orchestration_v2_projection_plans
             WHERE run_id=?1 AND kind='todo_list' AND status='completed')
         FROM orchestration_v2_projection_turn_items i
         WHERE i.run_id=?1 AND i.type IN ('assistant_message','reasoning','dynamic_tool','todo_list')",
        ["run:test:follow"], |r| Ok((r.get(0)?, r.get(1)?)),
    )?))?;
    let items: Vec<Value> = serde_json::from_str(&items)?;
    let plan: Value = serde_json::from_str(&plan)?;
    assert_eq!(items.len(), 8);
    let child = &items[1];
    assert_eq!(child["parentItemId"], "worker");
    assert_eq!(child["toolName"], "TaskCreate");
    assert_eq!(child["input"]["subject"], "child only");
    assert_eq!(child["output"], "Task #99 created successfully: child only");
    assert_eq!(child["status"], "completed");
    let items = items
        .into_iter()
        .filter(|v| v["parentItemId"].is_null())
        .collect::<Vec<_>>();
    assert_eq!(items.len(), 7);
    assert!(items.iter().all(|item| item["status"] == "completed"));
    assert_eq!(items[0]["text"], "before");
    assert_eq!(items[1]["text"], "step two");
    assert_eq!(items[2]["toolName"], "TodoWrite");
    assert_eq!(items[2]["input"]["todos"][0]["content"], "inspect");
    assert_eq!(items[2]["output"], "written");
    assert_eq!(items[3]["type"], "todo_list");
    assert_eq!(items[3]["steps"], plan["steps"]);
    assert_eq!(plan["steps"].as_array().map(Vec::len), Some(1));
    assert_eq!(plan["steps"][0]["text"], "verify");
    assert_eq!(plan["steps"][0]["id"], "42");
    assert_eq!(items[4]["toolName"], "TaskCreate");
    assert_eq!(items[5]["toolName"], "TaskUpdate");
    assert_eq!(items[6]["text"], "after");
    for index in [0, 1, 6] {
        assert_eq!(items[index]["streaming"], false);
        assert!(items[index]["completedAt"].is_string());
    }
    Ok(())
}

#[test]
fn startup_stderr_keeps_the_root_cause_after_redaction_and_capping() {
    let err = coop_provider_claude::ClaudeProviderError::WithStderr {
        source: Box::new(std::io::Error::from(std::io::ErrorKind::BrokenPipe).into()),
        stderr: format!(
            "{} Bearer secret_token HTTP 403 forbidden",
            "x".repeat(8000)
        ),
    };
    let failure = startup_error(err).to_string();
    assert!(failure.ends_with("HTTP 403 forbidden"));
    assert!(!failure.contains("secret_token"));
}
