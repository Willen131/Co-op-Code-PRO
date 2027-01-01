use super::dispatch;
use crate::GatewayError;
use coop_sqlite::SqliteKernel;
use serde_json::json;
use std::{fs, path::PathBuf};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[tokio::test]
async fn model_probe_enforces_scope_and_never_forwards_saved_key_to_changed_endpoint() -> TestResult
{
    use crate::{
        AuthenticatedSession, LiveWsRpcConfig, LiveWsRpcDispatcher, ServerMode,
        settings_secrets::SECRET_REDACTED,
        ws_rpc::{WsRpcDispatcher, WsRpcOutcome},
    };
    use axum::{
        Json, Router,
        http::HeaderMap,
        routing::{get, post},
    };
    use serde_json::Value;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let (home, db) = fixture()?;
    let dispatcher = LiveWsRpcDispatcher::new(
        LiveWsRpcConfig {
            environment_id: "env".into(),
            home_dir: home.0.clone(),
            cwd: home.0.to_string_lossy().into_owned(),
            server_mode: ServerMode::Web,
            bind_host: "127.0.0.1".into(),
            cookie_name: "test".into(),
        },
        Arc::new(db),
        Default::default(),
    );
    let active = Arc::new(AtomicUsize::new(0));
    let requests = active.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let app = Router::new()
        .route(
            "/v1/models",
            get(move |headers: HeaderMap| async move {
                assert_eq!(headers["authorization"], "Bearer synthetic-key");
                requests.fetch_add(1, Ordering::Relaxed);
                Json(json!({"data":[{"id":"z-mini"},{"id":"a"},{"id":"a","name":"A"}]}))
            }),
        )
        .route(
            "/v1/chat/completions",
            post(|Json(body): Json<Value>| async move {
                assert_eq!(body["model"], "z-mini");
                Json(json!({"choices":[{"message":{"content":"OK"}}]}))
            }),
        )
        .route(
            "/draft/models",
            get(|headers: HeaderMap| async move {
                assert!(!headers.contains_key("authorization"));
                Json(json!({"data":[{"id":"draft"}]}))
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    dispatcher.settings().ok_or("settings")?.apply_patch(&json!({"textGenerators":{"x":{
        "kind":"openaiCompatible","enabled":true,"baseUrl":format!("http://{addr}/v1"),"apiKey":"synthetic-key"
    }}}))?;
    let mut user = AuthenticatedSession {
        session_id: "s".into(),
        subject: "test".into(),
        scopes: vec![],
        method: "test".into(),
        jkt: None,
        is_mobile_access: false,
        is_mcp_client: false,
        expires_at: i64::MAX,
        renewable: false,
    };
    let method = "server.listTextGeneratorModels";
    assert!(matches!(
        dispatcher.dispatch(method, json!({"id":"x"}), &user).await,
        Err(GatewayError::MissingScope { scope: "settings:write", .. })
    ));
    user.scopes.push("settings:write".into());
    let list = async |input: Value| -> Result<Value, GatewayError> {
        let WsRpcOutcome::Unary(value) = dispatcher.dispatch(method, input, &user).await? else {
            return Err(GatewayError::BadRequest {
                reason: "Expected unary model list".into(),
            });
        };
        Ok(value)
    };
    let first = list(json!({"id":"x"})).await?;
    assert_eq!(
        first["models"],
        json!([{"id":"a","name":"A"},{"id":"z-mini","name":"z-mini"}])
    );
    assert_eq!(first, list(json!({"id":"x"})).await?);
    assert_eq!(active.load(Ordering::Relaxed), 1);
    assert_eq!(
        list(json!({"id":"x","test":true})).await?["testedModel"],
        "z-mini"
    );
    assert_eq!(active.load(Ordering::Relaxed), 2);
    let draft=list(json!({"id":"x","config":{"kind":"openaiCompatible","baseUrl":format!("http://{addr}/draft"),"apiKey":SECRET_REDACTED}})).await?;
    assert_eq!(draft["models"][0]["id"], "draft");
    assert_eq!(first, list(json!({"id":"x"})).await?);
    assert_eq!(active.load(Ordering::Relaxed), 2);
    server.abort();
    Ok(())
}
struct Home(PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture() -> Result<(Home, SqliteKernel), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("coop-memory-{:x}", rand::random::<u128>()));
    fs::create_dir(&root)?;
    let home = Home(root);
    fs::create_dir(home.0.join("userdata"))?;
    let db = SqliteKernel::open(&home.0.join("test.sqlite"))?;
    Ok((home, db))
}

#[test]
fn round_trip_encoded_scope_and_honor_changed_limit_without_losing_data() -> TestResult {
    let (home, db) = fixture()?;
    let get = || {
        dispatch(
            "projectMemories.get",
            &json!({"projectId":"p:一"}),
            &home.0,
            &db,
        )
    };
    let scope = json!({"kind":"project","projectId":"p:一"});
    let empty = get()?;
    assert_eq!(empty["scope"], scope);
    assert!(empty["updatedAt"].is_null());
    let text = format!("# notes\r\n* first\r\n2. second\r\n{}", "中".repeat(342));
    let save = |content: &str, truncate: bool| {
        dispatch(
            "projectMemories.save",
            &json!({
                "scope":scope, "projectId":"ignored","content":content,"truncateToMaxBytes":truncate
            }),
            &home.0,
            &db,
        )
    };
    assert_eq!(save(&text, false)?["truncated"], false);
    let dir = home.0.join("userdata/memories");
    assert_eq!(fs::read_to_string(dir.join("p%3A%E4%B8%80.md"))?, text);
    fs::write(
        home.0.join("userdata/settings.json"),
        r#"{"memoryMaxBytes":1024}"#,
    )?;
    assert!(save(&text, false).is_err());
    let before = get()?;
    assert_eq!(before["content"], text);
    assert_eq!(before["byteLength"], text.len());
    assert_eq!(before["overLimit"], true);
    assert!(before["updatedAt"].is_string());
    let truncated = save(&text, true)?;
    assert_eq!(truncated["truncated"], true);
    assert_eq!(truncated["content"], "# notes\n* first\n2. second");
    assert_eq!(
        truncated["entries"],
        json!([{"id":"mem-1","text":"first"},{"id":"mem-2","text":"second"}])
    );
    let long = save(&"中".repeat(342), true)?;
    assert_eq!(long["byteLength"], 1023);
    assert_eq!(long["nearLimit"], true);
    assert_eq!(get()?["content"], "中".repeat(341));
    assert_eq!(fs::read_dir(dir)?.count(), 1);
    Ok(())
}

#[test]
fn rejects_invalid_scope_and_unsafe_paths() -> TestResult {
    let (home, db) = fixture()?;
    for payload in [
        json!({}),
        json!({"scope":"global","projectId":"p"}),
        json!({"scope":{"kind":"project"}}),
    ] {
        assert!(dispatch("projectMemories.get", &payload, &home.0, &db).is_err());
    }
    for id in [
        "../x",
        r"a\b",
        "a..b",
        "_GLOBAL",
        "_global.md",
        "Aux.txt",
        "lpt1",
        "COM0",
        " ",
    ] {
        assert!(
            dispatch(
                "projectMemories.save",
                &json!({"projectId":id,"content":"oops"}),
                &home.0,
                &db
            )
            .is_err()
        );
        assert!(
            dispatch(
                "projectMemories.promoteToGlobal",
                &json!({"sourceProjectId":id,"text":"oops"}),
                &home.0,
                &db
            )
            .is_err()
        );
    }
    let dir = home.0.join("userdata/memories");
    assert!(!dir.exists());
    fs::create_dir_all(dir.join("p.md"))?;
    let outside = home.0.join("outside");
    fs::write(&outside, "private")?;
    fs::hard_link(&outside, dir.join("linked.md"))?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, dir.join("symlink.md"))?;
    for method in ["projectMemories.get", "projectMemories.save"] {
        for id in [
            "p",
            "linked",
            #[cfg(unix)]
            "symlink",
        ] {
            assert!(matches!(
                dispatch(
                    method,
                    &json!({"projectId":id,"content":"oops"}),
                    &home.0,
                    &db
                ),
                Err(GatewayError::Forbidden { .. })
            ));
        }
    }
    assert_eq!(fs::read_to_string(&outside)?, "private");
    Ok(())
}

#[test]
fn concurrent_promotions_preserve_markdown_and_deduplicate() -> TestResult {
    let (home, db) = fixture()?;
    dispatch(
        "projectMemories.save",
        &json!({"scope":{"kind":"global"},"content":"# Keep"}),
        &home.0,
        &db,
    )?;
    let promote = |text: &str| {
        dispatch(
            "projectMemories.promoteToGlobal",
            &json!({"sourceProjectId":"p","text":text}),
            &home.0,
            &db,
        )
    };
    std::thread::scope(|s| -> TestResult {
        let other = s.spawn(|| promote("2) use  SQLite"));
        assert_eq!(promote("* format code")?["alreadyExists"], false);
        assert_eq!(
            other.join().map_err(|_| "promotion panicked")??["alreadyExists"],
            false
        );
        Ok(())
    })?;
    let result = promote("USE\nsqlite")?;
    assert_eq!(result["alreadyExists"], true);
    let memory = &result["globalMemory"];
    assert!(memory["projectId"].is_null());
    assert!(memory.get("truncated").is_none());
    let text = fs::read_to_string(home.0.join("userdata/memories/_global.md"))?;
    assert_eq!(memory["content"], text);
    assert!(text.starts_with("# Keep\n"));
    assert!(text.contains("- use SQLite\n") && text.contains("- format code\n"));
    assert_eq!(text.lines().count(), 3);
    Ok(())
}

#[tokio::test]
async fn extraction_checks_real_thread_ownership_and_work_before_generator() -> TestResult {
    let (home, db) = fixture()?;
    let db = std::sync::Arc::new(db);
    let settings = crate::ws_rpc_settings::SettingsStore::open(&home.0);
    let extract = async |id: &str| {
        super::extract(
            &json!({"projectId":id,"threadId":"t"}),
            db.clone(),
            &settings,
            &home.0,
        )
        .await
    };
    assert!(matches!(
        extract("p").await,
        Err(GatewayError::NotFound { .. })
    ));
    db.submit_write(|tx|{
        tx.execute_batch("INSERT INTO orchestration_v2_projection_threads
            (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,updated_at,payload_json)
            VALUES('t','p','test','test','test','test','t','t','{}');
            INSERT INTO orchestration_v2_projection_runs
            (run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
            VALUES('r','t',1,'test','completed','t','{}');
            INSERT INTO orchestration_v2_projection_turn_items
            (turn_item_id,thread_id,ordinal,type,status,updated_at,payload_json)
            VALUES('i','t',1,'error','completed','t','{}');")?;
        Ok(())
    })?;
    assert!(matches!(
        extract("q").await,
        Err(GatewayError::Forbidden { .. })
    ));
    assert!(matches!(
        extract("p").await,
        Err(GatewayError::BadRequest { .. })
    ));
    db.submit_write(|tx| {
        tx.execute(
            r#"INSERT INTO orchestration_v2_projection_messages
            (message_id,thread_id,role,streaming,created_at,updated_at,payload_json)
            VALUES('m','t','assistant',0,'t','t','{"text":"done"}')"#,
            [],
        )?;
        Ok(())
    })?;
    assert!(
        matches!(extract("p").await,Err(GatewayError::ServiceUnavailable{reason}) if reason.contains("text generation"))
    );
    assert!(!home.0.join("userdata/memories").exists());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}/v1", listener.local_addr()?);
    let router=axum::Router::new().route("/v1/chat/completions",axum::routing::post(
        |axum::Json(body):axum::Json<serde_json::Value>|async move{
            assert_eq!(body["model"],"mock");
            let prompt=body["messages"][0]["content"].as_str().unwrap_or_default();
            assert!(prompt.contains("done") && prompt.contains("failure detail"));
            assert!(prompt.contains("Never commit generated files"));
            assert!(!prompt.contains("credential-value"));
            let response=json!({"transcription":"- Never commit generated files\n- Prefer checking permissions\n- Updated file.rs\n- Ensure test isolation\n2) ensure test isolation\n- Always test changes\n- Never repeat"});
            axum::Json(json!({"choices":[{"message":{"content":response.to_string()},"finish_reason":"stop"}]}))
        }));
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    db.submit_write(|tx|{
        tx.execute_batch(r#"UPDATE orchestration_v2_projection_threads SET payload_json='{"modelSelection":{"instanceId":"x","model":"mock"}}';
            UPDATE orchestration_v2_projection_turn_items SET payload_json='{"failure":{"message":"failure detail password=credential-value"}}';"#)?;
        Ok(())
    })?;
    settings.apply_patch(
        &json!({"textGenerators":{"x":{"kind":"openaiCompatible","enabled":true,"baseUrl":base}}}),
    )?;
    dispatch(
        "projectMemories.save",
        &json!({"projectId":"p","content":"- Prefer checking permissions"}),
        &home.0,
        &db,
    )?;
    dispatch(
        "projectMemories.promoteToGlobal",
        &json!({"sourceProjectId":"p","text":"Never commit generated files"}),
        &home.0,
        &db,
    )?;
    let result = extract("p").await?;
    assert_eq!(
        result["candidates"],
        json!([
            "Ensure test isolation",
            "Always test changes",
            "Never repeat"
        ])
    );
    assert_eq!(result["wouldExceedLimit"], false);
    assert_eq!(
        fs::read_to_string(home.0.join("userdata/memories/p.md"))?,
        "- Prefer checking permissions"
    );
    server.abort();
    db.submit_write(|tx| {
        tx.execute(
            "UPDATE orchestration_v2_projection_threads SET deleted_at='t' WHERE thread_id='t'",
            [],
        )?;
        Ok(())
    })?;
    assert!(matches!(
        extract("p").await,
        Err(GatewayError::NotFound { .. })
    ));
    Ok(())
}
