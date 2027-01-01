use super::*;
use crate::{EventSink, ProviderExecution};
use coop_contracts::OrchestrationCommand;
use coop_sqlite::SqliteKernel;
use std::sync::Arc;

struct Home(PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn rollback_commits_turns_after_native_boundary_and_clears_context()
-> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::temp_dir().join(format!("rollback-turns-{:032x}", rand::random::<u128>()));
    std::fs::create_dir(&path)?;
    let home = Home(path);
    let sink = EventSink::new(Arc::new(SqliteKernel::open(&home.0.join("state.sqlite"))?));
    sink.kernel().submit_write(|tx| {
        let thread = json!({"id":"t","modelSelection":{"instanceId":"work"},"activeProviderThreadId":"pt"});
        let provider = json!({"id":"pt","driver":"cursor","providerInstanceId":"work","status":"idle",
            "contextUsage":{"usedTokens":123},"lastRunOrdinal":2,"firstRunOrdinal":1});
        tx.execute("INSERT INTO orchestration_v2_projection_threads VALUES
            ('t','p','test','work','full-access','default','pt','now','now',NULL,NULL,?1,'work')",
            [thread.to_string()])?;
        tx.execute("INSERT INTO orchestration_v2_projection_provider_threads VALUES
            ('pt','t',NULL,'work','session','idle',1,2,'now',?1,'cursor','work')",
            [provider.to_string()])?;
        tx.execute_batch("INSERT INTO orchestration_v2_projection_checkpoint_scopes VALUES
            ('scope','t',NULL,'n1',NULL,'pt','thread',0,1,'now','{}');
            INSERT INTO orchestration_v2_projection_checkpoints VALUES
            ('keep','t','scope','r1','n1',NULL,1,1,'ready','now','{}');")?;
        for ordinal in [1,2] {
            tx.execute("INSERT INTO orchestration_v2_projection_nodes
                (thread_id,node_id,run_id,root_node_id,kind,status,payload_json)
                VALUES ('t','ask'||?1,'r'||?1,'n'||?1,'user_input_request','waiting',
                json_object('id','ask'||?1,'kind','user_input_request','runtimeRequestId','q'||?1))",[ordinal])?;
            tx.execute("INSERT INTO orchestration_v2_projection_runtime_requests VALUES
                ('q'||?1,'t','ask'||?1,NULL,'user_input','pending','now',NULL,
                 json_object('id','q'||?1,'nodeId','ask'||?1,'createdAt','now','kind','user_input',
                    'status','pending','responseCapability',json_object('type','message')))",[ordinal])?;
            let run = json!({"id":format!("r{ordinal}"),"threadId":"t","ordinal":ordinal,
                "providerThreadId":"pt","providerInstanceId":"work","status":"completed",
                "activeAttemptId":format!("a{ordinal}"),"rootNodeId":format!("n{ordinal}")});
            tx.execute("INSERT INTO orchestration_v2_projection_runs VALUES
                ('r'||?1,'t',?1,'work','pt','completed','now','now',?2,'work')",
                (ordinal,run.to_string()))?;
            tx.execute("INSERT INTO orchestration_v2_projection_run_attempts VALUES
                ('a'||?1,'t','r'||?1,1,'n'||?1,'work','pt','v'||(?1+4),'completed','{}','work')",
                [ordinal])?;
        }
        for (ordinal, owner, status) in [(5,1,"completed"),(6,2,"completed"),(7,2,"failed"),(8,2,"rolled_back")] {
            let turn = json!({"id":format!("v{ordinal}"),"ordinal":ordinal,"providerThreadId":"pt",
                "nodeId":format!("n{owner}"),"runAttemptId":format!("a{owner}"),"status":status,
                "tokenUsage":{"usedTokens":123}});
            tx.execute("INSERT INTO orchestration_v2_projection_provider_turns VALUES
                ('v'||?1,'t','pt','n'||?2,'a'||?2,?1,?3,'now','now',?4)",
                (ordinal,owner,status,turn.to_string()))?;
        }
        Ok(())
    })?;
    let service =
        ProviderExecution::start_with_claude(sink.clone(), None, None, Default::default())?;
    let request = CommandEnvelope {
        command_id: "rewind".into(),
        thread_id: "t".into(),
        occurred_at: "2026-12-01T00:00:00Z".into(),
        command: OrchestrationCommand {
            command_type: "checkpoint.rollback".into(),
            fields: serde_json::from_value(
                json!({"scopeId":"scope","checkpointId":"keep","restoreFiles":false}),
            )?,
        },
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    };
    let mut events = sink.subscribe_thread("t");
    let committed = sink.decide_and_commit(request.clone())?;
    service.submit_rollback(&committed)?;
    service.drain().await?;
    service.shutdown().await;
    let mut turns = Vec::new();
    let mut usage = None;
    while let Ok(row) = events.try_recv() {
        let payload = &row.event.payload;
        match row.event.event_type.as_str() {
            "provider-thread.updated" => usage = payload.get("contextUsage").cloned(),
            "provider-turn.updated" => {
                assert_eq!(row.event.base.run_id.as_deref(), Some("r2"));
                assert_eq!(payload["status"], "rolled_back");
                assert_eq!(payload["tokenUsage"]["usedTokens"], 123);
                turns.push(payload["id"].clone());
            }
            _ => {}
        }
    }
    assert_eq!(usage, Some(Value::Null));
    assert_eq!(turns, [json!("v6"), json!("v7")]);
    assert!(!sink.decide_and_commit(request)?.committed);
    sink.kernel().read(|db| {
        let status: String = db.query_row(
            "SELECT group_concat(status,',' ORDER BY ordinal)
             FROM orchestration_v2_projection_provider_turns WHERE thread_id='t'
               AND status=json_extract(payload_json,'$.status')", [], |row| row.get(0))?;
        assert_eq!(status,"completed,rolled_back,rolled_back,rolled_back");
        let log: i64 = db.query_row(
            "SELECT count(*) FROM orchestration_events WHERE stream_id='t' AND
             event_type='provider-turn.updated' AND json_extract(payload_json,'$.status')='rolled_back'",
             [], |row| row.get(0))?;
        assert_eq!(log,2);
        let questions: String = db.query_row(
            "SELECT group_concat(q.status||'/'||n.status,',' ORDER BY q.runtime_request_id)
             FROM orchestration_v2_projection_runtime_requests q
             JOIN orchestration_v2_projection_nodes n ON n.node_id=q.node_id
             WHERE q.resolved_at IS json_extract(q.payload_json,'$.resolvedAt')", [], |r| r.get(0))?;
        assert_eq!(questions, "pending/waiting,expired/cancelled");
        let meter: String = db.query_row(
            "SELECT json_type(payload_json,'$.contextUsage') FROM orchestration_v2_projection_provider_threads
             WHERE provider_thread_id='pt' AND last_run_ordinal=1", [], |row| row.get(0))?;
        assert_eq!(meter,"null");
        Ok(())
    })?;
    Ok(())
}
