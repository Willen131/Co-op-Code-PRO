use super::*;
use crate::provider_execution::tests::{Fixture, TestResult};

mod ownership;
mod timing;

#[test]
fn launch_keeps_native_configuration_and_both_protocols_keep_the_first_line() -> TestResult {
    let spec = launch()?;
    assert!(!spec.env.contains_key(rpc::OPENCODE_CONFIG_CONTENT_ENV));
    let config = std::collections::BTreeMap::from([
        (rpc::OPENCODE_CONFIG_CONTENT_ENV.to_owned(), r#"{"theme":"local"}"#.to_owned()),
    ]);
    let explicit = rpc::build_opencode_v1_launch("opencode", None, 0, None, &config);
    assert_eq!(explicit.env, config);
    let mut prompt = "/custom user input".to_owned();
    crate::provider_execution::plan_context::append_section(&mut prompt, "instructions");
    let v1 = rpc::build_opencode_v1_prompt_async_body(None, &prompt, &[], None, None, None);
    let v2 = rpc::build_v2_prompt_body("id", &prompt, &[], false);
    for text in [&v1["parts"][0]["text"], &v2["text"]] {
        let actual = text.as_str().ok_or("missing user text")?;
        assert_eq!(actual.lines().next(), Some("/custom user input"));
        assert_eq!(actual, prompt);
    }
    Ok(())
}

struct TestSession {
    ctx: EffectExecutionContext,
    job: std::sync::Arc<Job>,
    service: crate::ProviderExecution,
    _dir: Fixture,
}

fn session(thread: &str) -> TestResult<TestSession> {
    use crate::provider_execution::tests::{dispatch, review_fixture};
    use coop_orchestrator::ClaimPlanOptions;

    let (dir, sink) = review_fixture()?;
    let prog = crate::provider_execution::programs::Program {
        driver: "opencode",
        path: std::path::PathBuf::new(),
        args: vec![],
        auth_method: None,
        environment: vec![],
    };
    let service = crate::ProviderExecution::configured(
        sink.clone(),
        None,
        None,
        Default::default(),
        None,
        crate::provider_execution::programs::Programs::from([("opencode".into(), prog)]),
    )?;
    let mut commit = dispatch(&sink, thread, "opencode")?;
    for row in &mut commit.events {
        if row.event.event_type == "run.created" {
            row.event.payload["modelSelection"] =
                json!({"instanceId":"opencode","model":"openai/gpt-4o","options":[]});
        }
    }
    service.submit(&commit, &dir.0)?;
    let store = service.pool.store();
    let row = store
        .claim_next(
            "worker",
            ClaimPlanOptions {
                now_ms: 1_800_000_000_000,
                ..Default::default()
            },
        )?
        .ok_or("no claim")?;
    let mut job = service.jobs.lock().remove(&row.effect_id).ok_or("no job")?;
    std::sync::Arc::get_mut(&mut job).ok_or("shared")?.resume = Some("sess-1".into());
    let ctx = crate::EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
    Ok(TestSession {
        ctx,
        job,
        service,
        _dir: dir,
    })
}

impl TestSession {
    async fn running(&self) -> TestResult<Turn<'_>> {
        let mut state = Turn::new(&self.service.sink, &self.ctx, &self.job);
        state.thread_id = Some("sess-1".into());
        state.turn_id = Some("turn-1".into());
        state.publish("running", None).await?;
        Ok(state)
    }
}

#[test]
fn sparse_compaction_usage_keeps_confirmed_window_and_post_compaction_estimate() {
    let mut progress = crate::provider_execution::compaction::Progress::default();
    progress.record_usage(Some(420), Some(500), Default::default());
    progress.finish("opencode", &json!({"estimatedTokensAfter": 45}));
    for frame in [json!({}), json!({"estimatedTotal":0, "window":{"limit":0}})] {
        v2::record_compacted_usage(&mut progress, &frame);
        assert_eq!(
            progress.usage(&Value::Null),
            json!({"usedTokens":45, "estimated":true, "maxTokens":500})
        );
    }
    v2::record_compacted_usage(&mut progress, &json!({"estimatedTotal":36,"window":{"limit":640}}));
    assert_eq!(
        progress.usage(&Value::Null),
        json!({"usedTokens":36, "estimated":true, "maxTokens":640})
    );
}

#[test]
fn catalog_matches_exact_model_and_prefers_the_input_limit() -> Result {
    let slug = rpc::parse_open_code_model_slug("work/alpha").ok_or("slug")?;
    let v1 = json!({"all":[{"id":"work","models":{"alpha":{"limit":{"context":120}}}}]});
    let v2 = json!({"data":[
        {"providerID":"other","id":"alpha","limit":{"input":900}},
        {"providerID":"work","id":"alpha","limit":{"input":80,"context":120}}
    ]});
    assert_eq!(catalog::model_limit(&v1, &slug), Some(120));
    assert_eq!(catalog::model_limit(&v2, &slug), Some(80));
    assert_eq!(catalog::model_limit(&json!({"data":[]}), &slug), None);
    Ok(())
}

#[tokio::test]
async fn streamed_parts_keep_native_identity_and_meter_only_their_session()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let session = session("oc-parts")?;
    let sink = &session.service.sink;
    let job = session.job.clone();
    let mut state = session.running().await?;

    let server = Server {
        http: Client::builder().no_proxy().build()?,
        origin: "http://127.0.0.1:9".into(),
    };
    let mut reply = Reply::default();
    usage::opening(&mut state, Some(400)).await?;
    for event in [
        json!({"type":"message.updated","properties":{"info":{"role":"assistant","sessionID":"other","id":"foreign","tokens":{"input":300,"output":90}}}}),
        json!({"type":"message.updated","properties":{"info":{"role":"assistant","sessionID":"sess-1","id":"a","tokens":{"input":31,"output":4}}}}),
        json!({"type":"message.part.updated","properties":{"part":{"sessionID":"sess-1","messageID":"a","id":"hidden","type":"text","ignored":true}}}),
        json!({"type":"message.part.delta","properties":{"sessionID":"sess-1","messageID":"a","partID":"hidden","field":"text","delta":"do not render"}}),
        json!({"type":"message.part.updated","properties":{"part":{"sessionID":"sess-1","messageID":"a","id":"think","type":"reasoning","text":"a"}}}),
        json!({"type":"message.part.delta","properties":{"sessionID":"sess-1","messageID":"a","partID":"think","field":"text","delta":"b"}}),
        json!({"type":"message.part.updated","properties":{"part":{"sessionID":"sess-1","messageID":"a","id":"think","type":"reasoning","text":"ab","time":{"end":1}}}}),
        json!({"type":"message.part.updated","properties":{"part":{"sessionID":"sess-1","messageID":"a","id":"p1","type":"text","text":"before","time":{"end":1}}}}),
        json!({"type":"message.part.updated","properties":{"part":{"sessionID":"sess-1","messageID":"a","id":"p2","callID":"native","type":"tool","tool":"todowrite","state":{"status":"completed","input":{"todos":[{"content":"task","status":"completed"}]},"output":"ok"}}}}),
        json!({"type":"todo.updated","properties":{"sessionID":"sess-1","todos":[{"content":"task","status":"completed"}]}}),
    ] {
        reply.v1_event(&mut state, "sess-1", &event).await?;
    }
    assert_eq!(state.compaction.used, Some(35));
    let live: String = sink.kernel().read(|db| Ok(db.query_row(
        "SELECT json_extract(payload_json,'$.contextUsage') FROM orchestration_v2_projection_provider_threads WHERE thread_id='oc-parts'",
        [], |r| r.get(0),
    )?))?;
    let live: Value = serde_json::from_str(&live)?;
    assert_eq!(live["usedTokens"], 35);
    assert_eq!(live["maxTokens"], 400);
    let mut reply = Reply::default();
    for event in [
        json!({"type":"session.step.started","data":{"sessionID":"sess-1","model":{"limit":{"context":500}}}}),
        json!({"type":"session.step.ended","data":{"sessionID":"sess-1","tokens":{"input":50,"output":2,"reasoning":1,"cache":{"read":3,"write":4}}}}),
        json!({"type":"session.text.delta","data":{"sessionID":"sess-1","assistantMessageID":"am1","ordinal":0,"delta":"af"}}),
        json!({"type":"session.text.ended","data":{"sessionID":"sess-1","assistantMessageID":"am1","ordinal":0,"text":"after"}}),
        json!({"type":"session.tool.input.started","data":{"sessionID":"sess-1","id":"tool","name":"read"}}),
        json!({"type":"session.tool.called","data":{"sessionID":"sess-1","id":"tool","input":{"path":"a"}}}),
        json!({"type":"session.tool.success","data":{"sessionID":"sess-1","id":"tool","output":"contents"}}),
        json!({"type":"session.text.delta","data":{"sessionID":"sess-1","assistantMessageID":"am1","ordinal":1,"delta":"done"}}),
        json!({"type":"session.text.ended","data":{"sessionID":"sess-1","assistantMessageID":"am1","ordinal":1,"text":""}}),
    ] {
        assert!(!v2::handle_v2_frame(&server, &event.to_string(), "sess-1", "m1", &job, &mut state, &mut reply).await?);
    }
    assert_eq!(state.compaction.used, Some(60));
    assert_eq!(state.compaction.limit, Some(500));
    assert_eq!(state.messages.iter().map(|x| x.1.as_str()).collect::<Vec<_>>(), ["before","after","done"]);
    let items = sink.kernel().read(|db| {
        let mut stmt = db.prepare("SELECT payload_json FROM orchestration_v2_projection_turn_items WHERE thread_id='oc-parts' ORDER BY ordinal")?;
        Ok(stmt.query_map([], |row| row.get::<_,String>(0))?.collect::<std::result::Result<Vec<_>,_>>()?)
    })?;
    let items = items.iter().map(|s| serde_json::from_str::<Value>(s)).collect::<std::result::Result<Vec<_>,_>>()?;
    assert_eq!(items.iter().filter(|i| i["type"] == "assistant_message" && i["streaming"] == false).count(), 3);
    assert!(items.iter().any(|i| i["type"] == "assistant_message" && i["text"] == "done" && i["status"] == "completed"));
    assert!(items.iter().any(|i| i["type"] == "reasoning" && i["text"] == "ab" && i["streaming"] == false));
    assert_eq!(items.iter().filter(|i| i["type"] == "todo_list").count(), 1);
    let tools: Vec<_> = items.iter().filter(|i| i["type"] == "dynamic_tool").collect();
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0]["nativeItemId"], "native");
    assert_eq!(tools[1]["toolName"], "read");
    assert_eq!(tools[1]["input"]["path"], "a");
    assert_eq!(tools[1]["output"], "contents");

    for (id, outcome, expected) in [
        ("denied", "session.tool.failed", "task"),
        ("accepted", "session.tool.success", "accepted"),
    ] {
        reply.activity(&mut state, "session.tool.input.started", &json!({"id":id,"name":"todowrite"})).await?;
        reply.activity(&mut state, "session.tool.called", &json!({
            "id":id,"input":{"todos":[{"content":id,"status":"in_progress"},{"content":"retired","status":"cancelled"}]}
        })).await?;
        reply.activity(&mut state, outcome, &json!({"id":id})).await?;
        let saved: String = sink.kernel().read(|db| Ok(db.query_row(
            "SELECT json_extract(payload_json,'$.steps') FROM orchestration_v2_projection_turn_items
             WHERE thread_id='oc-parts' AND type='todo_list'",
            [], |r| r.get(0),
        )?))?;
        let saved: Vec<Value> = serde_json::from_str(&saved)?;
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0]["text"], expected);
    }

    for (message, delta) in [
        ("am2", "one"),
        ("am2", " 二"),
        ("am3", "three"),
        ("am3", " 四"),
    ] {
        let frame = json!({"type":"session.text.delta","data":{
            "sessionID":"sess-1","assistantMessageID":message,"ordinal":0,"delta":delta
        }});
        assert!(
            !v2::handle_v2_frame(
                &server,
                &frame.to_string(),
                "sess-1",
                "m1",
                &job,
                &mut state,
                &mut reply
            )
            .await?
        );
    }
    // Simulate dropping the stream before its next flush or session.text.ended.
    drop(reply);
    state.publish("interrupted", None).await?;
    let tails = sink.kernel().read(|db| {
        let mut stmt = db.prepare(
            "SELECT json_extract(payload_json,'$.text'), json_extract(payload_json,'$.streaming'), status
             FROM orchestration_v2_projection_turn_items WHERE thread_id='oc-parts' AND type='assistant_message'
             ORDER BY ordinal DESC LIMIT 2",
        )?;
        Ok(stmt.query_map([], |row| Ok((row.get::<_,String>(0)?, row.get::<_,bool>(1)?, row.get::<_,String>(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    assert_eq!(
        tails,
        [
            ("three 四".into(), false, "completed".into()),
            ("one 二".into(), false, "completed".into())
        ]
    );
    Ok(())
}

#[test]
fn cancellation_resumes_split_sse_and_meters_only_the_current_execution() -> Result {
    let mut events = reply::Events::default();
    let mut reply = Reply::default();
    let mut progress = crate::provider_execution::compaction::Progress::default();
    reply.observe("session.execution.started", &json!({"executionID":"owned"}))?;
    for key in ["question", "permission", "form"] {
        let mut event = json!({"type":"session.execution.interrupted","data":{
            (key):{"sessionID":"s"},"executionID":"owned"
        }});
        assert!(reply.drain_event("s", "current", true, &event, &mut progress));
        event["data"]["sessionID"] = json!("foreign");
        assert!(!reply.drain_event("s", "current", true, &event, &mut progress));
    }
    for (session, execution) in [("other", "owned"), ("s", "previous")] {
        let event = json!({"type":"session.execution.interrupted","data":{
            "sessionID":session,"executionID":execution,"tokens":{"input":40,"output":2}
        }});
        assert!(!reply.drain_event("s", "current", true, &event, &mut progress));
        assert!(progress.used.is_none());
    }
    let line = "data: {\"type\":\"session.step.ended\",\"data\":{\"sessionID\":\"s\",\"executionID\":\"owned\",\"label\":\"文\",\"tokens\":{\"input\":8,\"output\":5}}}\n";
    let split = line.find('文').ok_or("missing split character")? + 1;
    let (head, tail) = line.as_bytes().split_at(split);
    assert!(events.frames(head)?.is_empty());
    assert!(events.frames(tail)?.is_empty());
    let frames = events.frames(b"\n")?;
    assert_eq!(frames.len(), 1);
    let event = serde_json::from_str(&frames[0].data).map_err(|_| "missing event")?;
    assert!(!reply.drain_event("s", "current", true, &event, &mut progress));
    assert_eq!(progress.used, Some(13));
    let end = json!({"type":"session.execution.interrupted","data":{"sessionID":"s","executionID":"owned"}});
    assert!(reply.drain_event("s", "current", true, &end, &mut progress));
    Ok(())
}

#[test]
fn step_usage_counts_reasoning_and_both_cache_directions() {
    let tokens = serde_json::json!({"input":10,"output":2,"reasoning":3,"cache":{"read":4,"write":5}});
    assert_eq!(step_tokens(&tokens), Some(24));
    assert_eq!(step_tokens(&serde_json::json!({"input":u64::MAX,"output":0,"reasoning":1})), None);
}
#[tokio::test]
async fn previous_execution_can_end_before_current_message_exists() -> Result {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|_| "bind")?;
    let addr = listener.local_addr().map_err(|_| "address")?;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        assert!(stream.read(&mut [0; 1024]).await? > 0);
        stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
            .await
    });
    let message = current_message(
        Client::builder()
            .no_proxy()
            .build()
            .map_err(|_| "client")?
            .get(format!("http://{addr}/message/current")),
    )
    .await?;
    server
        .await
        .map_err(|_| "server")?
        .map_err(|_| "response")?;
    assert!(message.is_none());
    Ok(())
}
#[test]
fn only_owned_loopback_origins_are_accepted() {
    assert_eq!(
        local_origin("http://127.0.0.1:9812/").as_deref(),
        Ok("http://127.0.0.1:9812")
    );
    for url in [
        "http://localhost:9812",
        "http://127.0.0.1:0",
        "http://127.0.0.1:9812@host",
        "http://127.0.0.1:9812/path",
    ] {
        assert!(local_origin(url).is_err());
    }
}
#[test]
fn native_completion_requires_matching_session_or_execution() -> Result {
    let mut message = json!({"info":{"role":"assistant","sessionID":"s","id":"m","time":{"completed":1}},"parts":[{"type":"text","text":"ok"}]});
    assert_eq!(v1_message(&message, "s")?.1, "ok");
    message["info"]["summary"] = json!(true);
    let list = json!([message]);
    assert!(new_summaries(&list, &list, "s").is_empty());
    let mut next = message.clone();
    next["info"]["id"] = json!("next");
    let summaries = new_summaries(&json!([]), &json!([message, next, next]), "s");
    assert_eq!(summaries.len(), 2);
    assert_eq!(summaries[0]["text"], "ok");
    assert_eq!(summaries[1]["id"], "next");
    let mut summary = json!({"type":"compaction","id":"m","status":"running","summary":""});
    assert!(!confirmed_summary(&summary, "m")?);
    summary["status"] = json!("completed");
    assert!(confirmed_summary(&summary, "m").is_err());
    summary["summary"] = json!("ok");
    assert!(confirmed_summary(&summary, "other").is_err());
    assert!(confirmed_summary(&summary, "m")?);
    assert!(v1_message(&message, "other").is_err());
    message["info"]["error"] = json!({});
    assert!(v1_message(&message, "s").is_err());
    let mut reply = Reply::default();
    assert!(!reply.observe("session.execution.succeeded", &json!({}))?);
    reply.observe("session.execution.started", &json!({"executionID":"a"}))?;
    let text = json!({"assistantMessageID":"m","ordinal":1,"text":"ok"});
    reply.observe("session.text.delta", &json!({"assistantMessageID":"m","ordinal":1,"delta":"o"}))?;
    assert_eq!(reply.text, "o");
    reply.observe("session.text.ended", &text)?;
    reply.observe("session.text.ended", &text)?;
    assert_eq!(reply.text, "ok");
    assert!(
        reply
            .observe("session.execution.succeeded", &json!({"executionID":"b"}))
            .is_err()
    );
    assert!(reply.observe("session.execution.succeeded", &json!({"executionID":"a"}))?);
    Ok(())
}

#[tokio::test]
async fn opencode_v2_unreadable_execution_frames_filter_session_guard_resume_and_complete()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let session = session("oc2-v266")?;
    let job = session.job.clone();
    let mut state = session.running().await?;

    let server = Server {
        http: Client::builder().no_proxy().build()?,
        origin: "http://127.0.0.1:9".into(),
    };
    let mut reply = Reply::default();

    // Other session's unreadable failure MUST be ignored.
    let other_fail = r#"{"type":"session.execution.failed","data":{"sessionID":"sess-other","error":{"message":"wrong session"}}}"#;
    assert!(!v2::handle_v2_frame(&server, other_fail, "sess-1", "m1", &job, &mut state, &mut reply).await?);

    // Even unsupported forms would send DELETE if accidentally attributed to this session.
    for foreign in [
        json!({"type":"form.created","data":{"form":{"sessionID":"other","id":"f"}}}),
        json!({"type":"form.created","data":{"sessionID":"sess-1","form":{"sessionID":"other","id":"f"}}}),
        json!({"type":"form.asked","sessionID":"other","data":{"form":{"sessionID":"sess-1","id":"f"}}}),
        json!({"type":"question.asked","data":{"sessionID":"sess-1","question":{"sessionID":"other","id":"q"}}}),
        json!({"type":"permission.asked","data":{"sessionID":"other","request":{"sessionID":"sess-1","id":"p"}}}),
    ] {
        assert!(!v2::handle_v2_frame(
            &server, &foreign.to_string(), "sess-1", "m1", &job, &mut state, &mut reply,
        ).await?);
    }
    let conflict = json!({"type":"question.asked","properties":{
        "sessionID":"sess-1","request":{"id":"q","sessionID":"other","questions":[]}
    }});
    interaction::v1_interaction(
        &server, "sess-1", &job, &mut state, &conflict,
    ).await?;
    assert!(state.pending_approval.is_none());

    // Stale end on reused session BEFORE started MUST be ignored.
    let stale_end = r#"{"type":"session.execution.succeeded","data":{"sessionID":"sess-1"}}"#;
    assert!(!v2::handle_v2_frame(&server, stale_end, "sess-1", "m1", &job, &mut state, &mut reply).await?);

    // Unreadable started (missing executionID) marks started.
    let started = r#"{"type":"session.execution.started","data":{"sessionID":"sess-1"}}"#;
    assert!(!v2::handle_v2_frame(&server, started, "sess-1", "m1", &job, &mut state, &mut reply).await?);
    assert!(reply.has_started());

    // Text delta + unreadable succeeded completes cleanly and flushes reply.
    let delta = r#"{"type":"session.text.delta","data":{"sessionID":"sess-1","assistantMessageID":"am1","ordinal":0,"delta":"Hello v2.6.6"}}"#;
    assert!(!v2::handle_v2_frame(&server, delta, "sess-1", "m1", &job, &mut state, &mut reply).await?);
    assert!(v2::handle_v2_frame(&server, stale_end, "sess-1", "m1", &job, &mut state, &mut reply).await?);
    assert_eq!(state.messages[0].1, "Hello v2.6.6");

    // Unreadable interrupted maps to Interrupted.
    let intr = r#"{"type":"session.execution.interrupted","data":{"sessionID":"sess-1"}}"#;
    assert_eq!(
        v2::handle_v2_frame(&server, intr, "sess-1", "m1", &job, &mut state, &mut reply).await,
        Err(ProviderExecError::Interrupted)
    );

    // Unreadable failed extracts real upstream error from raw frame.
    let failed = r#"{"type":"session.execution.failed","data":{"sessionID":"sess-1","error":{"message":"Quota limit exceeded","data":{"statusCode":429,"resetAt":"2099-02-01T00:00:00Z"}}}}"#;
    let err = v2::handle_v2_frame(&server, failed, "sess-1", "m1", &job, &mut state, &mut reply)
        .await
        .err()
        .ok_or("expected failure")?;
    assert!(err.to_string().contains("Quota limit exceeded"), "{err}");
    let failure = state.failure.ok_or("missing structured rejection")?;
    assert_eq!(failure.message, "Quota limit exceeded");
    assert_eq!(failure.class, coop_provider_core::ProviderFailureClass::UsageLimit);
    assert_eq!(failure.reset_at.as_deref(), Some("2099-02-01T00:00:00Z"));
    Ok(())
}
