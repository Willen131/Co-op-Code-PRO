use super::*;
use axum::{
    Json, Router,
    http::HeaderMap,
    routing::{get, post},
};
use coop_sqlite::SqliteKernel;

type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

#[tokio::test]
async fn device_flow_and_linear_connections_stay_in_their_environment() -> TestResult {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let app=Router::new()
        .route("/linear",post(|headers:HeaderMap|async move{
            Json(if headers["authorization"]=="fixture-linear"{json!({"data":{"viewer":{"id":"123","displayName":"Tester"},"organization":{"urlKey":"org"},
                "teams":{"nodes":[{"key":"TEAM","name":"Team"}]}}})}else{json!({"errors":[{"message":"refused"}]})})
        }))
        .route("/login/device/code",post(||async{
            Json(json!({"device_code":"fixture-device","user_code":"EXAMPLE","verification_uri":"https://github.com/login/device","expires_in":60,"interval":1}))
        }))
        .route("/login/oauth/access_token",post(|Json(body):Json<Value>|async move{
            assert_eq!(body["device_code"],"fixture-device");
            Json(json!({"access_token":"fixture-github","expires_in":120}))
        }))
        .route("/user",get(||async{Json(json!({"login":"tester"}))}))
        .route("/user/installations",get(|headers:HeaderMap|async move{
            assert_eq!(headers["authorization"],"Bearer fixture-github");
            Json(json!({"installations":[{"id":2,"account":{"login":"example"},"repository_selection":"selected"}]}))
        }))
        .route("/user/installations/2/repositories",get(||async{
            Json(json!({"repositories":[{"full_name":"example/repo"}]}))
        }));
    let task = tokio::spawn(async move { axum::serve(listener, app).await });
    let home = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../.tmp")
        .join(format!("access-{}", crate::random_hex(12)));
    std::fs::create_dir_all(home.join("userdata"))?;
    let db = Arc::new(SqliteKernel::open(&home.join("userdata/state.sqlite"))?);
    db.submit_write(|tx|{
        tx.execute("INSERT INTO projection_projects(project_id,title,workspace_root,scripts_json,created_at,updated_at)
            VALUES('p','project','/fixture','[]','now','now')",[])?;
        Ok(())
    })?;
    let shell = Arc::new(ShellStore::new(db, home.clone()));
    let settings = Arc::new(SettingsStore::open(&home));
    let service = ForgeAccess {
        urls: Endpoints {
            login: base.clone(),
            api: base.clone(),
            linear: format!("{base}/linear"),
            client_id: Some("fixture".into()),
        },
        client: Some(Client::builder().no_proxy().build()?),
        pending: Mutex::default(),
        tracker_lock: Mutex::default(),
    };
    let mut caller = AuthenticatedSession {
        session_id: "caller".into(),
        subject: "test".into(),
        scopes: vec!["orchestration:read".into()],
        method: "cookie".into(),
        jkt: None,
        is_mobile_access: false,
        is_mcp_client: false,
        expires_at: i64::MAX,
        renewable: false,
    };
    let target = json!({"provider":"github","host":"github.com","repository":"example/repo"});
    assert!(
        service
            .dispatch(
                "sourceControl.signInStart",
                &target,
                &caller,
                &shell,
                &settings
            )
            .await
            .is_err()
    );
    caller.scopes.push("settings:write".into());
    let call = |method: &'static str, p: Value| {
        let caller = &caller;
        let shell = &shell;
        let settings = &settings;
        let service = &service;
        async move {
            match service
                .dispatch(method, &p, caller, shell, settings)
                .await?
            {
                WsRpcOutcome::Unary(v) => Ok(v),
                WsRpcOutcome::UnaryVoid => Ok(Value::Null),
                _ => Err(invalid()),
            }
        }
    };
    assert_eq!(
        call("sourceControl.appAccess", target.clone()).await?["status"],
        "signed-out"
    );
    let prompt = call("sourceControl.signInStart", target.clone()).await?;
    assert_eq!(prompt["userCode"], "EXAMPLE");
    assert!(!prompt.to_string().contains("fixture-device"));
    let mut other = caller.clone();
    other.session_id = "other".into();
    assert!(
        service
            .dispatch(
                "sourceControl.signInCancel",
                &target,
                &other,
                &shell,
                &settings
            )
            .await
            .is_err()
    );
    call("sourceControl.signInCancel", target.clone()).await?;
    assert!(
        call("sourceControl.signInWait", target.clone())
            .await
            .is_err()
    );
    call("sourceControl.signInStart", target.clone()).await?;
    assert_eq!(
        call("sourceControl.signInWait", target.clone()).await?,
        json!({"account":"tester"})
    );
    let reopened = Arc::new(SettingsStore::open(&home));
    assert!(!reopened.snapshot().to_string().contains("fixture-github"));
    let WsRpcOutcome::Unary(access) = service
        .dispatch(
            "sourceControl.appAccess",
            &target,
            &caller,
            &shell,
            &reopened,
        )
        .await?
    else {
        return Err(invalid().into());
    };
    assert_eq!(access["status"], "covered");
    assert_eq!(
        call(
            "issueTrackers.connect",
            json!({"tracker":"linear","token":"fixture-linear"})
        )
        .await?["account"],
        "Tester"
    );
    assert!(
        call(
            "issueTrackers.connect",
            json!({"tracker":"linear","token":"refused"})
        )
        .await
        .is_err()
    );
    call(
        "issueTrackers.bindProject",
        json!({"projectId":"p","binding":{"tracker":"linear","scope":"TEAM"}}),
    )
    .await?;
    let list = call("issueTrackers.list", json!({})).await?;
    assert_eq!(list["bindings"]["p"]["scope"], "TEAM");
    assert_eq!(list["trackers"][0]["account"], "Tester");
    assert!(!list.to_string().contains("fixture-linear"));
    call(
        "issueTrackers.connect",
        json!({"tracker":"linear","token":null}),
    )
    .await?;
    let list = call("issueTrackers.list", json!({})).await?;
    assert_eq!(list["bindings"], json!({}));
    assert_eq!(list["trackers"][0]["connected"], false);
    task.abort();
    drop(shell);
    std::fs::remove_dir_all(home)?;
    Ok(())
}
