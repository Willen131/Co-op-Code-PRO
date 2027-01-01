use super::*;
use crate::EventSink;
use coop_contracts::OrchestrationCommand;
use coop_orchestrator::CommandEnvelope;
use coop_sqlite::SqliteKernel;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct TempSink {
    dir: PathBuf,
    sink: EventSink,
}

impl TempSink {
    fn open(tag: &str) -> TestResult<Self> {
        let dir = std::env::temp_dir().join(format!(
            "coop-ho-{tag}-{:016x}",
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&dir)?;
        let kernel = Arc::new(SqliteKernel::open(&dir.join("state.sqlite"))?);
        Ok(Self {
            dir,
            sink: EventSink::new(kernel),
        })
    }
}

impl Drop for TempSink {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn cmd(id: &str, tid: &str, ty: &str, fields: Value, sec: u32) -> CommandEnvelope {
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

fn settle_run(
    sink: &EventSink,
    ids: (&str, &str, &str),
    status: &str,
    native_id: Option<&str>,
    workspace: Option<&str>,
    reached_provider: bool,
) -> TestResult {
    let tid = ids.0.to_owned();
    let run_id = ids.1.to_owned();
    let pt_id = ids.2.to_owned();
    let status = status.to_owned();
    let native_id = native_id.map(str::to_owned);
    let workspace = workspace.map(str::to_owned);
    sink.kernel().submit_write(move |tx| {
        tx.execute(
            "UPDATE orchestration_v2_projection_runs \
             SET status=?3, completed_at='2026-06-01T00:05:00Z', \
                 payload_json=json_set(payload_json,'$.status',?3,'$.startedAt','2026-06-01T00:04:00Z','$.completedAt','2026-06-01T00:05:00Z') \
             WHERE thread_id=?1 AND run_id=?2",
            (&tid, &run_id, &status),
        )?;
        let attempt_id: String = tx.query_row(
            "SELECT json_extract(payload_json,'$.activeAttemptId') FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2",
            (&tid, &run_id),
            |r| r.get(0),
        )?;
        let node_id: String = tx.query_row(
            "SELECT json_extract(payload_json,'$.rootNodeId') FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2",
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
             SET status=?3, payload_json=json_set(payload_json,'$.status',?3,'$.nativeThreadId',?4,'$.nativeWorkspaceRoot',?5) \
             WHERE thread_id=?1 AND attempt_id=?2",
            (&tid, &attempt_id, &status, native_id.as_deref(), workspace.as_deref()),
        )?;
        if let Some(nid) = native_id.as_deref() {
            tx.execute(
                "UPDATE orchestration_v2_projection_provider_threads \
                 SET status='idle', last_run_ordinal=?3, \
                     payload_json=json_set(payload_json,'$.status','idle','$.lastRunOrdinal',?3,\
                         '$.nativeThreadRef',json_object('driver',COALESCE(driver,provider_instance_id),'nativeId',?4,'strength','strong')) \
                 WHERE thread_id=?1 AND provider_thread_id=?2",
                (&tid, &pt_id, ord, nid),
            )?;
        }
        if reached_provider {
            tx.execute(
                "INSERT INTO orchestration_v2_projection_turn_items
                 (turn_item_id,thread_id,run_id,node_id,provider_thread_id,ordinal,type,status,updated_at,payload_json)
                 SELECT ?1,thread_id,run_id,node_id,provider_thread_id,ordinal+1,'assistant_message',
                        'completed',updated_at,json_object('text','partial reply')
                 FROM orchestration_v2_projection_turn_items WHERE thread_id=?2 AND run_id=?3 AND type='user_message'",
                (format!("reply:{run_id}"), &tid, &run_id),
            )?;
            tx.execute(
                "INSERT INTO orchestration_v2_projection_provider_turns \
                 (provider_turn_id,thread_id,provider_thread_id,node_id,run_attempt_id,ordinal,status,started_at,completed_at,payload_json) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,'2026-06-01T00:04:00Z','2026-06-01T00:05:00Z','{}')",
                (format!("pturn:{run_id}"), &tid, &pt_id, &node_id, &attempt_id, ord, &status),
            )?;
        }
        Ok(())
    })?;
    Ok(())
}

#[test]
fn pre_provider_failed_run_does_not_advance_target_last_seen_ordinal() -> TestResult {
    let ts = TempSink::open("last-seen")?;
    let sink = &ts.sink;
    let tid = "t-fail-seen";
    sink.decide_and_commit(cmd("cr", tid, "thread.create", json!({
        "projectId":"p1","title":"t","providerInstanceId":"codex","runtimeMode":"auto","interactionMode":"default"
    }), 1))?;
    let dispatch_one = |cid: &str, mid: &str, text: &str, inst: &str, model: &str, sec: u32| {
        sink.decide_and_commit(cmd(cid, tid, "message.dispatch", json!({
            "messageId":mid,"text":text,"attachments":[],
            "modelSelection":{"instanceId":inst,"model":model},
            "dispatchMode":{"type":"start_immediately"}
        }), sec))
    };
    let c1 = dispatch_one("m1", "msg1", "ROUND_1_CODEX", "codex", "gpt-5.4", 2)?;
    let pt_codex = c1.events.iter().find(|e| e.event.event_type == "run.created")
        .ok_or("r1")?.event.payload["providerThreadId"].as_str().ok_or("pt1")?.to_owned();
    settle_run(sink, (tid, "run:m1", &pt_codex), "completed", Some("cx-1"), None, true)?;

    let c2 = dispatch_one("m2", "msg2", "MUST_NOT_DROP_MSG_2", "claudeAgent", "claude-sonnet-4-6", 3)?;
    let pt_claude = c2.events.iter().find(|e| e.event.event_type == "run.created")
        .ok_or("r2")?.event.payload["providerThreadId"].as_str().ok_or("pt2")?.to_owned();
    settle_run(sink, (tid, "run:m2", &pt_claude), "completed", Some("cl-1"), None, true)?;

    // Run 3 switches back to codex but fails BEFORE reaching provider (no provider_turns row).
    let c3 = dispatch_one("m3", "msg3", "PRE_LAUNCH_FAILED_MSG_3", "codex", "gpt-5.4", 4)?;
    let pt_r3 = c3.events.iter().find(|e| e.event.event_type == "run.created")
        .ok_or("r3")?.event.payload["providerThreadId"].as_str().ok_or("pt3")?.to_owned();
    assert_eq!(pt_r3, pt_codex);
    settle_run(sink, (tid, "run:m3", &pt_codex), "failed", None, None, false)?;

    let c4 = dispatch_one("m4", "msg4", "MSG_4_CLAUDE", "claudeAgent", "claude-sonnet-4-6", 5)?;
    let pt_r4 = c4.events.iter().find(|e| e.event.event_type == "run.created")
        .ok_or("r4")?.event.payload["providerThreadId"].as_str().ok_or("pt4")?.to_owned();
    assert_eq!(pt_r4, pt_claude);
    settle_run(sink, (tid, "run:m4", &pt_claude), "completed", Some("cl-1"), None, true)?;

    // Run 5 returns to codex: last_seen must stay at ordinal 1 so runs 2, 3, and 4 are all included!
    let c5 = dispatch_one("m5", "msg5", "BACK_TO_CODEX_5", "codex", "gpt-5.4", 6)?;
    let ho5 = c5.events.iter().find(|e| e.event.event_type == "context-handoff.updated")
        .ok_or("missing handoff 5")?;
    assert_eq!(ho5.event.payload["strategy"], "delta_since_target_last_seen");
    assert_eq!(ho5.event.payload["coveredRunOrdinals"]["from"], 2);
    let summary5 = ho5.event.payload["summaryText"].as_str().unwrap_or_default();
    assert!(summary5.contains("MUST_NOT_DROP_MSG_2"), "{summary5}");
    assert!(summary5.contains("PRE_LAUNCH_FAILED_MSG_3"), "{summary5}");
    assert!(summary5.contains("MSG_4_CLAUDE"), "{summary5}");
    let sources = &c5.events.iter().find(|e| e.event.payload["type"] == "handoff")
        .ok_or("missing handoff item")?.event.payload;
    assert_eq!(sources["fromProviderInstanceIds"], json!(["claudeAgent"]));
    assert_eq!(sources["fromProviderThreadIds"], json!([pt_claude]));
    assert_eq!(sources["fromModelSelections"], json!([{"instanceId":"claudeAgent","model":"claude-sonnet-4-6"}]));
    settle_run(sink, (tid, "run:m5", &pt_codex), "failed", Some("cx-1"), None, true)?;

    // Contrast: Run 5 failed AFTER reaching provider (provider_turns row exists) -> Run 7 starts at ordinal 6.
    let c6 = dispatch_one("m6", "msg6", "MSG_6_CLAUDE", "claudeAgent", "claude-sonnet-4-6", 7)?;
    let _ = c6;
    settle_run(sink, (tid, "run:m6", &pt_claude), "completed", Some("cl-1"), None, true)?;
    let c7 = dispatch_one("m7", "msg7", "BACK_TO_CODEX_7", "codex", "gpt-5.4", 8)?;
    let ho7 = c7.events.iter().find(|e| e.event.event_type == "context-handoff.updated")
        .ok_or("missing handoff 7")?;
    assert_eq!(ho7.event.payload["coveredRunOrdinals"]["from"], 6);
    Ok(())
}

#[test]
fn workspace_change_forces_fresh_provider_thread_and_full_thread_summary() -> TestResult {
    let ts = TempSink::open("ws-change")?;
    let sink = &ts.sink;
    let tid = "t-ws";
    let ws_old = ts.dir.join("ws-old");
    let ws_new = ts.dir.join("ws-new");
    std::fs::create_dir_all(&ws_old)?;
    std::fs::create_dir_all(&ws_new)?;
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
    sink.decide_and_commit(cmd("cr", tid, "thread.create", json!({
        "projectId":"p-ws","title":"ws","providerInstanceId":"codex","runtimeMode":"auto","interactionMode":"default"
    }), 1))?;
    let c1 = sink.decide_and_commit(cmd("m1", tid, "message.dispatch", json!({
        "messageId":"msg1","text":"OLD_WS_SEED","attachments":[],
        "modelSelection":{"instanceId":"codex","model":"gpt-5.4"},"dispatchMode":{"type":"start_immediately"}
    }), 2))?;
    let pt_old = c1.events.iter().find(|e| e.event.event_type == "run.created")
        .ok_or("r1")?.event.payload["providerThreadId"].as_str().ok_or("pt1")?.to_owned();
    settle_run(sink, (tid, "run:m1", &pt_old), "completed", Some("cx-old"), Some(&ws_old_s), true)?;

    // Switch thread workspace to ws_new and run claudeAgent.
    sink.decide_and_commit(cmd("wt", tid, "thread.metadata.update", json!({"worktreePath":ws_new_s}), 3))?;
    let c2 = sink.decide_and_commit(cmd("m2", tid, "message.dispatch", json!({
        "messageId":"msg2","text":"NEW_WS_CLAUDE","attachments":[],
        "modelSelection":{"instanceId":"claudeAgent","model":"claude-sonnet-4-6"},"dispatchMode":{"type":"start_immediately"}
    }), 4))?;
    let pt_cl = c2.events.iter().find(|e| e.event.event_type == "run.created")
        .ok_or("r2")?.event.payload["providerThreadId"].as_str().ok_or("pt2")?.to_owned();
    settle_run(sink, (tid, "run:m2", &pt_cl), "completed", Some("cl-new"), Some(&ws_new_s), true)?;

    // Switch back to codex in ws_new: must NOT reuse pt_old (from ws_old); must create fresh PT + full_thread_summary!
    let c3 = sink.decide_and_commit(cmd("m3", tid, "message.dispatch", json!({
        "messageId":"msg3","text":"BACK_CODEX_NEW_WS","attachments":[],
        "modelSelection":{"instanceId":"codex","model":"gpt-5.4"},"dispatchMode":{"type":"start_immediately"}
    }), 5))?;
    let r3 = c3.events.iter().find(|e| e.event.event_type == "run.created").ok_or("r3")?;
    let pt_new = r3.event.payload["providerThreadId"].as_str().ok_or("pt3")?;
    assert_ne!(pt_new, pt_old, "must not reuse old-workspace providerThreadId");
    assert_eq!(pt_new, "provider-thread:m3");
    let ho3 = c3.events.iter().find(|e| e.event.event_type == "context-handoff.updated").ok_or("ho3")?;
    assert_eq!(ho3.event.payload["strategy"], "full_thread_summary");
    let sum3 = ho3.event.payload["summaryText"].as_str().unwrap_or_default();
    assert!(sum3.contains("OLD_WS_SEED") && sum3.contains("NEW_WS_CLAUDE"), "{sum3}");
    Ok(())
}

#[test]
fn provider_thread_handoff_ids_append_dedup_without_overwrite() -> TestResult {
    let mut pt = json!({"handoffIds": ["h1", "h2"]});
    super::handoff_budget::append_handoff_id(&mut pt, "h1");
    assert_eq!(pt["handoffIds"], json!(["h1", "h2"]));
    super::handoff_budget::append_handoff_id(&mut pt, "h3");
    assert_eq!(pt["handoffIds"], json!(["h1", "h2", "h3"]));

    let ts = TempSink::open("hids")?;
    let sink = &ts.sink;
    let tid = "t-hids";
    sink.decide_and_commit(cmd("cr", tid, "thread.create", json!({
        "projectId":"p1","title":"h","providerInstanceId":"codex","runtimeMode":"auto","interactionMode":"default"
    }), 1))?;
    let c1 = sink.decide_and_commit(cmd("m1", tid, "message.dispatch", json!({
        "messageId":"msg1","text":"one","attachments":[],
        "modelSelection":{"instanceId":"codex","model":"gpt-5.4"},"dispatchMode":{"type":"start_immediately"}
    }), 2))?;
    let pt_codex = c1.events.iter().find(|e| e.event.event_type == "run.created")
        .ok_or("r1")?.event.payload["providerThreadId"].as_str().ok_or("pt1")?.to_owned();
    settle_run(sink, (tid, "run:m1", &pt_codex), "completed", Some("cx-1"), None, true)?;
    let c2 = sink.decide_and_commit(cmd("m2", tid, "message.dispatch", json!({
        "messageId":"msg2","text":"two","attachments":[],
        "modelSelection":{"instanceId":"claudeAgent","model":"claude-sonnet-4-6"},"dispatchMode":{"type":"start_immediately"}
    }), 3))?;
    let pt_cl = c2.events.iter().find(|e| e.event.event_type == "run.created")
        .ok_or("r2")?.event.payload["providerThreadId"].as_str().ok_or("pt2")?.to_owned();
    settle_run(sink, (tid, "run:m2", &pt_cl), "completed", Some("cl-1"), None, true)?;
    let _ = sink.decide_and_commit(cmd("m3", tid, "message.dispatch", json!({
        "messageId":"msg3","text":"three","attachments":[],
        "modelSelection":{"instanceId":"codex","model":"gpt-5.4"},"dispatchMode":{"type":"start_immediately"}
    }), 4))?;
    settle_run(sink, (tid, "run:m3", &pt_codex), "completed", Some("cx-1"), None, true)?;
    let _ = sink.decide_and_commit(cmd("m4", tid, "message.dispatch", json!({
        "messageId":"msg4","text":"four","attachments":[],
        "modelSelection":{"instanceId":"claudeAgent","model":"claude-sonnet-4-6"},"dispatchMode":{"type":"start_immediately"}
    }), 5))?;
    settle_run(sink, (tid, "run:m4", &pt_cl), "completed", Some("cl-1"), None, true)?;
    let _ = sink.decide_and_commit(cmd("m5", tid, "message.dispatch", json!({
        "messageId":"msg5","text":"five","attachments":[],
        "modelSelection":{"instanceId":"codex","model":"gpt-5.4"},"dispatchMode":{"type":"start_immediately"}
    }), 6))?;
    let hids: Value = sink.kernel().read(|db| {
        let raw: String = db.query_row(
            "SELECT payload_json FROM orchestration_v2_projection_provider_threads WHERE provider_thread_id=?1",
            [&pt_codex],
            |r| r.get(0),
        )?;
        Ok(serde_json::from_str::<Value>(&raw).map_err(reject)?["handoffIds"].clone())
    })?;
    assert_eq!(hids, json!(["handoff:thread:m3", "handoff:thread:m5"]));
    Ok(())
}
