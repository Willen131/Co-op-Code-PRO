use super::*;
use crate::{LiveWsRpcConfig, LiveWsRpcDispatcher, ServerMode, ws_rpc::WsRpcDispatcher};
use serde_json::json;

type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;
struct Home(std::path::PathBuf);
impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
#[tokio::test]
async fn context_is_scoped_by_exact_item_and_fork_lineage_even_after_shutdown() -> TestResult {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .ok_or("workspace")?
        .join(".tmp");
    let home = Home(root.join(format!("mcp-app-{:032x}", rand::random::<u128>())));
    std::fs::create_dir_all(&home.0)?;
    let db = Arc::new(SqliteKernel::open(&home.0.join("app.sqlite"))?);
    let item = json!({"id":"app-item","type":"dynamic_tool","threadId":"source","providerThreadId":"provider",
        "toolName":"weather.open","output":{"coopMcpApp":{
            "server":"weather","tool":"open","resourceUri":"ui://weather/app","attachmentId":"snapshot"}}});
    let stored = item.clone();
    db.submit_write(move|tx|{
        for (thread,parent,kind) in [("source","","root"),("fork","source","fork"),("deep","fork","fork"),
            ("child","source","subagent"),("unrelated","unrelated","fork")]{
            let data=json!({"lineage":{"relationshipToParent":kind,"parentThreadId":parent}});
            tx.execute("INSERT INTO orchestration_v2_projection_threads
                (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,updated_at,payload_json)
                VALUES(?1,'project','title','codex','auto','default','now','now',?2)",(thread,data.to_string()))?;
        }
        tx.execute("INSERT INTO orchestration_v2_projection_turn_items
             (turn_item_id,thread_id,provider_thread_id,ordinal,type,status,updated_at,payload_json)
             VALUES('app-item','source','provider',1,'dynamic_tool','completed','now',?1)",[stored.to_string()])?;
        Ok(())
    })?;
    let service = LiveWsRpcDispatcher::new(
        LiveWsRpcConfig {
            environment_id: "local".into(),
            home_dir: home.0.clone(),
            cwd: home.0.to_string_lossy().into_owned(),
            server_mode: ServerMode::Web,
            bind_host: "127.0.0.1".into(),
            cookie_name: "test".into(),
        },
        db.clone(),
        Default::default(),
    );
    let mut session = AuthenticatedSession {
        session_id: "sid".into(),
        subject: "local".into(),
        scopes: vec!["orchestration:read".into()],
        method: "test".into(),
        jkt: None,
        is_mobile_access: false,
        is_mcp_client: false,
        expires_at: i64::MAX,
        renewable: false,
    };
    let method = "mcpApps.updateModelContext";
    let mut payload = json!({"threadId":"source","itemId":"app-item","conversationThreadId":"deep","server":"other",
        "content":[{"type":"text","text":"  keep whitespace  "}],"structuredContent":{"city":"SG"}});
    for method in ["mcpApps.callTool", method] {
        assert!(matches!(
            service.dispatch(method, payload.clone(), &session).await,
            Err(GatewayError::MissingScope { scope: "orchestration:operate", .. })
        ));
    }
    session.scopes.push("orchestration:operate".into());
    for method in [
        "mcpApps.callTool",
        "mcpApps.toolInfo",
        "mcpApps.readResource",
    ] {
        let result = service.dispatch(method, payload.clone(), &session).await;
        assert!(
            matches!(result,Err(GatewayError::BadRequest{reason}) if reason=="session-stopped")
        );
    }
    for (key, wrong) in [
        ("conversationThreadId", "unrelated"),
        ("conversationThreadId", "child"),
        ("itemId", "missing"),
        ("threadId", "fork"),
    ] {
        let mut bad = payload.clone();
        bad[key] = json!(wrong);
        assert!(
            matches!(service.dispatch(method,bad,&session).await,Err(GatewayError::BadRequest{reason}) if reason=="not-an-app")
        );
    }
    assert!(matches!(
        service.dispatch(method, payload.clone(), &session).await?,
        WsRpcOutcome::UnaryVoid
    ));
    let read = || {
        db.read(|conn| {
            Ok(conn
                .query_row(
                    "SELECT text FROM mcp_app_model_context
        WHERE thread_id='deep' AND item_id='app-item' AND server='weather' AND tool='open'",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .optional()?)
        })
    };
    assert_eq!(
        read()?.as_deref(),
        Some("  keep whitespace  \n{\"city\":\"SG\"}")
    );
    payload
        .as_object_mut()
        .ok_or("payload")?
        .remove("structuredContent");
    payload["content"] = json!([{"type":"text","text":"replacement"}]);
    service.dispatch(method, payload.clone(), &session).await?;
    for block in [
        json!({"type":"image","data":"invalid"}),
        json!({"type":"text","text":"密".repeat(5500)}),
    ] {
        payload["content"] = json!([block]);
        assert!(
            service
                .dispatch(method, payload.clone(), &session)
                .await
                .is_err()
        );
        assert_eq!(read()?.as_deref(), Some("replacement"));
    }
    payload["content"] = json!([]);
    service.dispatch(method, payload, &session).await?;
    assert_eq!(read()?, None);
    let mut forged = item;
    forged["output"]["coopMcpApp"]["server"] = json!("another");
    assert!(reference(&forged, "source", "app-item", "provider").is_none());
    Ok(())
}
