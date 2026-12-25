use super::super::schema;
use super::*;
use crate::{LiveWsRpcConfig, LiveWsRpcDispatcher, ServerMode};
use axum::{Json, Router, http::HeaderMap, routing::post};
use coop_mcp::{McpProfileTier, McpThreadScope};
use coop_sqlite::SqliteKernel;

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Home(std::path::PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn owner() -> Owner {
    Owner {
        thread: "thread".into(),
        namespace: "session".into(),
        provider: "codex".into(),
        session: "native".into(),
        env: "local".into(),
    }
}

#[tokio::test]
async fn live_configuration_sanitizes_and_binds_background_and_retained_results() -> TestResult {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}/v1", listener.local_addr()?);
    let app = Router::new().route(
        "/v1/chat/completions",
        post(|headers: HeaderMap, Json(body): Json<Value>| async move {
            assert_eq!(headers["authorization"], "Bearer synthetic-local-key");
            assert_eq!(body["model"], "test-model");
            let prompt = body["messages"][0]["content"].as_str().unwrap_or_default();
            assert!(prompt.contains("<REDACTED>") || prompt.contains("first response"));
            assert!(!prompt.contains("should-not-leave"));
            if prompt.contains("attached_files") {
                assert!(prompt.contains("selected line"));
                assert!(!prompt.contains("not selected"));
            }
            let text = if prompt.contains("first response") {
                "second response"
            } else {
                "first response"
            };
            Json(
                json!({"choices":[{"message":{"content":text},"finish_reason":"stop"}],
                "usage":{"prompt_tokens":13,"completion_tokens":7}}),
            )
        }),
    );
    let app = app.route(
        "/v1/messages",
        post(|headers: HeaderMap, Json(body): Json<Value>| async move {
            assert_eq!(headers["x-api-key"], "synthetic-local-key");
            assert_eq!(headers["anthropic-version"], "2023-06-01");
            assert!(!headers.contains_key("authorization"));
            let prompt = body["messages"][0]["content"].as_str().unwrap_or_default();
            let text = if prompt.contains("echo") {
                r#"{"secret_value":"synthetic-local-\u006bey"}"#
            } else {
                "legacy answer"
            };
            Json(json!({"stop_reason":"end_turn","content":[{"type":"text","text":text}]}))
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let home = Home(
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.tmp")
            .join(format!("expert-{}", crate::random_hex(12))),
    );
    std::fs::create_dir_all(home.0.join("userdata"))?;
    let db = Arc::new(SqliteKernel::open(&home.0.join("userdata/expert.sqlite"))?);
    std::fs::write(
        home.0.join("example.txt"),
        "not selected\nselected line\nnot selected",
    )?;
    let dispatcher = LiveWsRpcDispatcher::new(
        LiveWsRpcConfig {
            home_dir: home.0.clone(),
            cwd: home.0.to_string_lossy().into_owned(),
            environment_id: "local".into(),
            server_mode: ServerMode::Web,
            bind_host: "127.0.0.1".into(),
            cookie_name: "test".into(),
        },
        db,
        Default::default(),
    );
    let shell = dispatcher.shell_store();
    shell.allow_unattached_runs();
    shell.mutate_project(
        &json!({"type":"project.create","projectId":"p","title":"test",
        "workspaceRoot":home.0,"commandId":"create-p"}),
    )?;
    shell.launch_thread(
        &json!({"commandId":"create","threadId":"thread","projectId":"p","title":"Parent",
        "initialMessage":{"messageId":"hello","text":"test","attachments":[]}}),
    )?;
    let services = Services {
        env: "local".into(),
        shell: Some(shell),
        dispatcher: Arc::new(dispatcher),
        attachments: None,
        expert: Default::default(),
        guides: Default::default(),
        diet: Default::default(),
        device_hub: Default::default(),
        owners: Default::default(),
    };
    let mut scope = McpInvocationScope {
        environment_id: "local".into(),
        request_namespace: "session".into(),
        client: None,
        thread: Some(McpThreadScope {
            thread_id: "thread".into(),
            provider_session_id: "native".into(),
            provider_instance_id: "codex".into(),
            subagent: false,
            profile_tier: McpProfileTier::FullEager,
            prewarmed_groups: vec![],
            read_only: false,
        }),
        capabilities: [McpCapability::Orchestration].into(),
        linked_environments: false,
        forge_available: false,
        issued_at_ms: 0,
    };
    let settings = services.dispatcher.settings().ok_or("settings")?;
    settings.apply_patch(&json!({
        "textGenerators":{"local-test":{"kind":"openaiCompatible","enabled":true,
            "baseUrl":base,"apiKey":"synthetic-local-key"}},
        "apiDelegation":{"enabled":true,"defaultSpecialist":"Writer","specialists":[
            {"name":"Writer","instanceId":"local-test","model":"test-model","allowWorkspaceContext":true}
        ]}
    }))?;
    let broker = &services.expert;
    let args = json!({
        "background":true,"routing":{"specialist":"writer"},
        "context_refs":[{"kind":"file","path":"example.txt","lines":{"start":2,"end":2}}],
        "task":{"purpose":"analysis","objective":"Explain password=should-not-leave"}
    });
    scope.thread.as_mut().ok_or("thread")?.subagent = true;
    assert!(invoke(&services, &scope, &args).await.is_err());
    scope.thread.as_mut().ok_or("thread")?.subagent = false;
    let start = call(&services, &scope, NAME, &args).await.ok_or("tool")??;
    let query = json!({"delegate_run_id":start["delegate_run_id"],"wait_ms":5000});
    let mut other = owner();
    other.namespace = "other".into();
    assert!(broker.status(&other, &query).await.is_err());
    let finished = invoke(&services, &scope, &json!({"status_query":query})).await?;
    assert_eq!(finished["stage"], "finished");
    let output = &finished["result"];
    assert_eq!(output["summary"], "first response");
    assert_eq!(output["usage"]["input_tokens"], 13);
    let unchanged = broker
        .status(
            &owner(),
            &json!({
                "delegate_run_id":start["delegate_run_id"],"after_revision":finished["revision"]
            }),
        )
        .await?;
    assert_eq!(unchanged["stage"], "unchanged");
    let continuation = json!({"routing":{"session_mode":"retained","delegate_session_id":output["delegate_session_id"]},
        "task":{"objective":"Continue"}});
    other.thread = "other".into();
    let denied = broker
        .run(
            other,
            settings.snapshot(),
            home.0.clone(),
            continuation.clone(),
            None,
        )
        .await?;
    assert_eq!(denied["error"]["code"], "session_unavailable");
    let next = broker
        .run(
            owner(),
            settings.snapshot(),
            home.0.clone(),
            continuation,
            None,
        )
        .await?;
    assert_eq!(next["summary"], "second response");
    let blocked = broker
        .run(
            owner(),
            settings.snapshot(),
            home.0.clone(),
            json!({"purpose":"analysis","prompt":"synthetic-local-key"}),
            None,
        )
        .await?;
    assert_eq!(blocked["status"], "blocked_secret");
    settings.apply_patch(&json!({"textGenerators":{"local-test":{
        "baseUrl":base,"kind":"anthropic","enabled":true,"apiKey":"synthetic-local-key"
    }}}))?;
    let legacy = invoke(
        &services,
        &scope,
        &json!({"purpose":"analysis","prompt":"Short version"}),
    )
    .await?;
    assert_eq!(legacy["answerMarkdown"], "legacy answer");
    let blocked = invoke(
        &services,
        &scope,
        &json!({"purpose":"analysis","prompt":"echo"}),
    )
    .await?;
    assert_eq!(blocked["status"], "blocked_secret");
    assert!(!blocked.to_string().contains("synthetic-local"));
    server.abort();
    Ok(())
}

#[tokio::test]
async fn fails_closed_for_policy_and_privileged_context() -> TestResult {
    let broker = Broker::default();
    let mut settings = json!({"apiDelegation":{"enabled":true,"target":{"instanceId":"x","model":"m"}},
        "textGenerators":{"x":{"enabled":true,"baseUrl":"http://127.0.0.1:1","kind":"openaiCompatible"}}});
    let mut input = json!({"task":{"purpose":"analysis","objective":"Explain"},
        "context_refs":[{"kind":"file","path":".env"}]});
    let fail = broker
        .run(
            owner(),
            settings.clone(),
            Default::default(),
            input.clone(),
            None,
        )
        .await?;
    assert_eq!(fail["error"]["code"], "capability_denied");
    input["context_refs"] = json!([]);
    settings["managedPolicy"] = json!({"limits":{"providers":{"allowedDrivers":[]}}});
    let fail = broker
        .run(owner(), settings, Default::default(), input, None)
        .await?;
    assert_eq!(fail["error"]["code"], "configuration");
    assert!(
        schema::validate_tool_args(
            &json!({"type":"object","properties":properties()}),
            &json!({"governance":{"timeout_ms":600001}})
        )
        .is_err()
    );
    Ok(())
}
