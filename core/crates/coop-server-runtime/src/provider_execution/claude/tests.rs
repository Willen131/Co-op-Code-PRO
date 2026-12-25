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
fn main(){
    let stdin=io::stdin();
    let mut input=stdin.lock().lines().map(Result::unwrap);
    assert!(input.next().unwrap().contains("\"initialize\""));
    println!("{}",r#"{"type":"control_response","response":{"request_id":"init","subtype":"success","response":{}}}"#);
    let user=input.next().unwrap();
    if user.contains("continue thread"){
        let args=std::env::args().collect::<Vec<_>>();
        assert!(args.windows(2).any(|pair|pair==["--resume","native"]));
        println!("{}",r#"{"type":"system","subtype":"init","session_id":"native"}
{"type":"result","subtype":"success","session_id":"native"}
{"type":"prompt_suggestion","session_id":"native","suggestion":"  Review the diff  "}"#);
        return;
    }
    assert!(user.contains("synthetic prompt"));
    println!("{}",r#"{"type":"system","subtype":"init","session_id":"native"}
{"type":"system","subtype":"compact_boundary","session_id":"native","uuid":"a","compact_metadata":{}}
{"type":"user","isCompactSummary":true,"session_id":"native","message":{"content":[{"type":"text","text":"first"}]}}
{"type":"system","subtype":"compact_boundary","session_id":"native","uuid":"b","compact_metadata":{}}
{"type":"user","isCompactSummary":true,"session_id":"native","message":{"content":"second"}}
{"type":"assistant","message":{"id":"message","role":"assistant","content":[{"type":"text","text":"answer"}]}}
{"type":"system","subtype":"task_started","task_type":"local_workflow","task_id":"wf","session_id":"native"}
{"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"bg","task_type":"local_bash","description":"build"}],"session_id":"native"}
{"type":"result","subtype":"success","session_id":"native"}"#);
    let req=input.next().unwrap();
    assert!(req.contains("stop_task") && req.contains("\"task_id\":\"wf\""));
    let id=req.split("\"request_id\":\"").nth(1).unwrap().split('"').next().unwrap();
    println!("{}",r#"{"type":"control_response","response":{"request_id":"RID","subtype":"success","response":{}}}
{"type":"system","subtype":"task_notification","task_id":"wf","status":"stopped","session_id":"native"}
{"type":"system","subtype":"background_tasks_changed","tasks":[],"session_id":"native"}"#.replace("RID",id));
}
"##;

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
            "run.updated" if p["status"] != "running" => {
                return Err(
                    format!("unexpected run status: {} {}", p["status"], p["error"]).into(),
                );
            }
            _ => {}
        }
    };
    let wf = workflow.ok_or("missing workflow")?;
    let summaries: String = sink.kernel().read(|db| Ok(db.query_row(
        "SELECT group_concat(coalesce(json_extract(payload_json,'$.summary'),'-') ORDER BY ordinal)
         FROM orchestration_v2_projection_turn_items WHERE type='compaction'",
        [], |row| row.get(0),
    )?))?;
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
    service.shutdown().await;
    assert_eq!(
        service.pool.store().list_rows()?[1].status,
        OutboxStatus::Succeeded
    );
    Ok(())
}
