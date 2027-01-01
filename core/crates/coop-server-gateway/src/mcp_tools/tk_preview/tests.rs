use super::*;
use crate::{LiveWsRpcConfig, LiveWsRpcDispatcher, ServerMode};
use coop_mcp::{McpProfileTier, McpThreadScope};
use coop_server_runtime::coop_pty::PtySessionPool;
use coop_sqlite::SqliteKernel;
use std::path::PathBuf;

struct Root(PathBuf);
impl Drop for Root {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn live_session_browser_access_is_scoped_and_revocable()
-> Result<(), Box<dyn std::error::Error>> {
    let home = Root(std::env::temp_dir().join(crate::random_hex(12)));
    std::fs::create_dir(&home.0)?;
    let db = Arc::new(SqliteKernel::open(&home.0.join("db.sqlite"))?);
    let dispatcher = Arc::new(LiveWsRpcDispatcher::new(
        LiveWsRpcConfig {
            environment_id: "local".into(),
            home_dir: home.0.clone(),
            cwd: home.0.to_string_lossy().into_owned(),
            server_mode: ServerMode::Web,
            bind_host: "127.0.0.1".into(),
            cookie_name: "test".into(),
        },
        db,
        PtySessionPool::default(),
    ));
    let shell = dispatcher.shell_store();
    shell.allow_unattached_runs();
    shell.mutate_project(
        &json!({"type":"project.create","projectId":"p","title":"Test","workspaceRoot":home.0}),
    )?;
    shell.launch_thread(&json!({"threadId":"t","commandId":"new","projectId":"p","title":"Test","runtimeMode":"full-access","initialMessage":{"text":"hello","attachments":[]}}))?;
    let settings = dispatcher.settings_store();
    let services = Services {
        env: "local".into(),
        shell: Some(shell),
        dispatcher,
        attachments: None,
        expert: Default::default(),
        guides: Default::default(),
        diet: Default::default(),
        device_hub: None,
        owners: Default::default(),
    };
    let mut scope = McpInvocationScope {
        environment_id: "local".into(),
        request_namespace: "owner".into(),
        client: None,
        thread: Some(McpThreadScope {
            thread_id: "t".into(),
            provider_instance_id: "codex".into(),
            provider_session_id: "owner".into(),
            profile_tier: McpProfileTier::SmartTiered,
            subagent: false,
            prewarmed_groups: vec![],
            read_only: false,
        }),
        capabilities: [McpCapability::Orchestration].into(),
        linked_environments: false,
        forge_available: false,
        issued_at_ms: 0,
    };
    assert!(
        invoke(&services, &scope, "preview_open", &json!({}))
            .await
            .is_err()
    );
    scope.capabilities.insert(McpCapability::Preview);
    let html = json!({"html":"<b>Test</b>","title":"Example","height":180});
    let rendered = invoke(&services, &scope, "html_render", &html).await?;
    assert!(
        rendered["htmlRender"]["attachmentId"]
            .as_str()
            .is_some_and(|v| v.starts_with("t-"))
    );
    settings.apply_patch(&json!({"enableAgentBrowserAccess":false}))?;
    assert!(
        invoke(&services, &scope, "coop_preview_list", &json!({}))
            .await
            .is_err()
    );
    settings.apply_patch(&json!({"enableAgentBrowserAccess":true}))?;
    assert_eq!(
        invoke(&services, &scope, "coop_preview_list", &json!({})).await?["sessions"],
        json!([])
    );
    if std::env::var_os("COOP_TEST_PREVIEW_RUNTIME").is_some() {
        let preview = invoke(
            &services,
            &scope,
            "html_preview",
            &json!({"html":html["html"]}),
        )
        .await?;
        assert_eq!(preview["screenshot"]["mimeType"], "image/png");
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let url = format!("http://{}/", listener.local_addr()?);
        let app = axum::Router::new().route(
            "/",
            axum::routing::get(|| async {
                axum::response::Html(
                    "<button onclick=\"this.textContent='Changed'\">Click</button>",
                )
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let tab = invoke(&services, &scope, "preview_open", &json!({})).await?;
        let id = &tab["tabId"];
        let mut other = scope.clone();
        other.thread.as_mut().ok_or("no owner")?.provider_session_id = "other".into();
        assert!(
            invoke(
                &services,
                &other,
                "preview_evaluate",
                &json!({"tabId":id,"expression":"1"})
            )
            .await
            .is_err()
        );
        invoke(&services, &scope, "preview_navigate", &json!({"url":url})).await?;
        invoke(
            &services,
            &scope,
            "preview_resize",
            &json!({"mode":"freeform","width":540,"height":360}),
        )
        .await?;
        invoke(
            &services,
            &scope,
            "preview_set_appearance",
            &json!({"colorScheme":"dark"}),
        )
        .await?;
        invoke(&services, &scope, "preview_recording_start", &json!({})).await?;
        invoke(
            &services,
            &scope,
            "preview_act",
            &json!({"action":"click","selector":"button"}),
        )
        .await?;
        invoke(
            &services,
            &scope,
            "preview_wait_for",
            &json!({"text":"Changed"}),
        )
        .await?;
        let result = invoke(
            &services,
            &scope,
            "preview_evaluate",
            &json!({"expression":"document.body.innerText"}),
        )
        .await?;
        assert_eq!(result["value"], "Changed");
        let snapshot = invoke(
            &services,
            &scope,
            "preview_snapshot",
            &json!({"includeImage":true,"save":true}),
        )
        .await?;
        assert_eq!(snapshot["screenshot"]["width"], 540);
        assert!(
            std::path::Path::new(snapshot["screenshotPath"].as_str().ok_or("image")?).is_file()
        );
        let artifact = invoke(&services, &scope, "preview_recording_stop", &json!({})).await?;
        assert!(std::path::Path::new(artifact["path"].as_str().ok_or("video")?).is_file());
        let tab = settings
            .preview
            .find("t", id.as_str().ok_or("tab")?)
            .ok_or("closed")?;
        let mut events = tab.events.subscribe();
        invoke(
            &services,
            &scope,
            "preview_evaluate",
            &json!({"expression":"setTimeout(()=>alert('hello'),0); null"}),
        )
        .await?;
        assert_eq!(events.recv().await?["type"], "dialog");
        assert_eq!(
            invoke(&services, &scope, "preview_status", &json!({})).await?["dialog"]["message"],
            "hello"
        );
        invoke(&services, &scope, "preview_dialog", &json!({"accept":true})).await?;
        invoke(
            &services,
            &scope,
            "coop_preview_close",
            &json!({"tabId":id}),
        )
        .await?;
        assert_eq!(
            invoke(&services, &scope, "coop_preview_list", &json!({})).await?["sessions"],
            json!([])
        );
        eprintln!("sandbox Chromium passed 16 browser and HTML MCP handlers");
        server.abort();
        let _ = server.await;
    }
    Ok(())
}
