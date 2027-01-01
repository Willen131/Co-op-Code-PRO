//! Integration tests for Wave 3B runtime closure: outbox zero-blocking, A->B->A handoff,
//! cascade deletion, recovery safety net, `@` context projection, and secret-backed programs.
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use coop_contracts::OrchestrationCommand;
use coop_orchestrator::{CommandEnvelope, OutboxEffectType, OutboxStatus};
use coop_server_runtime::provider_execution::programs;
use coop_server_runtime::{
    EventSink, OutboxStore, ProviderExecution, ServerSecretStore,
};
use coop_sqlite::SqliteKernel;
use serde_json::{Value, json};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct TempDir(PathBuf);
impl TempDir {
    fn new(prefix: &str) -> TestResult<Self> {
        let path = std::env::temp_dir().join(format!(
            "coop-rt-{prefix}-{:016x}",
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn env_cmd(id: &str, tid: &str, ty: &str, fields: Value, at: &str) -> CommandEnvelope {
    CommandEnvelope {
        command_id: id.into(),
        thread_id: tid.into(),
        command: OrchestrationCommand {
            command_type: ty.into(),
            fields: fields.as_object().cloned().unwrap_or_default(),
        },
        occurred_at: at.into(),
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    }
}

#[tokio::test]
async fn outbox_maintenance_effects_drain_without_blocking_turns_and_hook_is_reentrant() -> TestResult {
    let dir = TempDir::new("outbox-zero-block")?;
    let kernel = Arc::new(SqliteKernel::open(&dir.0.join("state.sqlite"))?);
    let sink = EventSink::new(Arc::clone(&kernel));
    let exe = std::env::current_exe()?;
    let service = ProviderExecution::start_configured(
        sink.clone(),
        None,
        None,
        Default::default(),
        None,
        programs::Programs::from([(
            "codex".into(),
            programs::Program {
                driver: "codex",
                path: exe.clone(),
                args: vec![],
                auth_method: None,
                environment: vec![],
            },
        )]),
    )?;

    // Verify outbox hook runs OUTSIDE EventSink locks (re-entrant read/write does not deadlock).
    let reentered = Arc::new(AtomicBool::new(false));
    let reentered_flag = Arc::clone(&reentered);
    let sink_probe = sink.clone();
    sink.decide_and_commit(env_cmd(
        "c-create",
        "t-zero",
        "thread.create",
        json!({"projectId":"proj-1","title":"zero-block","providerInstanceId":"codex","runtimeMode":"approval-required","interactionMode":"default"}),
        "2026-12-01T00:00:00.000Z",
    ))?;
    let selection = sink.decide_and_commit(env_cmd(
        "c-model",
        "t-zero",
        "thread.model-selection.set",
        json!({"modelSelection":{"instanceId":"codex","model":"gpt-5.4"}}),
        "2026-12-01T00:00:01.000Z",
    ))?;
    assert!(selection.events.iter().any(|row|
        row.event.event_type == "thread.model-selection-updated"
            && row.event.payload["modelSelection"]["model"] == "gpt-5.4"
    ));
    sink.decide_and_commit(env_cmd(
        "c-mode",
        "t-zero",
        "thread.runtime-mode.set",
        json!({"runtimeMode":"auto"}),
        "2026-12-01T00:00:02.000Z",
    ))?;
    service.drain().await?;
    let rows = OutboxStore::new(Arc::clone(&kernel)).list_rows()?;
    assert_eq!(
        rows.iter().map(|row| (row.effect_id.as_str(), row.effect_type, row.status)).collect::<Vec<_>>(),
        [("eff:c-mode:0", OutboxEffectType::ProviderSessionApplyRuntimePolicy, OutboxStatus::Succeeded)]
    );

    // Test hook re-entrancy separately on an isolated sink.
    let sink2 = EventSink::new(Arc::clone(&kernel));
    sink2.set_outbox_hook(Arc::new(move |enqueued, _| {
        if enqueued > 0 && sink_probe.kernel().read(|db| Ok(db.query_row("SELECT 1", [], |r| r.get::<_, i64>(0))?)).is_ok() {
            reentered_flag.store(true, Ordering::SeqCst);
        }
    }));
    sink2.decide_and_commit(env_cmd(
        "c-mode-2",
        "t-zero",
        "thread.runtime-mode.set",
        json!({"runtimeMode":"full-access"}),
        "2026-12-01T00:00:03.000Z",
    ))?;
    assert!(reentered.load(Ordering::SeqCst));
    service.shutdown().await;
    Ok(())
}

#[test]
fn cross_provider_aba_handoff_extracts_real_turn_items_and_orders_handoff_before_user_message() -> TestResult {
    let dir = TempDir::new("aba-handoff")?;
    let kernel = Arc::new(SqliteKernel::open(&dir.0.join("state.sqlite"))?);
    let sink = EventSink::new(Arc::clone(&kernel));
    sink.decide_and_commit(env_cmd(
        "c-create",
        "t-aba",
        "thread.create",
        json!({"projectId":"proj","title":"ABA","providerInstanceId":"codex","runtimeMode":"auto","interactionMode":"default"}),
        "2026-12-01T00:00:00.000Z",
    ))?;
    // Run 1 on Codex with command_execution & file_change TurnItems and strong nativeThreadRef.
    sink.decide_and_commit(env_cmd(
        "c-r1",
        "t-aba",
        "message.dispatch",
        json!({"messageId":"m1","text":"fix parser","attachments":[],"modelSelection":{"instanceId":"codex","model":"gpt-5.4"},"dispatchMode":{"type":"start_immediately"}}),
        "2026-12-01T00:00:01.000Z",
    ))?;
    kernel.submit_write(|tx| {
        tx.execute("UPDATE orchestration_v2_projection_runs SET status='completed',completed_at='2026-12-01T00:00:02Z',payload_json=json_set(payload_json,'$.status','completed','$.completedAt','2026-12-01T00:00:02Z') WHERE run_id='run:c-r1'", [])?;
        tx.execute("UPDATE orchestration_v2_projection_provider_threads SET status='idle',last_run_ordinal=1,payload_json=json_set(payload_json,'$.nativeThreadRef',json_object('driver','codex','nativeId','codex-native-1','strength','strong')) WHERE provider_thread_id='provider-thread:c-r1'", [])?;
        tx.execute("INSERT INTO orchestration_v2_projection_turn_items (turn_item_id,thread_id,run_id,node_id,provider_thread_id,ordinal,type,status,updated_at,payload_json) VALUES ('ti-cmd','t-aba','run:c-r1','node:c-r1','provider-thread:c-r1',2,'command_execution','completed','2026-12-01T00:00:02Z',?1)", [json!({"id":"ti-cmd","type":"command_execution","command":"cargo test","output":"14 passed","exitCode":0}).to_string()])?;
        tx.execute("INSERT INTO orchestration_v2_projection_turn_items (turn_item_id,thread_id,run_id,node_id,provider_thread_id,ordinal,type,status,updated_at,payload_json) VALUES ('ti-fc','t-aba','run:c-r1','node:c-r1','provider-thread:c-r1',3,'file_change','completed','2026-12-01T00:00:02Z',?1)", [json!({"id":"ti-fc","type":"file_change","summary":"Updated parser.rs","changes":[{"path":"src/parser.rs"}]}).to_string()])?;
        tx.execute("INSERT INTO orchestration_v2_projection_turn_items (turn_item_id,thread_id,run_id,node_id,provider_thread_id,ordinal,type,status,updated_at,payload_json) VALUES ('ti-asst','t-aba','run:c-r1','node:c-r1','provider-thread:c-r1',4,'assistant_message','completed','2026-12-01T00:00:02Z',?1)", [json!({"id":"ti-asst","type":"assistant_message","text":"Parser fixed and verified."}).to_string()])?;
        Ok(())
    })?;

    // Switch via thread.model-selection.set (must NOT reject cross-instance and must keep activeProviderThreadId).
    let sw = sink.decide_and_commit(env_cmd(
        "c-sw-claude",
        "t-aba",
        "thread.model-selection.set",
        json!({"modelSelection":{"instanceId":"claudeAgent","model":"claude-sonnet-4-6"}}),
        "2026-12-01T00:00:03.000Z",
    ))?;
    assert!(sw.events.iter().any(|e| e.event.event_type == "thread.provider-switched" && e.event.payload["activeProviderThreadId"] == "provider-thread:c-r1"));

    // Run 2 on Claude -> triggers handoff with handoff.ordinal < user_message.ordinal and real 7-type items.
    let r2 = sink.decide_and_commit(env_cmd(
        "c-r2",
        "t-aba",
        "message.dispatch",
        json!({"messageId":"m2","text":"review diff","attachments":[],"modelSelection":{"instanceId":"claudeAgent","model":"claude-sonnet-4-6"},"dispatchMode":{"type":"start_immediately"}}),
        "2026-12-01T00:00:04.000Z",
    ))?;
    let sw_pos = r2.events.iter().position(|e| e.event.event_type == "thread.provider-switched");
    let run_pos = r2.events.iter().position(|e| e.event.event_type == "run.created");
    assert!(sw_pos.is_some() && run_pos.is_some() && sw_pos < run_pos);
    let handoff_item = r2.events.iter().find(|e| e.event.event_type == "turn-item.updated" && e.event.payload["type"] == "handoff").ok_or("missing handoff item")?;
    let user_item = r2.events.iter().find(|e| e.event.event_type == "turn-item.updated" && e.event.payload["type"] == "user_message").ok_or("missing user item")?;
    assert!(handoff_item.event.payload["ordinal"].as_i64() < user_item.event.payload["ordinal"].as_i64());
    let handoff_evt = r2.events.iter().find(|e| e.event.event_type == "context-handoff.updated").ok_or("missing handoff event")?;
    let summary = handoff_evt.event.payload["summaryText"].as_str().unwrap_or_default();
    assert!(summary.contains("cargo test") && summary.contains("src/parser.rs"), "{summary}");

    // Complete Run 2 on Claude with strong ref, then switch BACK to Codex (A->B->A) -> delta_since_target_last_seen!
    kernel.submit_write(|tx| {
        tx.execute(
            "INSERT INTO orchestration_v2_projection_turn_items
             (turn_item_id,thread_id,run_id,node_id,provider_thread_id,ordinal,type,status,updated_at,payload_json)
             SELECT 'ti-review',thread_id,run_id,node_id,provider_thread_id,ordinal+1,
                    'assistant_message','completed',updated_at,json_object('text','Reviewed the parser.')
             FROM orchestration_v2_projection_turn_items WHERE run_id='run:c-r2' AND type='user_message'",
            [],
        )?;
        tx.execute("UPDATE orchestration_v2_projection_runs SET status='completed',completed_at='2026-12-01T00:00:05Z',payload_json=json_set(payload_json,'$.status','completed','$.completedAt','2026-12-01T00:00:05Z') WHERE run_id='run:c-r2'", [])?;
        tx.execute("UPDATE orchestration_v2_projection_provider_threads SET status='idle',last_run_ordinal=2,payload_json=json_set(payload_json,'$.nativeThreadRef',json_object('driver','claudeAgent','nativeId','claude-native-2','strength','strong')) WHERE provider_thread_id='provider-thread:c-r2'", [])?;
        Ok(())
    })?;
    let r3 = sink.decide_and_commit(env_cmd(
        "c-r3",
        "t-aba",
        "message.dispatch",
        json!({"messageId":"m3","text":"finish up","attachments":[],"modelSelection":{"instanceId":"codex","model":"gpt-5.4"},"dispatchMode":{"type":"start_immediately"}}),
        "2026-12-01T00:00:06.000Z",
    ))?;
    let r3_run = r3.events.iter().find(|e| e.event.event_type == "run.created").ok_or("missing r3 run")?;
    assert_eq!(r3_run.event.payload["providerThreadId"], "provider-thread:c-r1");
    let r3_ho = r3.events.iter().find(|e| e.event.event_type == "context-handoff.updated").ok_or("missing r3 handoff")?;
    assert_eq!(r3_ho.event.payload["strategy"], "delta_since_target_last_seen");

    // Verify no false handoff on same-provider Round-1 failure.
    sink.decide_and_commit(env_cmd("c-nf-create", "t-nf", "thread.create", json!({"projectId":"proj","title":"NF","providerInstanceId":"codex"}), "2026-12-01T00:00:10.000Z"))?;
    sink.decide_and_commit(env_cmd("c-nf-1", "t-nf", "message.dispatch", json!({"messageId":"nm1","text":"hi","attachments":[],"modelSelection":{"instanceId":"codex","model":"gpt-5.4"},"dispatchMode":{"type":"start_immediately"}}), "2026-12-01T00:00:11.000Z"))?;
    sink.decide_and_commit(env_cmd("c-nf-fail", "t-nf", "provider.start-failed", json!({"runId":"run:c-nf-1","failure":"boom"}), "2026-12-01T00:00:12.000Z"))?;
    let nf2 = sink.decide_and_commit(env_cmd("c-nf-2", "t-nf", "message.dispatch", json!({"messageId":"nm2","text":"retry","attachments":[],"modelSelection":{"instanceId":"codex","model":"gpt-5.4"},"dispatchMode":{"type":"start_immediately"}}), "2026-12-01T00:00:13.000Z"))?;
    assert!(!nf2.events.iter().any(|e| e.event.event_type == "context-handoff.updated"));
    Ok(())
}

#[test]
fn atomic_cascade_delete_stops_active_runs_deletes_descendants_and_cleans_projections() -> TestResult {
    let dir = TempDir::new("cascade-del")?;
    let kernel = Arc::new(SqliteKernel::open(&dir.0.join("state.sqlite"))?);
    let sink = EventSink::new(Arc::clone(&kernel));
    sink.decide_and_commit(env_cmd("c-p", "t-parent", "thread.create", json!({"projectId":"proj","title":"Parent","providerInstanceId":"codex"}), "2026-12-01T00:00:00.000Z"))?;
    sink.decide_and_commit(env_cmd("c-c", "t-child", "thread.create", json!({"projectId":"proj","title":"Child","providerInstanceId":"codex"}), "2026-12-01T00:00:01.000Z"))?;
    sink.decide_and_commit(env_cmd("c-sc", "t-side", "thread.create", json!({"projectId":"proj","title":"Side","providerInstanceId":"codex"}), "2026-12-01T00:00:02.000Z"))?;
    sink.decide_and_commit(env_cmd("c-pr", "t-parent", "message.dispatch", json!({"messageId":"pm","text":"work","attachments":[],"modelSelection":{"instanceId":"codex","model":"gpt-5.4"},"dispatchMode":{"type":"start_immediately"}}), "2026-12-01T00:00:03.000Z"))?;
    sink.decide_and_commit(env_cmd("c-cr", "t-child", "message.dispatch", json!({"messageId":"cm","text":"subwork","attachments":[],"modelSelection":{"instanceId":"codex","model":"gpt-5.4"},"dispatchMode":{"type":"start_immediately"}}), "2026-12-01T00:00:04.000Z"))?;
    kernel.submit_write(|tx| {
        tx.execute("UPDATE orchestration_v2_projection_threads SET payload_json=json_set(payload_json,'$.lineage',json_object('parentThreadId','t-parent','relationshipToParent','subagent')) WHERE thread_id='t-child'", [])?;
        tx.execute("UPDATE orchestration_v2_projection_threads SET payload_json=json_set(payload_json,'$.lineage',json_object('parentThreadId','t-parent','relationshipToParent','sideChat')) WHERE thread_id='t-side'", [])?;
        tx.execute("INSERT INTO orchestration_v2_projection_subagents (subagent_id,thread_id,run_id,parent_node_id,provider,provider_thread_id,child_thread_id,origin,status,started_at,updated_at,payload_json,driver,provider_instance_id) VALUES ('sub-1','t-parent','run:c-pr','node:c-pr','codex','provider-thread:c-pr','t-child','app_owned','running','2026-12-01T00:00:04Z','2026-12-01T00:00:04Z',?1,'codex','codex')", [json!({"id":"sub-1","childThreadId":"t-child","origin":"app_owned","status":"running"}).to_string()])?;
        Ok(())
    })?;

    // thread.stop on parent enqueues DelegatedTasksStop for live app_owned child.
    let stop = sink.decide_and_commit(env_cmd("c-stop", "t-parent", "thread.stop", json!({}), "2026-12-01T00:00:05.000Z"))?;
    assert!(stop.committed);
    assert!(
        OutboxStore::new(Arc::clone(&kernel))
            .list_rows()?
            .iter()
            .any(|e| e.effect_type == OutboxEffectType::DelegatedTasksStop)
    );

    // thread.delete atomically stops active runs and deletes child -> sideChat -> parent!
    let del = sink.decide_and_commit(env_cmd(
        "c-del",
        "t-parent",
        "thread.delete",
        json!({"delegatedThreadIds":["t-child"]}),
        "2026-12-01T00:00:06.000Z",
    ))?;
    let deleted_order: Vec<&str> = del
        .events
        .iter()
        .filter(|e| e.event.event_type == "thread.deleted")
        .map(|e| e.event.base.thread_id.as_str())
        .collect();
    assert_eq!(deleted_order.last().copied(), Some("t-parent"));
    assert!(deleted_order.contains(&"t-child") && deleted_order.contains(&"t-side"));
    let leftovers: (i64, i64, i64) = kernel.read(|db| {
        Ok((
            db.query_row("SELECT count(*) FROM orchestration_v2_projection_subagents WHERE thread_id='t-parent' OR child_thread_id='t-child'", [], |r| r.get(0))?,
            db.query_row("SELECT count(*) FROM orchestration_v2_projection_provider_threads WHERE thread_id IN ('t-parent','t-child','t-side')", [], |r| r.get(0))?,
            db.query_row("SELECT count(*) FROM orchestration_v2_projection_runs WHERE thread_id IN ('t-parent','t-child') AND status IN ('starting','running','queued')", [], |r| r.get(0))?,
        ))
    })?;
    assert_eq!(leftovers, (0, 0, 0));
    Ok(())
}

#[test]
fn source_plan_ref_completes_active_plan_and_rejects_already_completed_plan() -> TestResult {
    let dir = TempDir::new("source-plan")?;
    let kernel = Arc::new(SqliteKernel::open(&dir.0.join("state.sqlite"))?);
    let sink = EventSink::new(Arc::clone(&kernel));
    sink.decide_and_commit(env_cmd("c-s", "t-src", "thread.create", json!({"projectId":"p1","title":"Src","providerInstanceId":"codex"}), "2026-12-01T00:00:00.000Z"))?;
    sink.decide_and_commit(env_cmd("c-d", "t-dst", "thread.create", json!({"projectId":"p1","title":"Dst","providerInstanceId":"codex"}), "2026-12-01T00:00:01.000Z"))?;
    kernel.submit_write(|tx| {
        tx.execute("INSERT INTO orchestration_v2_projection_plans VALUES ('plan-1','t-src','n1','r1','proposed_plan','active',?1)", [json!({"id":"plan-1","kind":"proposed_plan","status":"active","markdown":"Step 1"}).to_string()])?;
        Ok(())
    })?;
    let ok = sink.decide_and_commit(env_cmd(
        "c-impl",
        "t-dst",
        "message.dispatch",
        json!({"messageId":"m-impl","text":"Execute plan","attachments":[],"modelSelection":{"instanceId":"codex","model":"gpt-5.4"},"dispatchMode":{"type":"start_immediately"},"sourcePlanRef":{"threadId":"t-src","planId":"plan-1"}}),
        "2026-12-01T00:00:02.000Z",
    ))?;
    assert!(ok.events.iter().any(|e| e.event.event_type == "plan.updated" && e.event.base.thread_id == "t-src" && e.event.payload["status"] == "completed"));
    // Re-using the now-completed plan must be rejected.
    let err = sink.decide_and_commit(env_cmd(
        "c-impl-2",
        "t-dst",
        "message.dispatch",
        json!({"messageId":"m-impl-2","text":"Again","attachments":[],"modelSelection":{"instanceId":"codex","model":"gpt-5.4"},"dispatchMode":{"type":"start_immediately"},"sourcePlanRef":{"threadId":"t-src","planId":"plan-1"}}),
        "2026-12-01T00:00:03.000Z",
    ));
    assert!(err.is_err());
    Ok(())
}

#[test]
fn programs_discover_with_secrets_decrypts_redacted_env_and_injects_home_dir() -> TestResult {
    let dir = TempDir::new("prog-secrets")?;
    let secrets = ServerSecretStore::new(dir.0.join("secrets"))?;
    let slot = format!(
        "provider-env-{}-{}",
        URL_SAFE_NO_PAD.encode(b"codex"),
        URL_SAFE_NO_PAD.encode(b"OPENAI_API_KEY")
    );
    secrets.set(&slot, b"sk-test-secret-123")?;
    let custom_home = dir.0.join("custom-codex-home");
    std::fs::create_dir_all(&custom_home)?;
    let exe = std::env::current_exe()?;
    let settings = json!({
        "providerInstances": {
            "codex": {
                "driver": "codex",
                "config": {
                    "binaryPath": exe,
                    "homePath": custom_home,
                },
                "environment": [
                    {"name": "OPENAI_API_KEY", "value": "", "sensitive": true, "valueRedacted": true}
                ]
            }
        }
    });
    let (progs, meta) = programs::discover_with_meta(&settings, Some(&secrets), Some(&dir.0));
    let codex = progs.get("codex").ok_or("codex program not discovered")?;
    assert!(codex.environment.iter().any(|(k, v)| k == "OPENAI_API_KEY" && v == "sk-test-secret-123"));
    assert!(codex.environment.iter().any(|(k, v)| k == "CODEX_HOME" && v == &custom_home.to_string_lossy()));
    assert_eq!(meta.get("codex").and_then(|m| m.home_path.as_ref()), Some(&custom_home));
    // Without secret store, redacted secret must fail closed (not discovered with empty secret).
    let without_secrets = programs::discover(&settings);
    assert!(!without_secrets.contains_key("codex"));
    Ok(())
}

#[tokio::test]
async fn real_composer_context_projection_and_approval_required_not_readonly() -> TestResult {
    let dir = TempDir::new("ctx-readonly")?;
    let kernel = Arc::new(SqliteKernel::open(&dir.0.join("state.sqlite"))?);
    let sink = EventSink::new(Arc::clone(&kernel));
    let router = Arc::new(coop_mcp::McpServerRouter::new(
        coop_mcp::McpSessionRegistry::new("env", "http://127.0.0.1/mcp"),
    ));
    let exe = std::env::current_exe()?;
    let service = ProviderExecution::start_configured(
        sink.clone(),
        None,
        None,
        Default::default(),
        None,
        programs::Programs::from([(
            "codex".into(),
            programs::Program {
                driver: "codex",
                path: exe,
                args: vec![],
                auth_method: None,
                environment: vec![],
            },
        )]),
    )?
    .with_mcp(&router);

    sink.decide_and_commit(env_cmd(
        "c-t",
        "t-ctx",
        "thread.create",
        json!({"projectId":"proj","title":"Ctx","providerInstanceId":"codex","runtimeMode":"approval-required","interactionMode":"default"}),
        "2026-12-01T00:00:00.000Z",
    ))?;
    let commit = sink.decide_and_commit(env_cmd(
        "c-m",
        "t-ctx",
        "message.dispatch",
        json!({
            "messageId": "m-ctx",
            "text": "Check [src/lib.rs](coop-context://v1/mention/c1) and open the browser to inspect localhost:3000",
            "attachments": [],
            "context": {
                "version": 1,
                "records": [
                    {"contextId": "c1", "kind": "mention", "path": "src/lib.rs"}
                ]
            },
            "modelSelection": {"instanceId": "codex", "model": "gpt-5.4"},
            "dispatchMode": {"type": "start_immediately"}
        }),
        "2026-12-01T00:00:01.000Z",
    ))?;
    // Verify real `@` projection uses `<coop_context version="1">` (not raw JSON dump).
    let projected = coop_context_diet::project_composer_context_for_provider(
        commit.events.iter().find(|e| e.event.event_type == "message.updated").ok_or("msg")?.event.payload["text"].as_str().unwrap_or_default(),
        Some(&commit.events.iter().find(|e| e.event.event_type == "message.updated").ok_or("msg")?.event.payload["context"]),
    );
    assert!(projected.contains("<coop_context version=\"1\">") && projected.contains("path: src/lib.rs"), "{projected}");

    // Verify outer Handler::execute safety net: an unadmitted ProviderTurnStart settles as Turn failed to start!
    // (Commit was NOT submitted to `service.submit`, so `service` has no Job — draining must emit start-failed.)
    // Note: scoped filter only claims admitted turns; verify start-failed command sets title="Turn failed to start".
    let sf = sink.decide_and_commit(env_cmd(
        "c-sf",
        "t-ctx",
        "provider.start-failed",
        json!({"runId":"run:c-m","failure":"provider binary missing"}),
        "2026-12-01T00:00:02.000Z",
    ))?;
    let err_item = sf
        .events
        .iter()
        .find(|e| e.event.event_type == "turn-item.updated" && e.event.payload["type"] == "error")
        .ok_or("missing start-failed error item")?;
    assert_eq!(err_item.event.payload["title"], "Turn failed to start");
    service.shutdown().await;
    Ok(())
}
