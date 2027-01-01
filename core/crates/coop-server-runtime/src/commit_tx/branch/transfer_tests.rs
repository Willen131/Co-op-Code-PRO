//! Verify model-switch baselines and context transfers through the transactional event sink.
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use coop_contracts::OrchestrationCommand;
use coop_orchestrator::CommandEnvelope;
use coop_sqlite::SqliteKernel;
use serde_json::{Map, Value, json};

use crate::EventSink;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
static SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> TestResult<Self> {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("coop-ct-{tag}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn cmd(id: &str, tid: &str, ty: &str, fields: Value, at: &str) -> TestResult<CommandEnvelope> {
    let map: Map<String, Value> = serde_json::from_value(fields)?;
    Ok(CommandEnvelope {
        command_id: id.into(),
        thread_id: tid.into(),
        command: OrchestrationCommand { command_type: ty.into(), fields: map },
        occurred_at: at.into(),
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    })
}

fn record_reply(tx: &rusqlite::Connection, run_id: &str) -> rusqlite::Result<()> {
    let inserted = tx.execute(
        "INSERT INTO orchestration_v2_projection_turn_items
         (turn_item_id,thread_id,run_id,node_id,provider_thread_id,ordinal,type,status,updated_at,payload_json)
         SELECT 'reply:' || run_id,thread_id,run_id,node_id,provider_thread_id,ordinal+1,
                'assistant_message','completed',updated_at,json_object('text','reply to ' || run_id)
         FROM orchestration_v2_projection_turn_items WHERE run_id=?1 AND type='user_message'",
        [run_id],
    )?;
    assert_eq!(inserted, 1);
    Ok(())
}

#[test]
fn one_off_model_switch_uses_message_context_without_changing_thread_preferences() -> TestResult {
    let dir = TempDir::new("one-off-model")?;
    let kernel = Arc::new(SqliteKernel::open(&dir.0.join("state.sqlite"))?);
    let sink = EventSink::new(Arc::clone(&kernel));
    let at = "2026-12-01T00:00:00Z";
    let regular = json!({"instanceId":"codex","model":"main"});
    let temporary = json!({"instanceId":"codex","model":"alternate",
        "options":[{"id":"reasoningEffort","value":"medium"}]});
    let high = json!({"instanceId":"codex","model":"alternate",
        "options":[{"id":"reasoningEffort","value":"high"}]});
    sink.decide_and_commit(cmd("create", "t", "thread.create", json!({
        "projectId":"p","title":"T","providerInstanceId":"codex","modelSelection":high
    }), at)?)?;
    let send = |id: &str, default: &Value, once: Option<&Value>, fresh: bool| -> TestResult<Value> {
        let mut fields = json!({
            "messageId":format!("msg-{id}"),"text":"test","attachments":[],
            "modelSelection":default,"dispatchMode":{"type":"start_immediately"}
        });
        if let Some(selection) = once {
            fields["context"] = json!({"version":1,"records":[],"oneOffModelSelection":selection});
        }
        if fresh {
            fields["freshContext"] = json!(true);
        }
        let result = sink.decide_and_commit(cmd(id, "t", "message.dispatch", fields, at)?)?;
        let user = result.events.iter().find(|e| e.event.event_type == "turn-item.updated"
            && e.event.payload["type"] == "user_message").ok_or("missing user item")?;
        let run = result.events.iter().find(|e| e.event.event_type == "run.created")
            .ok_or("missing run")?;
        assert_eq!(&run.event.payload["modelSelection"], default);
        let run_id = format!("run:{id}");
        let saved: String = kernel.submit_write(move |tx| {
            record_reply(tx, &run_id)?;
            tx.execute("UPDATE orchestration_v2_projection_runs SET status='completed',
                payload_json=json_set(payload_json,'$.status','completed') WHERE run_id=?1",
                [&run_id])?;
            Ok(tx.query_row("SELECT json_extract(payload_json,'$.modelSelection')
                FROM orchestration_v2_projection_threads WHERE thread_id='t'", [], |r| r.get(0))?)
        })?;
        assert_eq!(&serde_json::from_str::<Value>(&saved)?, default);
        Ok(user.event.payload["modelSwitch"].clone())
    };
    assert_eq!(send("first", &regular, None, false)?, Value::Null);
    assert_eq!(send("once", &regular, Some(&temporary), false)?,
        json!({"from":regular,"to":temporary}));
    assert_eq!(send("repeat", &regular, Some(&temporary), false)?, Value::Null);
    assert_eq!(send("effort", &regular, Some(&high), false)?,
        json!({"from":temporary,"to":high}));
    assert_eq!(send("return", &regular, None, false)?, json!({"from":high,"to":regular}));
    assert_eq!(send("clear", &temporary, Some(&high), true)?, Value::Null);
    assert_eq!(send("after", &temporary, None, false)?, json!({"from":high,"to":temporary}));
    Ok(())
}

#[test]
fn scheduled_fresh_session_and_prelaunch_failure_preserve_the_last_user_model() -> TestResult {
    let dir = TempDir::new("switch-baseline")?;
    let kernel = Arc::new(SqliteKernel::open(&dir.0.join("state.sqlite"))?);
    let sink = EventSink::new(Arc::clone(&kernel));
    let at = "2026-12-01T00:00:00Z";
    let a = json!({"instanceId":"codex","model":"regular"});
    let b = json!({"instanceId":"codex","model":"temporary"});
    sink.decide_and_commit(cmd("create", "t", "thread.create", json!({
        "projectId":"p","title":"T","providerInstanceId":"codex","modelSelection":a
    }), at)?)?;
    let send = |id: &str, mut fields: Value, status: &'static str, started: bool| -> TestResult<Value> {
        fields["messageId"] = json!(format!("msg-{id}"));
        fields["text"] = json!("test");
        fields["dispatchMode"] = json!({"type":"start_immediately"});
        let result = sink.decide_and_commit(cmd(id, "t", "message.dispatch", fields, at)?)?;
        let user = result.events.iter().find(|e| e.event.event_type == "turn-item.updated"
            && e.event.payload["type"] == "user_message").ok_or("missing user item")?;
        let run_id = format!("run:{id}");
        kernel.submit_write(move |tx| {
            if status == "completed" || started {
                record_reply(tx, &run_id)?;
            }
            tx.execute("UPDATE orchestration_v2_projection_runs SET status=?1,
                payload_json=json_set(payload_json,'$.status',?1,'$.startedAt',?2) WHERE run_id=?3",
                (status, started.then_some(at), run_id))?;
            Ok(())
        })?;
        Ok(user.event.payload["modelSwitch"].clone())
    };
    // Historical completed runs can lack a start timestamp.
    send("first", json!({"modelSelection":a,"context":{"version":1,"records":[],
        "oneOffModelSelection":b}}), "completed", false)?;
    send("cron", json!({"freshContext":true,"scheduledTaskId":"job",
        "createdBy":"system","creationSource":"server"}), "completed", true)?;
    let expected = json!({"from":b,"to":a});
    assert_eq!(send("early", json!({"modelSelection":a}), "failed", false)?, expected);
    assert_eq!(send("started", json!({"modelSelection":a}), "failed", true)?, expected);
    assert_eq!(send("last", json!({"modelSelection":b}), "completed", true)?,
        json!({"from":a,"to":b}));
    Ok(())
}

#[test]
fn same_thread_handoff_aligns_contracts_orders_asc_and_suppresses_duplicate_model_switch() -> TestResult {
    let dir = TempDir::new("handoff-parity")?;
    let kernel = Arc::new(SqliteKernel::open(&dir.0.join("state.sqlite"))?);
    let sink = EventSink::new(Arc::clone(&kernel));
    sink.decide_and_commit(cmd("c0", "t1", "thread.create", json!({
        "projectId": "p1", "title": "T1", "providerInstanceId": "codex",
        "modelSelection": { "instanceId": "codex", "model": "gpt-5.3" }
    }), "2026-12-01T00:00:00Z")?)?;
    sink.decide_and_commit(cmd("c1", "t1", "message.dispatch", json!({
        "messageId": "m1", "text": "first", "attachments": [],
        "modelSelection": { "instanceId": "codex", "model": "gpt-5.3" },
        "dispatchMode": { "type": "start_immediately" }
    }), "2026-12-01T00:00:01Z")?)?;
    kernel.submit_write(|tx| {
        record_reply(tx, "run:c1")?;
        tx.execute("UPDATE orchestration_v2_projection_runs SET status='completed',completed_at='2026-12-01T00:00:02Z',payload_json=json_set(payload_json,'$.status','completed','$.completedAt','2026-12-01T00:00:02Z') WHERE run_id='run:c1'", [])?;
        tx.execute("UPDATE orchestration_v2_projection_provider_threads SET status='idle',last_run_ordinal=1,payload_json=json_set(payload_json,'$.nativeThreadRef',json_object('driver','codex','nativeId','nat-1','strength','strong')) WHERE provider_thread_id='provider-thread:c1'", [])?;
        Ok(())
    })?;
    // Same-instance model switch (gpt-5.3 -> gpt-5.4) MUST attach modelSwitch.
    let r2 = sink.decide_and_commit(cmd("c2", "t1", "message.dispatch", json!({
        "messageId": "m2", "text": "second", "attachments": [],
        "modelSelection": { "instanceId": "codex", "model": "gpt-5.4" },
        "dispatchMode": { "type": "start_immediately" }
    }), "2026-12-01T00:00:03Z")?)?;
    let r2_user = r2.events.iter().find(|e| e.event.event_type == "turn-item.updated" && e.event.payload["type"] == "user_message").ok_or("missing r2 user")?;
    assert!(r2_user.event.payload.get("modelSwitch").is_some());
    kernel.submit_write(|tx| {
        record_reply(tx, "run:c2")?;
        tx.execute("UPDATE orchestration_v2_projection_runs SET status='completed',completed_at='2026-12-01T00:00:04Z',payload_json=json_set(payload_json,'$.status','completed','$.completedAt','2026-12-01T00:00:04Z') WHERE run_id='run:c2'", [])?;
        tx.execute("UPDATE orchestration_v2_projection_provider_threads SET last_run_ordinal=2 WHERE provider_thread_id='provider-thread:c1'", [])?;
        Ok(())
    })?;
    // Cross-provider switch -> handoff MUST align contracts, sort ASC, and omit duplicate modelSwitch.
    let r3 = sink.decide_and_commit(cmd("c3", "t1", "message.dispatch", json!({
        "messageId": "m3", "text": "switch", "attachments": [],
        "modelSelection": { "instanceId": "claudeAgent", "model": "claude-sonnet-4-6" },
        "dispatchMode": { "type": "start_immediately" }
    }), "2026-12-01T00:00:05Z")?)?;
    let tx_ev = r3.events.iter().find(|e| e.event.event_type == "context-transfer.created").ok_or("missing transfer")?;
    assert_eq!(tx_ev.event.payload["sourcePoint"]["threadId"], "t1");
    assert_eq!(tx_ev.event.payload["sourcePoint"]["runId"], "run:c2");
    assert_eq!(tx_ev.event.payload["sourcePoint"]["providerThreadRef"]["nativeId"], "nat-1");
    assert_eq!(tx_ev.event.payload["basePoint"], Value::Null);
    assert_eq!(tx_ev.event.payload["createdBy"], "user");
    assert_eq!(tx_ev.event.payload["error"], Value::Null);
    assert!(tx_ev.event.payload.get("sourceTokenUsage").is_none());

    let ho_ev = r3.events.iter().find(|e| e.event.event_type == "context-handoff.updated").ok_or("missing handoff")?;
    assert!(ho_ev.event.payload.get("delivery").is_none());
    assert_eq!(ho_ev.event.payload["coveredRunOrdinals"], json!({ "from": 1, "to": 2 }));

    let ho_item = r3.events.iter().find(|e| e.event.event_type == "turn-item.updated" && e.event.payload["type"] == "handoff").ok_or("missing handoff item")?;
    let r3_user = r3.events.iter().find(|e| e.event.event_type == "turn-item.updated" && e.event.payload["type"] == "user_message").ok_or("missing r3 user")?;
    assert!(r3_user.event.payload.get("modelSwitch").is_none(), "cross-provider handoff turn must not emit duplicate modelSwitch");
    assert_eq!(ho_item.event.payload["fromModelSelections"][0]["model"], "gpt-5.3");
    assert_eq!(ho_item.event.payload["fromModelSelections"][1]["model"], "gpt-5.4");
    assert_eq!(ho_item.event.payload["toModel"], "claude-sonnet-4-6");
    Ok(())
}

#[test]
fn fork_transfer_falls_back_created_by_to_user() -> TestResult {
    let dir = TempDir::new("fork-actor")?;
    let kernel = Arc::new(SqliteKernel::open(&dir.0.join("state.sqlite"))?);
    let sink = EventSink::new(Arc::clone(&kernel));
    sink.decide_and_commit(cmd("c0", "src", "thread.create", json!({
        "projectId": "p1", "title": "Src", "providerInstanceId": "codex"
    }), "2026-12-01T00:00:00Z")?)?;
    let fork = sink.decide_and_commit(cmd("f1", "dst", "thread.fork", json!({
        "sourceThreadId": "src", "targetThreadId": "dst",
        "sideChat": true, "sourcePoint": { "type": "latest_stable" },
        "createdBy": null, "creationSource": "web"
    }), "2026-12-01T00:00:01Z")?)?;
    let tx_ev = fork.events.iter().find(|e| e.event.event_type == "context-transfer.created").ok_or("missing fork transfer")?;
    assert_eq!(tx_ev.event.payload["createdBy"], "user");
    assert_eq!(tx_ev.event.payload["sourcePoint"], json!({ "threadId": "src" }));
    assert_eq!(tx_ev.event.payload["basePoint"], Value::Null);
    assert!(tx_ev.event.payload.get("error").is_some());
    assert!(tx_ev.event.payload.get("sourceTokenUsage").is_none());
    Ok(())
}
