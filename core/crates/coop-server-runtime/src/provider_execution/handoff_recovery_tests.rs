use super::*;
use coop_contracts::OrchestrationCommand;
use coop_orchestrator::{ClaimPlanOptions, CommandEnvelope};
use coop_sqlite::SqliteKernel;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex as StdMutex};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> TestResult<Self> {
        let dir = std::env::temp_dir().join(format!(
            "coop-rec-{tag}-{:016x}",
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn env_cmd(id: &str, tid: &str, ty: &str, fields: Value, sec: u32) -> CommandEnvelope {
    CommandEnvelope {
        command_id: id.into(),
        thread_id: tid.into(),
        command: OrchestrationCommand {
            command_type: ty.into(),
            fields: fields.as_object().cloned().unwrap_or_default(),
        },
        occurred_at: format!("2026-06-01T00:{:02}:{:02}.000Z", sec / 60, sec % 60),
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    }
}

async fn spawn_stale_opencode_v1() -> TestResult<(String, Arc<StdMutex<Vec<String>>>, tokio::task::JoinHandle<()>)> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let captured = Arc::new(StdMutex::new(Vec::new()));
    let cap_clone = Arc::clone(&captured);
    let handle = tokio::spawn(async move {
        let mut buf = vec![0u8; 256 * 1024];
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut total = 0usize;
            let mut header_end = None;
            let mut content_len = 0usize;
            while let Ok(n) = stream.read(&mut buf[total..]).await {
                if n == 0 { break; }
                total += n;
                if header_end.is_none()
                    && let Some(pos) = buf[..total].windows(4).position(|w| w == b"\r\n\r\n")
                {
                    header_end = Some(pos + 4);
                    let head = String::from_utf8_lossy(&buf[..pos]);
                    content_len = head
                        .lines()
                        .find_map(|l| {
                            l.split_once(':')
                                .filter(|(k, _)| k.trim().eq_ignore_ascii_case("content-length"))
                                .and_then(|(_, v)| v.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                }
                if let Some(end) = header_end && total >= end + content_len {
                    break;
                }
            }
            if total == 0 { continue; }
            let end = header_end.unwrap_or(total);
            let head = String::from_utf8_lossy(&buf[..end]);
            let body = String::from_utf8_lossy(&buf[end..total]).into_owned();
            let first = head.lines().next().unwrap_or("");
            let mut parts = first.split_whitespace();
            let method = parts.next().unwrap_or("");
            let path = parts.next().unwrap_or("").split('?').next().unwrap_or("");
            let (status, resp_body) = match (method, path) {
                ("GET", "/global/health") => ("200 OK", r#"{"healthy":true,"version":"1.2.0"}"#.to_owned()),
                ("GET", "/session/stale-s1") => ("404 Not Found", r#"{"error":"session expired"}"#.to_owned()),
                ("POST", "/session") => ("200 OK", r#"{"id":"fresh-s2","permission":[{"permission":"*","pattern":"*","action":"allow"}]}"#.to_owned()),
                ("POST", "/session/fresh-s2/message") => {
                    if let Ok(mut g) = cap_clone.lock() { g.push(body); }
                    ("200 OK", r#"{"info":{"id":"m2","role":"assistant","sessionID":"fresh-s2","time":{"completed":1}},"parts":[{"type":"text","text":"recovered cleanly"}]}"#.to_owned())
                }
                _ => ("404 Not Found", "{}".to_owned()),
            };
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                resp_body.len()
            );
            let _ = stream.write_all(resp.as_bytes()).await;
        }
    });
    Ok((origin, captured, handle))
}

fn mark_run_completed(
    sink: &EventSink,
    tid: &str,
    run_id: &str,
    pt_id: &str,
    native_id: &str,
    workspace: &Path,
) -> TestResult {
    let tid = tid.to_owned();
    let run_id = run_id.to_owned();
    let pt_id = pt_id.to_owned();
    let native_id = native_id.to_owned();
    let ws = workspace.to_string_lossy().into_owned();
    sink.kernel().submit_write(move |tx| {
        tx.execute(
            "INSERT INTO orchestration_v2_projection_turn_items
             (turn_item_id,thread_id,run_id,node_id,provider_thread_id,ordinal,type,status,updated_at,payload_json)
             SELECT 'reply:' || run_id,thread_id,run_id,node_id,provider_thread_id,ordinal+1,
                    'assistant_message','completed',updated_at,json_object('text','reply to ' || run_id)
             FROM orchestration_v2_projection_turn_items WHERE thread_id=?1 AND run_id=?2 AND type='user_message'",
            (&tid, &run_id),
        )?;
        tx.execute(
            "UPDATE orchestration_v2_projection_runs \
             SET status='completed', completed_at='2026-06-01T00:05:00Z', \
                 payload_json=json_set(payload_json,'$.status','completed','$.startedAt','2026-06-01T00:04:00Z','$.completedAt','2026-06-01T00:05:00Z') \
             WHERE thread_id=?1 AND run_id=?2",
            (&tid, &run_id),
        )?;
        let attempt_id: String = tx.query_row(
            "SELECT json_extract(payload_json,'$.activeAttemptId') FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2",
            (&tid, &run_id),
            |r| r.get(0),
        )?;
        let ord: i64 = tx.query_row(
            "SELECT ordinal FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2",
            (&tid, &run_id),
            |r| r.get(0),
        )?;
        tx.execute(
            "UPDATE orchestration_v2_projection_run_attempts \
             SET status='completed', payload_json=json_set(payload_json,'$.status','completed','$.nativeThreadId',?3,'$.nativeWorkspaceRoot',?4) \
             WHERE thread_id=?1 AND attempt_id=?2",
            (&tid, &attempt_id, &native_id, &ws),
        )?;
        tx.execute(
            "UPDATE orchestration_v2_projection_provider_threads \
             SET status='idle', last_run_ordinal=?3, \
                 payload_json=json_set(payload_json,'$.status','idle','$.lastRunOrdinal',?3,\
                     '$.nativeThreadRef',json_object('driver',COALESCE(driver,provider_instance_id),'nativeId',?4,'strength','strong')) \
             WHERE thread_id=?1 AND provider_thread_id=?2",
            (&tid, &pt_id, ord, &native_id),
        )?;
        tx.execute(
            "UPDATE orchestration_v2_effect_outbox SET status='succeeded' WHERE thread_id=?1",
            [&tid],
        )?;
        Ok(())
    })?;
    Ok(())
}

#[tokio::test]
async fn delta_handoff_stale_resume_recovery_avoids_double_handoff_and_single_timeline_card() -> TestResult {
    let dir = TempDir::new("no-double")?;
    let (origin, captured, server_task) = spawn_stale_opencode_v1().await?;
    let sink = EventSink::new(Arc::new(SqliteKernel::open(&dir.0.join("state.sqlite"))?));
    let prog = programs::Program {
        driver: "opencode", path: PathBuf::new(), args: vec![], auth_method: None, environment: vec![],
    };
    let service = ProviderExecution::configured(
        sink.clone(), None, None, Default::default(), None,
        programs::Programs::from([("opencode".into(), prog)]),
    )?;
    *service.meta.write() = HashMap::from([(
        "opencode".to_owned(),
        programs::ProgramMeta { server_url: Some(origin), ..Default::default() },
    )]);

    let tid = "t-no-double";
    sink.decide_and_commit(env_cmd("cr", tid, "thread.create", json!({
        "projectId":"p1","title":"nd","providerInstanceId":"opencode","runtimeMode":"full-access","interactionMode":"default"
    }), 1))?;
    let c1 = sink.decide_and_commit(env_cmd("m1", tid, "message.dispatch", json!({
        "messageId":"msg1","text":"SEED_ALPHA_111","attachments":[],
        "modelSelection":{"instanceId":"opencode","model":"openai/gpt-4o","options":[]},
        "dispatchMode":{"type":"start_immediately"}
    }), 2))?;
    let pt_oc = c1.events.iter().find(|e| e.event.event_type == "run.created")
        .ok_or("r1")?.event.payload["providerThreadId"].as_str().ok_or("pt1")?.to_owned();
    mark_run_completed(&sink, tid, "run:m1", &pt_oc, "stale-s1", &dir.0)?;

    let c2 = sink.decide_and_commit(env_cmd("m2", tid, "message.dispatch", json!({
        "messageId":"msg2","text":"DELTA_MARKER_333","attachments":[],
        "modelSelection":{"instanceId":"claudeAgent","model":"claude-sonnet-4-6","options":[]},
        "dispatchMode":{"type":"start_immediately"}
    }), 3))?;
    let pt_cl = c2.events.iter().find(|e| e.event.event_type == "run.created")
        .ok_or("r2")?.event.payload["providerThreadId"].as_str().ok_or("pt2")?.to_owned();
    mark_run_completed(&sink, tid, "run:m2", &pt_cl, "cl-s1", &dir.0)?;

    // Run 3 returns to opencode -> submit emits delta handoff + handoff card; resume will fail on stale-s1!
    let c3 = sink.decide_and_commit(env_cmd("m3", tid, "message.dispatch", json!({
        "messageId":"msg3","text":"CURRENT_MSG_444","attachments":[],
        "modelSelection":{"instanceId":"opencode","model":"openai/gpt-4o","options":[]},
        "dispatchMode":{"type":"start_immediately"}
    }), 4))?;
    service.submit(&c3, &dir.0)?;
    let store = service.pool.store();
    let row = store
        .claim_next("worker", ClaimPlanOptions { now_ms: 1_800_000_000_000, ..Default::default() })?
        .ok_or("missing claim")?;
    let job = service.jobs.lock().remove(&row.effect_id).ok_or("missing job")?;
    assert_eq!(job.resume.as_deref(), Some("stale-s1"));
    assert_eq!(job.base_prompt, "CURRENT_MSG_444");
    assert!(job.text.contains("Context handoff (delta_since_target_last_seen)"));
    assert!(!job.base_prompt.contains("Context handoff"));

    let ctx = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
    let handler = Handler {
        programs: service.programs.clone(), meta: service.meta.clone(),
        cleanup_hook: service.cleanup_hook.clone(), codex_home: None, claude: None,
        tasks: Default::default(), rollbacks: service.rollbacks.clone(),
        jobs: service.jobs.clone(), sink: sink.clone(), executable: None,
    };
    let outcome = recovery::execute_with_recovery(&handler, &ctx, &job).await?;
    server_task.abort();
    assert!(matches!(outcome, EffectOutcome::Succeeded), "{outcome:?}");

    let sent = captured.lock().map_err(|_| "poisoned")?.clone();
    assert_eq!(sent.len(), 1, "expected single fresh recovery prompt delivery");
    let body: Value = serde_json::from_str(&sent[0])?;
    let delivered = body["parts"][0]["text"].as_str().ok_or("missing prompt part")?;
    assert_eq!(delivered.matches("Context handoff (").count(), 1, "double handoff detected: {delivered}");
    assert!(delivered.contains("Context handoff (full_thread_summary)"), "{delivered}");
    assert!(!delivered.contains("delta_since_target_last_seen"), "{delivered}");
    assert!(delivered.contains("SEED_ALPHA_111") && delivered.contains("DELTA_MARKER_333"));
    assert!(delivered.starts_with("CURRENT_MSG_444\n\n[Recovery context]\n"), "{delivered}");
    assert_eq!(delivered.matches("CURRENT_MSG_444").count(), 1);

    let (ho_cards, active_ho_strat, superseded_cnt): (i64, String, i64) = sink.kernel().read(|db| Ok((
        db.query_row("SELECT count(*) FROM orchestration_v2_projection_turn_items WHERE thread_id=?1 AND run_id='run:m3' AND type='handoff'", [tid], |r| r.get(0))?,
        db.query_row("SELECT strategy FROM orchestration_v2_projection_context_handoffs WHERE thread_id=?1 AND target_run_id='run:m3' AND status='ready'", [tid], |r| r.get(0))?,
        db.query_row("SELECT count(*) FROM orchestration_v2_projection_context_handoffs WHERE thread_id=?1 AND target_run_id='run:m3' AND status='superseded'", [tid], |r| r.get(0))?,
    )))?;
    assert_eq!(ho_cards, 1, "must reuse existing handoff card instead of stacking two");
    assert_eq!(active_ho_strat, "full_thread_summary");
    assert_eq!(superseded_cnt, 1);
    let pt_raw: String = sink.kernel().read(|db| {
        Ok(db.query_row(
            "SELECT payload_json FROM orchestration_v2_projection_provider_threads WHERE provider_thread_id=?1",
            [&pt_oc],
            |r| r.get(0),
        )?)
    })?;
    let pt_hids = serde_json::from_str::<Value>(&pt_raw)?["handoffIds"].clone();
    let arr = pt_hids.as_array().ok_or("missing handoffIds array")?;
    assert_eq!(arr.len(), 2, "expected delta + recovery handoff IDs preserved: {pt_hids}");
    assert_eq!(arr[0], "handoff:thread:m3");
    assert!(arr[1].as_str().is_some_and(|s| s.starts_with("handoff:recovery:")));
    Ok(())
}

#[test]
fn admit_new_provider_thread_after_workspace_change_sets_no_wrong_root() -> TestResult {
    let dir = TempDir::new("ws-admit")?;
    let ws_old = dir.0.join("ws-old");
    let ws_new = dir.0.join("ws-new");
    std::fs::create_dir_all(&ws_old)?;
    std::fs::create_dir_all(&ws_new)?;
    let sink = EventSink::new(Arc::new(SqliteKernel::open(&dir.0.join("state.sqlite"))?));
    let service = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    let ws_old_s = ws_old.to_string_lossy().into_owned();
    let ws_new_s = ws_new.to_string_lossy().into_owned();
    let ws_old_db = ws_old_s.clone();
    sink.kernel().submit_write(move |tx| {
        tx.execute(
            "INSERT INTO projection_projects (project_id,title,workspace_root,scripts_json,created_at,updated_at) \
             VALUES ('p-ws','P',?1,'[]','2026-06-01T00:00:00Z','2026-06-01T00:00:00Z')",
            [&ws_old_db],
        )?;
        Ok(())
    })?;
    let tid = "t-ws-admit";
    sink.decide_and_commit(env_cmd("cr", tid, "thread.create", json!({
        "projectId":"p-ws","title":"ws","providerInstanceId":"codex","runtimeMode":"auto","interactionMode":"default"
    }), 1))?;
    let c1 = sink.decide_and_commit(env_cmd("m1", tid, "message.dispatch", json!({
        "messageId":"msg1","text":"FIRST_WS","attachments":[],
        "modelSelection":{"instanceId":"codex","model":"gpt-5.4"},"dispatchMode":{"type":"start_immediately"}
    }), 2))?;
    let pt_old = c1.events.iter().find(|e| e.event.event_type == "run.created")
        .ok_or("r1")?.event.payload["providerThreadId"].as_str().ok_or("pt1")?.to_owned();
    mark_run_completed(&sink, tid, "run:m1", &pt_old, "cx-old", &ws_old)?;

    sink.decide_and_commit(env_cmd("wt", tid, "thread.metadata.update", json!({"worktreePath":ws_new_s}), 3))?;
    let c2 = sink.decide_and_commit(env_cmd("m2", tid, "message.dispatch", json!({
        "messageId":"msg2","text":"CLAUDE_NEW_WS","attachments":[],
        "modelSelection":{"instanceId":"claudeAgent","model":"claude-sonnet-4-6"},"dispatchMode":{"type":"start_immediately"}
    }), 4))?;
    let pt_cl = c2.events.iter().find(|e| e.event.event_type == "run.created")
        .ok_or("r2")?.event.payload["providerThreadId"].as_str().ok_or("pt2")?.to_owned();
    mark_run_completed(&sink, tid, "run:m2", &pt_cl, "cl-new", &ws_new)?;

    let c3 = sink.decide_and_commit(env_cmd("m3", tid, "message.dispatch", json!({
        "messageId":"msg3","text":"BACK_TO_CODEX","attachments":[],
        "modelSelection":{"instanceId":"codex","model":"gpt-5.4"},"dispatchMode":{"type":"start_immediately"}
    }), 5))?;
    service.submit(&c3, &ws_new)?;
    let job = service
        .jobs
        .lock()
        .values()
        .find(|j| j.thread == tid)
        .cloned()
        .ok_or("missing admitted job")?;
    assert_eq!(job.run["providerThreadId"], "provider-thread:m3");
    assert!(job.resume.is_none(), "fresh provider_thread must not scavenge old session");
    assert!(!job.needs_recovery_handoff, "fresh provider_thread must not trigger wrong_root recovery");
    assert_eq!(job.base_prompt, "BACK_TO_CODEX");
    assert!(job.text.contains("Context handoff (full_thread_summary)"));
    assert!(job.for_recovery("RECOVERED".into()).base_prompt == "BACK_TO_CODEX");
    Ok(())
}

#[test]
fn base_prompt_preserves_source_plan_and_excludes_missed_unsent_turns() -> TestResult {
    let dir = TempDir::new("base-plan")?;
    let sink = EventSink::new(Arc::new(SqliteKernel::open(&dir.0.join("state.sqlite"))?));
    let service = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    let tid = "t-plan-missed";
    sink.decide_and_commit(env_cmd("cr", tid, "thread.create", json!({
        "projectId":"p1","title":"pm","providerInstanceId":"codex","runtimeMode":"auto","interactionMode":"default"
    }), 1))?;
    let c1 = sink.decide_and_commit(env_cmd("m1", tid, "message.dispatch", json!({
        "messageId":"msg1","text":"initial","attachments":[],
        "modelSelection":{"instanceId":"codex","model":"gpt-5.4"},"dispatchMode":{"type":"start_immediately"}
    }), 2))?;
    let pt = c1.events.iter().find(|e| e.event.event_type == "run.created")
        .ok_or("r1")?.event.payload["providerThreadId"].as_str().ok_or("pt1")?.to_owned();
    mark_run_completed(&sink, tid, "run:m1", &pt, "cx-s1", &dir.0)?;

    // Insert an unsent failed run on the same PT (no provider_turns row) + an active proposed_plan.
    let c2 = sink.decide_and_commit(env_cmd("m2", tid, "message.dispatch", json!({
        "messageId":"msg2","text":"MISSED_UNSENT_TURN_TEXT","attachments":[],
        "modelSelection":{"instanceId":"codex","model":"gpt-5.4"},"dispatchMode":{"type":"start_immediately"}
    }), 3))?;
    let _ = c2;
    sink.kernel().submit_write(|tx| {
        tx.execute(
            "UPDATE orchestration_v2_projection_runs \
             SET status='failed', completed_at='2026-06-01T00:04:00Z', \
                 payload_json=json_set(payload_json,'$.status','failed','$.completedAt','2026-06-01T00:04:00Z') \
             WHERE thread_id='t-plan-missed' AND run_id='run:m2'",
            [],
        )?;
        tx.execute("UPDATE orchestration_v2_effect_outbox SET status='failed' WHERE thread_id='t-plan-missed'", [])?;
        tx.execute(
            "INSERT INTO orchestration_v2_projection_plans (plan_id,thread_id,node_id,run_id,kind,status,payload_json) \
             VALUES ('plan-1','t-plan-missed','node:m1','run:m1','proposed_plan','active',?1)",
            [json!({"id":"plan-1","kind":"proposed_plan","markdown":"PLAN_BODY_XYZ"}).to_string()],
        )?;
        Ok(())
    })?;

    let c3 = sink.decide_and_commit(env_cmd("m3", tid, "message.dispatch", json!({
        "messageId":"msg3","text":"EXECUTE_NOW","attachments":[],
        "modelSelection":{"instanceId":"codex","model":"gpt-5.4"},"dispatchMode":{"type":"start_immediately"},
        "sourcePlanRef":{"threadId":tid,"planId":"plan-1"}
    }), 4))?;
    service.submit(&c3, &dir.0)?;
    let job = service
        .jobs
        .lock()
        .values()
        .find(|j| j.thread == tid)
        .cloned()
        .ok_or("missing job")?;
    assert!(job.text.contains("MISSED_UNSENT_TURN_TEXT"), "job.text should keep missed turns: {}", job.text);
    assert!(job.text.contains("PLAN_BODY_XYZ") && job.text.contains("EXECUTE_NOW"));
    assert!(job.base_prompt.contains("PLAN_BODY_XYZ") && job.base_prompt.contains("EXECUTE_NOW"));
    assert!(!job.base_prompt.contains("MISSED_UNSENT_TURN_TEXT"), "base_prompt must exclude missed turns: {}", job.base_prompt);
    Ok(())
}
