//! Live projection regressions.
mod subscriptions;

use super::forward::project_live_event;
use crate::projection_sql_thread::{load_thread_projection, load_turn_item, project_projection_for_wire};
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_sqlite::SqliteKernel;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
static SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> TestResult<Self> {
        let dir = std::env::temp_dir().join(format!("coop-gw-heal-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}
impl Drop for TempDir { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); } }

fn make_ev(event_type: &str, payload: Value) -> OrchestrationDomainEvent {
    OrchestrationDomainEvent {
        base: EventBase {
            id: "ev-1".into(), thread_id: "thr-1".into(), run_id: Some("run-1".into()),
            node_id: None, driver: None, provider_instance_id: None,
            raw_event_id: None, occurred_at: "2026-12-01T00:00:00Z".into(),
        },
        event_type: event_type.into(), payload,
    }
}

#[test]
fn legacy_missing_checkpoint_has_the_same_contract_in_snapshot_and_replay() {
    let old = json!({
        "id": "checkpoint:scope:0", "scopeId": "scope", "ordinalWithinScope": 0,
        "status": "missing", "ref": null, "appRunOrdinal": 0
    });
    let mut projection = json!({"checkpoints": [old]});
    project_projection_for_wire(&mut projection);
    let replay = project_live_event(&make_ev("checkpoint.captured", old));
    let checkpoint = &projection["checkpoints"][0];
    assert_eq!(checkpoint, &replay.payload);
    assert_eq!(checkpoint["ref"], coop_vcs::checkpoint_ref_for_scope("scope", 0));
    assert_eq!(checkpoint["status"], "missing");
    assert_eq!(checkpoint.get("appRunOrdinal"), Some(&Value::Null));
    assert_eq!(checkpoint["files"], json!([]));
}

#[test]
fn dual_channel_outbound_self_healing_rescues_snapshot_and_live_streams() -> TestResult {
    let poisoned_tx = json!({
        "id": "tx-old", "type": "provider_handoff", "status": "consumed",
        "sourceThreadId": "thr-1", "targetThreadId": "thr-1", "targetRunId": "run-1",
        "sourceTokenUsage": null, "createdBy": null,
        "createdAt": "2026-12-01T00:00:00Z", "updatedAt": "2026-12-01T00:00:00Z", "consumedAt": "2026-12-01T00:00:00Z"
    });
    let poisoned_ho = json!({
        "id": "ho-old", "threadId": "thr-1", "targetRunId": "run-1",
        "fromProviderThreadIds": ["pt-1"], "toProviderThreadId": "pt-2",
        "strategy": "full_thread_summary", "status": "applied",
        "sourceRunRange": { "fromOrdinal": 0, "toOrdinal": 3 },
        "delivery": null, "history": null, "detailInTurnItem": false, "summaryText": "secret",
        "createdAt": "2026-12-01T00:00:00Z", "updatedAt": "2026-12-01T00:00:00Z"
    });
    let poisoned_item = json!({
        "id": "item-ho-old", "type": "handoff", "threadId": "thr-1", "runId": "run-1",
        "providerThreadId": "pt-2", "ordinal": 1, "status": "completed", "title": "Recovered",
        "handoffId": "ho-old", "fromModelSelections": null, "toModel": null, "summary": "Detail",
        "startedAt": "2026-12-01T00:00:00Z", "completedAt": "2026-12-01T00:00:00Z", "updatedAt": "2026-12-01T00:00:00Z"
    });

    // Channel 1: Live WS event projection.
    for ty in ["context-transfer.created", "context-transfer.updated"] {
        let live = project_live_event(&make_ev(ty, poisoned_tx.clone()));
        assert_eq!(live.payload["sourcePoint"], json!({ "threadId": "thr-1" }));
        assert_eq!(live.payload["basePoint"], Value::Null);
        assert_eq!(live.payload["createdBy"], "user");
        assert_eq!(live.payload["error"], Value::Null);
        assert!(live.payload.get("sourceTokenUsage").is_none());
    }
    let live_ho = project_live_event(&make_ev("context-handoff.updated", poisoned_ho.clone()));
    assert_eq!(live_ho.payload["status"], "ready");
    assert_eq!(live_ho.payload["coveredRunOrdinals"], json!({ "from": 1, "to": 3 }));
    assert!(live_ho.payload.get("delivery").is_none());
    let live_item = project_live_event(&make_ev("turn-item.updated", poisoned_item.clone()));
    assert_eq!(live_item.payload["contextHandoffId"], "ho-old");
    assert_eq!(live_item.payload["toProviderThreadId"], "pt-2");
    assert!(live_item.payload.get("summary").is_none());

    // Channel 2: Snapshot SQL hydration + on-demand load_turn_item without mutating SQLite.
    let dir = TempDir::new()?;
    let sqlite = SqliteKernel::open(&dir.0.join("state.sqlite"))?;
    sqlite.submit_write(move |tx| {
        tx.execute("INSERT INTO orchestration_v2_projection_threads(thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,updated_at,payload_json,provider_instance_id) VALUES('thr-1','p1','T','codex','full-access','default','2026-12-01T00:00:00Z','2026-12-01T00:00:00Z','{\"id\":\"thr-1\"}','codex')", [])?;
        tx.execute("INSERT INTO orchestration_v2_projection_context_transfers(context_transfer_id,source_thread_id,target_thread_id,target_run_id,type,status,updated_at,payload_json) VALUES('tx-old','thr-1','thr-1','run-1','provider_handoff','consumed','2026-12-01T00:00:00Z',?1)", [poisoned_tx.to_string()])?;
        tx.execute("INSERT INTO orchestration_v2_projection_context_handoffs(context_handoff_id,thread_id,target_run_id,to_provider_thread_id,strategy,status,updated_at,payload_json) VALUES('ho-old','thr-1','run-1','pt-2','full_thread_summary','applied','2026-12-01T00:00:00Z',?1)", [poisoned_ho.to_string()])?;
        tx.execute("INSERT INTO orchestration_v2_projection_turn_items(turn_item_id,thread_id,run_id,node_id,provider_thread_id,ordinal,type,status,updated_at,payload_json) VALUES('item-ho-old','thr-1','run-1','node-1','pt-2',1,'handoff','completed','2026-12-01T00:00:00Z',?1)", [poisoned_item.to_string()])?;
        Ok(())
    })?;
    let (_, mut proj) = load_thread_projection(&sqlite, "thr-1", 0)?;
    project_projection_for_wire(&mut proj);
    assert_eq!(proj["contextTransfers"][0]["createdBy"], "user");
    assert_eq!(proj["contextTransfers"][0]["sourcePoint"], json!({ "threadId": "thr-1" }));
    assert_eq!(proj["contextHandoffs"][0]["status"], "ready");
    assert_eq!(proj["contextHandoffs"][0]["coveredRunOrdinals"], json!({ "from": 1, "to": 3 }));
    assert_eq!(proj["turnItems"][0]["contextHandoffId"], "ho-old");
    assert_eq!(proj["visibleTurnItems"][0]["item"]["contextHandoffId"], "ho-old");
    let detail = load_turn_item(&sqlite, "thr-1", "item-ho-old")?;
    assert_eq!(detail["item"]["contextHandoffId"], "ho-old");
    assert_eq!(detail["item"]["summary"], "Detail");
    assert!(detail["item"].get("toModel").is_none());
    let raw_status: String = sqlite.read(|c| Ok(c.query_row("SELECT status FROM orchestration_v2_projection_context_handoffs WHERE context_handoff_id='ho-old'", [], |r| r.get(0))?))?;
    assert_eq!(raw_status, "applied");
    Ok(())
}

#[test]
fn scoped_search_precedes_limit_and_paging_preserves_rank() -> TestResult {
    use crate::projection_sql_history::{
        BoundedQuery, HistoryQuery, load_bounded_thread_snapshot, load_thread_history_page,
        search_threads,
    };
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let dir = TempDir::new()?;
    let db = SqliteKernel::open(&dir.0.join("search.sqlite"))?;
    db.submit_write(|tx| {
        tx.execute_batch(r#"
            INSERT INTO orchestration_v2_projection_threads
                (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,
                 created_at,updated_at,payload_json,provider_instance_id)
            VALUES ('t','p','target','codex','full-access','default','a','a','{"id":"t"}','codex'),
                   ('u','q','other','codex','full-access','default','b','b','{"id":"u"}','codex');
            INSERT INTO orchestration_v2_projection_messages
                (message_id,thread_id,role,streaming,created_at,updated_at,payload_json)
            VALUES ('m','t','assistant',0,'a','a','{"text":"Needle abc"}'),
                   ('draft','t','assistant',1,'z','z','{"text":"Needle abc"}');
            WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<160)
            INSERT INTO orchestration_v2_projection_messages
                (message_id,thread_id,role,streaming,created_at,updated_at,payload_json)
            SELECT 'other'||n,'u','assistant',0,'b','b','{"text":"Needle abc"}' FROM ids;
            WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<160)
            INSERT INTO orchestration_v2_projection_turn_items
                (turn_item_id,thread_id,ordinal,type,status,updated_at,payload_json)
            SELECT 'i'||n,'t',n*2,'reasoning','completed','a',
                   json_object('id','i'||n,'threadId','t','type','reasoning') FROM ids;
        "#)?;
        Ok(())
    })?;
    for query in ["needle", "ab"] {
        for scope in [json!({"projectIds":["p"]}), json!({"threadId":"t"}), json!({"threadIds":["t"]})] {
            let mut payload = scope;
            payload["query"] = json!(query);
            let result = search_threads(&db, 0, &payload)?;
            assert_eq!(result["matches"][0]["messageId"], "m");
            assert_eq!(result["matches"][0]["hits"], 1);
            assert_eq!(result["matches"].as_array().map(Vec::len), Some(1));
        }
    }
    let snap = load_bounded_thread_snapshot(&db, "t", 0, &BoundedQuery::default())?;
    let cursor = snap["historyCursor"].as_str().ok_or("missing history cursor")?;
    let mut forged: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(cursor)?)?;
    forged["p"] = json!(700);
    for value in [cursor.to_owned(), URL_SAFE_NO_PAD.encode(serde_json::to_vec(&forged)?)] {
        let page = load_thread_history_page(&db, "t", 0, &HistoryQuery {
            cursor: Some(value), ..Default::default()
        })?;
        assert_eq!(page["items"][0]["position"], 10);
        assert_eq!(page["items"][74]["sourceItemId"], "i85");
    }
    db.shutdown()?;
    Ok(())
}
