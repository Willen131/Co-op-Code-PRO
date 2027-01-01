use super::*;

#[path = "options_tests.rs"]
mod options_tests;
#[path = "preset_tests.rs"]
mod preset_tests;

type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Result<Self, std::io::Error> {
        let dir = std::env::temp_dir()
            .join(format!("branch-{}", random_hex(12)));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
    fn open(&self) -> Result<ShellStore, SqliteError> {
        let db = SqliteKernel::open(&self.0.join("test.sqlite"))?;
        let store = ShellStore::new(Arc::new(db), self.0.clone());
        store.allow_unattached_runs();
        Ok(store)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn create(id: &str) -> Value {
    json!({"type":"thread.create","commandId":format!("create-{id}"),"projectId":"p","threadId":id,"title":"Source"})
}

#[test]
fn deleting_selected_delegates_rejects_unrelated_threads_atomically() -> TestResult {
    let fixture=Fixture::new()?;
    let store=fixture.open()?;
    for id in ["parent","child","unrelated"] {store.dispatch_command(&create(id))?;}
    store.sqlite.submit_write(|tx|{
        tx.execute_batch("UPDATE orchestration_v2_projection_threads SET payload_json=json_set(payload_json,'$.lineage.parentThreadId','parent','$.lineage.relationshipToParent','subagent') WHERE thread_id='child';
            INSERT INTO orchestration_v2_projection_subagents(subagent_id,thread_id,run_id,parent_node_id,child_thread_id,provider,origin,status,updated_at,payload_json) VALUES('task','parent','r','n','child','codex','app_owned','completed','now','{}');")?;
        Ok(())
    })?;
    let mut delete=json!({"type":"thread.delete","threadId":"parent","commandId":"delete-family","delegatedThreadIds":["child","unrelated"]});
    assert!(store.dispatch_command(&delete).is_err());
    let live=||store.sqlite.read(|db|Ok(db.query_row("SELECT count(*) FROM orchestration_v2_projection_threads",[],|r|r.get::<_,i64>(0))?));
    assert_eq!(live()?,3);
    delete["delegatedThreadIds"]=json!(["child"]);
    let receipt=store.dispatch_command(&delete)?;
    assert_eq!(store.dispatch_command(&delete)?,receipt);
    assert_eq!(live()?,1);
    assert_eq!(store.thread_projection("unrelated")?["thread"]["id"],"unrelated");
    Ok(())
}

#[tokio::test]
async fn title_generation_writes_configured_generator_response() -> TestResult {
    use axum::{Json,Router,routing::post};
    let fixture=Fixture::new()?;
    let store=Arc::new(fixture.open()?);
    let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url=format!("http://{}",listener.local_addr()?);
    let app=Router::new().route("/chat/completions",post(|Json(input):Json<Value>|async move {
        assert_eq!(input["model"],"writer");
        assert!(input["messages"][0]["content"].as_str().is_some_and(|s|s.contains("repair queue")));
        Json(json!({"choices":[{"message":{"content":"Repair queue"}}]}))
    }));
    let server=tokio::spawn(async move{axum::serve(listener,app).await});
    let mut request=create("a");
    request["initialMessage"]=json!({"messageId":"m","text":"repair queue","attachments":[]});
    store.dispatch_command(&request)?;
    let request=json!({"type":"thread.metadata.update","threadId":"a","commandId":"generate","regenerateTitle":true});
    let (receipt, committed) = store.dispatch_with_receipt(&request)?;
    assert!(committed);
    assert_eq!(store.dispatch_with_receipt(&request)?, (receipt, false));
    let mut events=store.subscribe();
    store.regenerate_title(&request,json!({"textGenerationModelSelection":{"instanceId":"local","model":"writer"},"textGenerators":{"local":{"kind":"openaiCompatible","baseUrl":url}}}));
    events.recv().await?;
    server.abort();
    let projection=store.thread_projection("a")?;
    assert_eq!(projection["thread"]["title"],"Repair queue");
    assert_eq!(projection["thread"]["lastTitleRegeneration"]["status"],"renamed");
    Ok(())
}

#[test]
fn manual_continuation_requires_the_latest_interrupted_run() -> TestResult {
    let fixture = Fixture::new()?;
    let store = fixture.open()?;
    store.dispatch_command(&create("resume"))?;
    let mut request = json!({"type":"message.dispatch","commandId":"resume-source","threadId":"resume",
        "messageId":"source","text":"start","attachments":[],"dispatchMode":{"type":"start_immediately"}});
    store.dispatch_command(&request)?;
    store.force_stop(&json!({"threadId":"resume"}))?;
    request["commandId"] = json!("resume-next");
    request["messageId"] = json!("next");
    request["manualContinuationOfRunId"] = json!("run:foreign");
    assert!(store.dispatch_command(&request).is_err());
    request["manualContinuationOfRunId"] = json!("run:resume-source");
    request["dispatchMode"]["type"] = json!("queue_after_active");
    assert!(store.dispatch_command(&request).is_err());
    request["dispatchMode"]["type"] = json!("start_immediately");
    store.dispatch_command(&request)?;
    store.force_stop(&json!({"threadId":"resume"}))?;
    request["commandId"] = json!("resume-stale");
    request["messageId"] = json!("stale");
    assert!(store.dispatch_command(&request).is_err());
    Ok(())
}

#[test]
fn metadata_continuation_is_atomic_and_respects_active_work() -> TestResult {
    let fixture = Fixture::new()?;
    let store = fixture.open()?;
    store.dispatch_command(&create("a"))?;
    let link = json!({"projectId":"p","repository":"org/repo","number":42,"url":"https://example.com/org/repo/pull/42"});
    let mut update = json!({"type":"thread.metadata.update","threadId":"a","commandId":"first","linkedPullRequest":link,
        "continuation":{"messageId":"next","text":"continue in this folder"}});
    let receipt = store.dispatch_command(&update)?;
    assert_eq!(store.dispatch_command(&update)?, receipt);
    update["commandId"] = json!("second");
    update["linkedPullRequest"] = Value::Null;
    assert!(store.dispatch_command(&update).is_err());
    let p = store.thread_projection("a")?;
    assert_eq!(p["thread"]["linkedPullRequest"], link);
    assert_eq!(p["runs"][0]["status"], "starting");
    update["continuation"]["messageId"] = json!("later");
    store.dispatch_command(&update)?;
    let p = store.thread_projection("a")?;
    assert!(p["thread"]["linkedPullRequest"].is_null());
    assert_eq!(p["runs"][1]["status"], "queued");
    assert_eq!(p["messages"][1]["createdBy"], "agent");
    store.sqlite.submit_write(|tx| {
        tx.execute("UPDATE orchestration_v2_projection_runs SET status='completed',payload_json=json_set(payload_json,'$.status','completed'),completed_at='2026-12-01T00:00:00Z' WHERE run_id='run:first'",[])?;
        tx.execute("UPDATE orchestration_command_receipts SET command_type='message.dispatch' WHERE command_id='second'",[])?;
        Ok(())
    })?;
    store.start_after_completion("a", "run:first");
    assert_eq!(store.thread_projection("a")?["runs"][1]["status"], "queued");
    store.sqlite.submit_write(|tx| {
        tx.execute("UPDATE orchestration_command_receipts SET command_type='thread.metadata.update' WHERE command_id='second'",[])?;
        Ok(())
    })?;
    store.start_after_completion("a", "run:first");
    assert_eq!(store.thread_projection("a")?["runs"][1]["status"], "starting");
    Ok(())
}

#[test]
fn recovery_requires_a_current_limit_failure() -> TestResult {
    let fixture = Fixture::new()?;
    let store = fixture.open()?;
    store.dispatch_command(&create("a"))?;
    store.dispatch_command(&json!({"type":"thread.metadata.update","threadId":"a","commandId":"first",
        "continuation":{"messageId":"next","text":"continue in this folder"}}))?;
    assert!(store.dispatch_command(&json!({"type":"thread.metadata.update","commandId":"stale-limit","threadId":"a",
        "limitRecovery":{"runId":"run:first","resetAt":"2030-01-01T00:00:00Z","snooze":true}})).is_err());
    store.sqlite.submit_write(|tx| {
        tx.execute("UPDATE orchestration_v2_projection_runs SET status='failed',completed_at='2026-12-01T00:00:00Z' WHERE run_id='run:first'",[])?;
        tx.execute("UPDATE orchestration_v2_projection_turn_items SET type='error',payload_json=json_set(payload_json,'$.failure',json_object('class','usage_limit','resetAt','2030-01-01T00:00:00Z')) WHERE run_id='run:first'",[])?;
        Ok(())
    })?;
    let mut recovery = json!({"type":"thread.metadata.update","commandId":"limit","threadId":"a",
        "limitRecovery":{"runId":"run:first","resetAt":"2030-01-01T00:00:00Z","snooze":true}});
    store.dispatch_command(&recovery)?;
    let p = store.thread_projection("a")?;
    assert_eq!(p["thread"]["snoozedUntil"], "2030-01-01T00:00:00Z");
    assert_eq!(p["thread"]["limitRecovery"]["autoResume"], false);
    recovery["commandId"] = json!("clear-limit");
    recovery["limitRecovery"] = Value::Null;
    store.dispatch_command(&recovery)?;
    assert!(store.thread_projection("a")?["thread"]["snoozedUntil"].is_null());
    Ok(())
}

#[test]
fn provider_handoff_preserves_prior_text_and_changes_thread() -> TestResult {
    for explicit in [false, true] {
        let fixture = Fixture::new()?;
        let store = fixture.open()?;
        store.dispatch_command(&create("a"))?;
        let send = |id: &str, instance: &str| json!({"type":"message.dispatch","commandId":id,"threadId":"a",
            "modelSelection":{"instanceId":instance,"model":"test"},"messageId":id,"text":id,"attachments":[],"dispatchMode":{"type":"start_immediately"}});
        store.dispatch_command(&send("history", "codex"))?;
        assert!(store.dispatch_command(&json!({"type":"thread.metadata.update","threadId":"a","commandId":"stale-title","expectedEmpty":true,"title":"Stale"})).is_err());
        store.sqlite.submit_write(|tx| {
            let inserted = tx.execute(
                "INSERT INTO orchestration_v2_projection_turn_items
                 (turn_item_id,thread_id,run_id,node_id,provider_thread_id,ordinal,type,status,updated_at,payload_json)
                 SELECT 'partial',thread_id,run_id,node_id,provider_thread_id,ordinal+1,
                        'assistant_message','completed',updated_at,json_object(
                           'id','partial','type','assistant_message','messageId','reply',
                           'threadId',thread_id,'runId',run_id,'nodeId',node_id,
                           'providerThreadId',provider_thread_id,'ordinal',ordinal+1,
                           'status','completed','text','Partial answer','updatedAt',updated_at)
                 FROM orchestration_v2_projection_turn_items WHERE run_id='run:history' AND type='user_message'",
                [],
            )?;
            assert_eq!(inserted, 1);
            Ok(())
        })?;
        store.force_stop(&json!({"threadId":"a"}))?;
        if explicit {
            store.dispatch_command(&json!({"type":"provider.switch","commandId":"switch","threadId":"a",
                "modelSelection":{"instanceId":"claudeAgent","model":"test"}}))?;
        }
        store.dispatch_command(&send("next", "claudeAgent"))?;
        let p = store.thread_projection("a")?;
        let h = &p["contextHandoffs"][0];
        assert_eq!(p["thread"]["providerInstanceId"], "claudeAgent");
        assert!(h["summaryText"].as_str().is_some_and(|s| s.contains("history")));
        assert!(h["summaryText"].as_str().is_some_and(|s| s.contains("Partial answer")));
        assert_eq!(p["runs"][1]["contextHandoffId"], h["id"]);
        assert_ne!(p["runs"][0]["providerThreadId"], p["runs"][1]["providerThreadId"]);
        assert!(p["turnItems"].as_array().is_some_and(|items| items.iter().any(|i|i["type"]=="handoff" && i["contextHandoffId"]==h["id"])));
    }
    Ok(())
}

#[test]
fn provider_switch_after_stop_without_output_does_not_claim_a_source() -> TestResult {
    let fixture = Fixture::new()?;
    let store = fixture.open()?;
    store.dispatch_command(&create("a"))?;
    for (id, instance) in [("aborted", "codex"), ("new", "claudeAgent")] {
        store.dispatch_command(&json!({
            "type":"message.dispatch","commandId":id,"threadId":"a",
            "modelSelection":{"instanceId":instance,"model":"test"},"messageId":id,
            "text":id,"attachments":[],"dispatchMode":{"type":"start_immediately"}
        }))?;
        if id == "aborted" {
            store.force_stop(&json!({"threadId":"a"}))?;
        }
    }
    let p = store.thread_projection("a")?;
    assert_eq!(p["runs"][1]["providerInstanceId"], "claudeAgent");
    assert!(p["runs"][1]["contextHandoffId"].is_null());
    assert_eq!(p["contextHandoffs"], json!([]));
    assert!(p["turnItems"].as_array().is_some_and(|items|
        items.len() >= 2 && !items.iter().any(|item| item["type"] == "handoff")));
    Ok(())
}

#[test]
fn created_record_validates_relationship_and_busy_provider_switch_is_atomic() -> TestResult {
    let fixture = Fixture::new()?;
    let store = fixture.open()?;
    store.dispatch_command(&create("a"))?;
    store.dispatch_command(&create("b"))?;
    store.dispatch_command(&json!({"type":"thread.metadata.update","threadId":"b","commandId":"empty-title","expectedEmpty":true,"title":"Empty"}))?;
    store.dispatch_command(&json!({"type":"message.dispatch","commandId":"send","threadId":"a",
        "messageId":"one","text":"hello","attachments":[],"dispatchMode":{"type":"start_immediately"}}))?;
    let mut record = json!({"type":"thread.created.record","commandId":"record","parentThreadId":"a",
        "parentRunId":"run:send","parentNodeId":"node:send","targetThreadId":"b","targetRunId":"run:send"});
    let switch = json!({"type":"provider.switch","commandId":"switch","threadId":"a",
        "modelSelection":{"instanceId":"claudeAgent","model":"next"}});
    let sequence = store.current_sequence();
    assert!(store.dispatch_command(&switch).is_err());
    assert!(store.dispatch_command(&record).is_err());
    record["targetRunId"] = Value::Null;
    record["parentNodeId"] = json!("wrong");
    assert!(store.dispatch_command(&record).is_err());
    assert_eq!(store.current_sequence(), sequence);
    record["parentNodeId"] = json!("node:send");
    let receipt = store.dispatch_command(&record)?;
    assert_eq!(store.dispatch_command(&record)?, receipt);
    let projection = store.thread_projection("a")?;
    let items = projection["turnItems"]
        .as_array()
        .ok_or("missing turn items")?;
    assert_eq!(items.len(), 2);
    assert_eq!(items[1]["type"], "thread_created");
    assert_eq!(items[1]["targetThreadId"], "b");
    assert_ne!(items[1]["ordinal"], items[0]["ordinal"]);
    Ok(())
}

#[test]
fn checkpoint_fork_carries_source_refs_without_guest_or_watch_authority() -> TestResult {
    let fixture = Fixture::new()?;
    let store = fixture.open()?;
    store.dispatch_command(&create("a"))?;
    store.sqlite.submit_write(|tx| {
        tx.execute_batch("UPDATE orchestration_v2_projection_threads SET payload_json=json_set(payload_json,
            '$.guestShare',json_object('id','private'),'$.pullRequests',json_array(json_object('number',1,'watch',json_object('enabled',1)))) WHERE thread_id='a';
            INSERT INTO orchestration_v2_projection_runs(run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
                VALUES ('r','a',1,'codex','completed','2026-01-01T00:00:00Z',json_object('id','r','checkpointId','cp','providerThreadId','pt','activeAttemptId','att'));
            INSERT INTO orchestration_v2_projection_checkpoints(checkpoint_id,thread_id,scope_id,run_id,node_id,ordinal_within_scope,status,captured_at,payload_json)
                VALUES ('cp','a','scope','r','node',1,'completed','2026-01-01T00:00:00Z','{}');
            INSERT INTO orchestration_v2_projection_provider_threads(provider_thread_id,thread_id,provider,status,updated_at,payload_json)
                VALUES ('pt','a','codex','ready','2026-01-01T00:00:00Z',json_object('nativeThreadRef',json_object('strength','strong','id','native')));
            INSERT INTO orchestration_v2_projection_provider_turns(provider_turn_id,thread_id,provider_thread_id,node_id,run_attempt_id,ordinal,status,payload_json)
                VALUES ('turn','a','pt','node','att',1,'completed',json_object('nativeTurnRef',json_object('id','native-turn'),'tokenUsage',json_object('totalTokens',42)));")?;
        Ok(())
    })?;
    let fork = json!({"type":"thread.fork","commandId":"fork","sourceThreadId":"a","targetThreadId":"b",
        "sourcePoint":{"type":"checkpoint","checkpointId":"cp"},"createdBy":"user","creationSource":"web"});
    store.dispatch_command(&fork)?;
    let b = store.thread_projection("b")?;
    let point = &b["contextTransfers"][0]["sourcePoint"];
    assert_eq!(point["runId"], "r");
    assert_eq!(point["checkpointId"], "cp");
    assert_eq!(point["providerThreadRef"]["id"], "native");
    assert_eq!(point["providerTurnRef"]["id"], "native-turn");
    assert_eq!(
        b["contextTransfers"][0]["sourceTokenUsage"]["totalTokens"],
        42
    );
    assert!(b["thread"]["guestShare"].is_null());
    assert_eq!(b["thread"]["pullRequests"][0]["number"], 1);
    assert!(b["thread"]["pullRequests"][0].get("watch").is_none());
    store.sqlite.submit_write(|tx|{
        tx.execute_batch("INSERT INTO orchestration_v2_projection_messages(message_id,thread_id,run_id,role,streaming,created_at,updated_at,payload_json)
            VALUES ('source','a','r','assistant',0,'2026-01-01T00:00:00Z','2026-01-01T00:00:00Z',
              json_object('id','source','threadId','a','runId','r','role','assistant','text','historical reply')),
            ('foreign','other','r','user',0,'2026-01-01T00:00:00Z','2026-01-01T00:00:00Z',
              json_object('id','foreign','threadId','other','runId','r','role','user','text','foreign text'));")?;
        Ok(())
    })?;
    let send = json!({"type":"message.dispatch","commandId":"first","threadId":"b","messageId":"local",
        "text":"continue","attachments":[],"dispatchMode":{"type":"start_immediately"}});
    let receipt = store.dispatch_command(&send)?;
    assert_eq!(store.dispatch_command(&send)?, receipt);
    let b = store.thread_projection("b")?;
    assert_eq!(b["contextTransfers"][0]["status"], "consumed");
    assert_eq!(
        b["contextTransfers"][0]["resolution"]["strategy"],
        "portable_context"
    );
    let handoffs = b["contextHandoffs"].as_array().ok_or("missing handoffs")?;
    assert_eq!(handoffs.len(), 1);
    let text = handoffs[0]["summaryText"]
        .as_str()
        .ok_or("missing context")?;
    assert!(text.contains("historical reply"));
    assert!(!text.contains("foreign text"));
    assert_eq!(b["messages"][0]["text"], "continue");
    Ok(())
}

#[test]
fn fork_preserves_lineage_and_merge_back_supersedes_only_its_own_transfer() -> TestResult {
    let fixture = Fixture::new()?;
    let store = fixture.open()?;
    store.dispatch_command(&create("a"))?;
    let mut fork = json!({"type":"thread.fork","commandId":"fork","sourceThreadId":"a","targetThreadId":"b","sourcePoint":{"type":"latest_stable"},"createdBy":"user","creationSource":"web"});
    assert!(store.dispatch_command(&fork).is_err());
    fork["sideChat"] = json!(true);
    store.sqlite.submit_write(|tx|{
        tx.execute_batch("CREATE TRIGGER reject_transfer BEFORE INSERT ON orchestration_v2_projection_context_transfers BEGIN SELECT RAISE(ABORT,'synthetic failure'); END;")?;
        Ok(())
    })?;
    let sequence = store.current_sequence();
    assert!(store.dispatch_command(&fork).is_err());
    assert_eq!(sequence, store.current_sequence());
    assert!(store.thread_projection("b").is_err());
    store.sqlite.submit_write(|tx| {
        tx.execute_batch("DROP TRIGGER reject_transfer")?;
        Ok(())
    })?;
    let receipt = store.dispatch_command(&fork)?;
    assert_eq!(store.dispatch_command(&fork)?, receipt);
    let b = store.thread_projection("b")?;
    assert_eq!(b["thread"]["lineage"]["parentThreadId"], "a");
    assert_eq!(b["thread"]["title"], "Source fork");
    assert_eq!(
        b["contextTransfers"][0]["sourcePoint"],
        json!({"threadId":"a"})
    );
    fork["commandId"] = json!("nested");
    fork["sourceThreadId"] = json!("b");
    fork["targetThreadId"] = json!("c");
    assert!(store.dispatch_command(&fork).is_err());
    let mut merge = json!({"type":"thread.merge_back","commandId":"merge","sourceThreadId":"b","targetThreadId":"a","sourcePoint":{"type":"run","runId":"r"},"createdBy":"user","creationSource":"web"});
    assert!(store.dispatch_command(&merge).is_err());
    store.sqlite.submit_write(|tx|{
        tx.execute("INSERT INTO orchestration_v2_projection_runs(run_id,thread_id,ordinal,provider,status,requested_at,payload_json) VALUES('r','b',1,'codex','completed','2026-01-01T00:00:00Z',?1)",[json!({"id":"r","threadId":"b","providerInstanceId":"codex","status":"completed","ordinal":1}).to_string()])?;
        Ok(())
    })?;
    store.dispatch_command(&merge)?;
    merge["commandId"] = json!("merge2");
    store.dispatch_command(&merge)?;
    fork["commandId"] = json!("fork2");
    fork["sourceThreadId"] = json!("a");
    store.dispatch_command(&fork)?;
    store.sqlite.submit_write(|tx| {
        tx.execute("INSERT INTO orchestration_v2_projection_runs(run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
            VALUES('r2','c',1,'codex','completed','2026-01-01T00:00:00Z',?1)",
            [json!({"id":"r2","threadId":"c","providerInstanceId":"codex","status":"completed","ordinal":1}).to_string()])?;
        Ok(())
    })?;
    merge["commandId"] = json!("other");
    merge["sourceThreadId"] = json!("c");
    merge["sourcePoint"]["runId"] = json!("r2");
    assert!(store.dispatch_command(&merge).is_err());
    drop(store);
    let reopened = fixture.open()?;
    let a = reopened.thread_projection("a")?;
    let transfers = a["contextTransfers"].as_array().ok_or("no transfers")?;
    assert_eq!(
        transfers
            .iter()
            .filter(|t| t["type"] == "merge_back" && t["status"] == "superseded")
            .count(),
        1
    );
    assert_eq!(
        transfers
            .iter()
            .filter(|t| t["type"] == "merge_back"
                && t["status"] == "pending"
                && t["basePoint"]["threadId"] == "a")
            .count(),
        1
    );
    let send = json!({"type":"message.dispatch","commandId":"merge-dispatch","threadId":"a","messageId":"merged",
        "text":"report","attachments":[],"dispatchMode":{"type":"start_immediately"}});
    reopened.dispatch_command(&send)?;
    let a = reopened.thread_projection("a")?;
    assert_eq!(a["contextHandoffs"][0]["strategy"], "fork_delta_summary");
    assert_eq!(
        a["contextHandoffs"][0]["id"],
        a["runs"][0]["contextHandoffId"]
    );
    assert!(
        a["contextTransfers"]
            .as_array()
            .ok_or("missing merge")?
            .iter()
            .any(|t| t["type"] == "merge_back"
                && t["status"] == "consumed"
                && t["targetRunId"] == a["runs"][0]["id"])
    );
    Ok(())
}

#[test]
fn title_completion_checks_request_and_provider_detach_checks_owner() -> TestResult {
    let fixture = Fixture::new()?;
    let store = fixture.open()?;
    store.dispatch_command(&create("a"))?;
    store.dispatch_command(&create("b"))?;
    store.dispatch_command(&json!({"type":"thread.metadata.update","threadId":"a","commandId":"latest","regenerateTitle":true}))?;
    store.sqlite.submit_write(|tx|{
        tx.execute_batch("INSERT INTO orchestration_v2_projection_provider_sessions(provider_session_id,thread_id,provider,status,updated_at,payload_json) VALUES('s','a','codex','running','2026-01-01T00:00:00Z',json_object('id','s','threadId','a','providerInstanceId','codex','driver','codex','status','running'));")?;
        Ok(())
    })?;
    let mut title = json!({"type":"thread.title.regeneration.complete","threadId":"a","commandId":"late","requestId":"old","title":"Late"});
    store.dispatch_command(&title)?;
    assert_eq!(store.thread_projection("a")?["thread"]["title"], "Source");
    title["commandId"] = json!("done");
    title["requestId"] = json!("latest");
    title["outcome"] = json!({"status":"renamed"});
    store.dispatch_command(&title)?;
    let mut detach = json!({"type":"provider-session.detach","threadId":"b","commandId":"detach","providerSessionId":"s"});
    assert!(store.dispatch_command(&detach).is_err());
    detach["threadId"] = json!("a");
    store.dispatch_command(&detach)?;
    store.dispatch_command(&json!({"type":"provider.switch","commandId":"switch","threadId":"a","modelSelection":{"instanceId":"codex","model":"next"}}))?;
    drop(store);
    let a = fixture.open()?.thread_projection("a")?;
    assert_eq!(a["thread"]["title"], "Late");
    assert_eq!(a["thread"]["titleRegeneration"], Value::Null);
    assert_eq!(a["thread"]["lastTitleRegeneration"]["requestId"], "latest");
    assert_eq!(a["providerSessions"], json!([]));
    assert_eq!(a["thread"]["modelSelection"]["model"], "next");
    Ok(())
}

#[test]
fn cross_instance_switch_preserves_shared_sessions_and_replays_one_detach() -> TestResult {
    let fixture = Fixture::new()?;
    let store = fixture.open()?;
    store.dispatch_command(&create("a"))?;
    store.dispatch_command(&create("b"))?;
    store.sqlite.submit_write(|tx|{
        tx.execute_batch("INSERT INTO orchestration_v2_projection_provider_sessions(provider_session_id,thread_id,provider,status,updated_at,payload_json)
            VALUES('shared','a','codex','running','2026-01-01T00:00:00Z',json_object('id','shared','driver','codex','providerInstanceId','codex','status','running'));
            INSERT INTO orchestration_v2_projection_provider_session_bindings VALUES ('shared','a'),('shared','b');")?;
        Ok(())
    })?;
    let mut switch = json!({"type":"provider.switch","commandId":"cross","threadId":"a","modelSelection":{"instanceId":"absent","model":"next"}});
    assert!(store.dispatch_command(&switch).is_err());
    switch["modelSelection"]["instanceId"] = json!("claudeAgent");
    let receipt = store.dispatch_command(&switch)?;
    assert_eq!(store.dispatch_command(&switch)?, receipt);
    drop(store);
    let reopened = fixture.open()?;
    let a = reopened.thread_projection("a")?;
    assert_eq!(a["thread"]["providerInstanceId"], "claudeAgent");
    assert_eq!(a["providerSessions"], json!([]));
    assert_eq!(
        reopened.thread_projection("b")?["providerSessions"][0]["id"],
        "shared"
    );
    let count=reopened.sqlite.read(|db|Ok(db.query_row(
        "SELECT COUNT(*) FROM orchestration_v2_effect_outbox WHERE command_id='cross' AND thread_id='a'
        AND effect_type='provider-session.detach' AND json_extract(payload_json,'$.providerSessionId')='shared'",
        [],|r|r.get::<_,i64>(0))?))?;
    assert_eq!(count, 1);
    Ok(())
}
