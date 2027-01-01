use std::collections::BTreeSet;

use crate::ws_rpc::DefaultWsRpcDispatcher;
use coop_mcp::{McpCapability, McpClientScope, McpProfileTier, McpThreadScope};
use coop_sqlite::SqliteKernel;

use super::*;

#[path = "model_tests.rs"]
mod model_tests;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct Fixture(std::path::PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fixture() -> TestResult<(Fixture, Services, McpInvocationScope)> {
    let home = std::env::temp_dir().join(format!("mcp-thread-{}", random_hex(12)));
    std::fs::create_dir_all(&home)?;
    let fixture = Fixture(home.clone());
    let db = Arc::new(SqliteKernel::open(&home.join("test.sqlite"))?);
    let shell = Arc::new(ShellStore::new(db, home.clone()));
    shell.allow_unattached_runs();
    shell.mutate_project(
        &json!({"type":"project.create","projectId":"p","title":"Test","workspaceRoot":home}),
    )?;
    shell.dispatch_command(
        &json!({"type":"thread.create","threadId":"t","commandId":"create","projectId":"p",
        "title":"Test","runtimeMode":"auto"}),
    )?;
    let services = Services {
        env: "local".into(),
        shell: Some(shell),
        dispatcher: Arc::new(DefaultWsRpcDispatcher),
        attachments: None,
        expert: Default::default(),
        guides: Default::default(),
        diet: Default::default(),
        device_hub: Default::default(),
        owners: Default::default(),
    };
    let scope = McpInvocationScope {
        environment_id: "local".into(),
        request_namespace: "session-one".into(),
        thread: None,
        client: Some(McpClientScope {
            subject: "client".into(),
            scopes: vec![
                "orchestration:read".into(),
                "orchestration:operate".into(),
                "settings:write".into(),
            ],
            linked: false,
            link_expires_at: None,
            narrowed_runtime_mode: Some("full-access".into()),
            narrowed_interaction_mode: Some("default".into()),
            sender_thread: None,
        }),
        capabilities: BTreeSet::from([McpCapability::Orchestration, McpCapability::Worktree]),
        linked_environments: false,
        forge_available: false,
        issued_at_ms: 0,
    };
    Ok((fixture, services, scope))
}

#[tokio::test]
async fn batch_resolves_custom_instance_driver_and_drops_previous_variant() -> TestResult {
    let (dir, services, mut scope) = fixture()?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    std::fs::create_dir_all(dir.0.join("userdata"))?;
    std::fs::write(
        dir.0.join("userdata/settings.json"),
        json!({"providerInstances":{"local_open":{"driver":"opencode","enabled":true}}}).to_string(),
    )?;
    shell.launch_thread(&json!({
        "threadId":"custom","commandId":"custom-launch","projectId":"p","title":"Parent",
        "runtimeMode":"auto","initialMessage":{"text":"Start","attachments":[]},
        "modelSelection":{"instanceId":"local_open","model":"old","options":[{"id":"variant","value":"low"}]}
    }))?;
    scope.client = None;
    scope.thread = Some(McpThreadScope {
        thread_id: "custom".into(),
        provider_instance_id: "local_open".into(),
        provider_session_id: "session".into(),
        subagent: false,
        profile_tier: McpProfileTier::SmartTiered,
        prewarmed_groups: vec![],
        read_only: false,
    });
    let batch = |driver: &str| json!({"threads":[{"title":"Next","target":{
        "providerInstanceId":"local_open","driverKind":driver,"model":"opencode/mimo-v2.6-flash-free"
    }}]});
    let result = invoke(&services, &scope, "create_threads", batch("opencode")).await?;
    let child = thread(shell, field(&result["threads"][0], "threadId")?)?;
    assert_eq!(child["modelSelection"], json!({
        "instanceId":"local_open","model":"opencode/mimo-v2.6-flash-free","options":[]
    }));
    assert!(invoke(&services, &scope, "create_threads", batch("local_open")).await.is_err());
    Ok(())
}

async fn invoke(
    services: &Services,
    scope: &McpInvocationScope,
    name: &str,
    args: Value,
) -> ResultValue {
    call(services, scope, name, &args)
        .await
        .ok_or_else(denied)?
}

#[tokio::test]
async fn handoff_creates_and_binds_a_real_checkout() -> TestResult {
    let (dir, services, mut scope) = fixture()?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    refs::git(&dir.0, &["init", "-b", "main"]).await?;
    refs::git(
        &dir.0,
        &[
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "user.name=Test",
            "commit",
            "--no-gpg-sign",
            "--allow-empty",
            "-m",
            "initial",
        ],
    )
    .await?;
    shell.launch_thread(
        &json!({"threadId":"task","commandId":"task","projectId":"p","title":"Test",
        "runtimeMode":"full-access","initialMessage":{"text":"go","attachments":[]}}),
    )?;
    scope.client = None;
    scope.thread = Some(McpThreadScope {
        thread_id: "task".into(),
        provider_instance_id: "codex".into(),
        provider_session_id: "session".into(),
        subagent: false,
        profile_tier: McpProfileTier::SmartTiered,
        prewarmed_groups: vec![],
        read_only: false,
    });
    let input = json!({"branch":"topic","startFromOrigin":false,"runSetupScript":false});
    let moved = invoke(&services, &scope, "coop_worktree_handoff", input.clone()).await?;
    let path = std::path::Path::new(field(&moved, "worktreePath")?);
    assert!(path.join(".git").is_file());
    assert_eq!(
        refs::git(path, &["symbolic-ref", "--short", "HEAD"])
            .await?
            .trim(),
        "topic"
    );
    assert_eq!(
        thread(shell, "task")?["worktreePath"],
        moved["worktreePath"]
    );
    assert!(
        invoke(&services, &scope, "coop_worktree_handoff", input)
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn attachment_claim_is_session_bound_and_durable() -> TestResult {
    let (dir, mut services, scope) = fixture()?;
    let store = Arc::new(crate::attachments::AttachmentStore::open(&dir.0)?);
    services.attachments = Some(store.clone());
    let upload = json!({"type":"file","name":"sample.txt","mimeType":"text/plain","sizeBytes":3});
    let pending = services
        .attachment(
            &scope,
            "coop_attachment_prepare_upload",
            &json!({"upload":upload}),
        )
        .await?;
    let token = pending["relativeUrl"]
        .as_str()
        .and_then(|s| s.rsplit('/').next())
        .ok_or("token")?;
    let response = crate::attachments::attachment_upload(
        axum::extract::State(store.clone()),
        axum::extract::Path(token.into()),
        axum::http::HeaderMap::new(),
        axum::body::Body::from("abc"),
    )
    .await;
    assert_eq!(response.status(), 204);
    let mut item = upload;
    item["id"] = pending["attachmentId"].clone();
    let args = json!({"threadId":"t","attachments":[item]});
    let mut other = scope.clone();
    other.request_namespace = "other".into();
    assert!(
        invoke(
            &services,
            &other,
            "coop_thread_send_attachments",
            args.clone()
        )
        .await
        .is_err()
    );
    let sent = invoke(
        &services,
        &scope,
        "coop_thread_send_attachments",
        args.clone(),
    )
    .await?;
    assert!(sent["runId"].is_string());
    assert!(
        invoke(&services, &scope, "coop_thread_send_attachments", args)
            .await
            .is_err()
    );
    let projection = services
        .shell
        .as_ref()
        .ok_or("shell")?
        .thread_projection("t")?;
    let id = projection["messages"][0]["attachments"][0]["id"]
        .as_str()
        .ok_or("id")?;
    assert!(!id.starts_with("pending-"));
    assert_eq!(std::fs::read(store.locate(id).ok_or("asset")?)?, b"abc");
    Ok(())
}

#[tokio::test]
async fn organization_round_trips_and_configuration_respects_scope() -> TestResult {
    let (_fixture, services, mut scope) = fixture()?;
    let shell = services.shell.as_ref().ok_or("missing store")?;
    assert!(
        call(&services, &scope, "coop_thread_read", &json!({}))
            .await
            .is_none()
    );
    let before = shell.current_sequence();
    for bad in [
        json!({"threadId":"t","action":"delete"}),
        json!({"threadId":"t","action":"snooze","snoozedUntil":"tomorrow"}),
        json!({"threadId":"t","action":"archive","environmentId":"elsewhere"}),
    ] {
        assert!(
            invoke(&services, &scope, "coop_thread_organize", bad)
                .await
                .is_err()
        );
    }
    scope.client.as_mut().ok_or("client")?.narrowed_runtime_mode = Some("approval-required".into());
    assert!(
        invoke(
            &services,
            &scope,
            "coop_thread_organize",
            json!({"threadId":"t","action":"settle"})
        )
        .await
        .is_err()
    );
    scope.client.as_mut().ok_or("client")?.narrowed_runtime_mode = Some("auto".into());
    assert!(
        invoke(
            &services,
            &scope,
            "coop_thread_configure",
            json!({"threadId":"t",
        "modelSelection":{"instanceId":"other","model":"test"}})
        )
        .await
        .is_err()
    );
    assert_eq!(shell.current_sequence(), before);
    for (action, key, cleared) in [
        ("pin", "pinnedAt", false),
        ("unpin", "pinnedAt", true),
        ("snooze", "snoozedUntil", false),
        ("unsnooze", "snoozedUntil", true),
        ("settle", "settledAt", false),
        ("unsettle", "settledAt", true),
        ("archive", "archivedAt", false),
        ("unarchive", "archivedAt", true),
    ] {
        let mut args = json!({"threadId":"t","action":action});
        if action == "snooze" {
            args["snoozedUntil"] = json!("2099-01-01T00:00:00.000Z");
        }
        let receipt = invoke(&services, &scope, "coop_thread_organize", args).await?;
        assert_eq!(receipt["sequence"], shell.current_sequence());
        assert_eq!(
            shell.thread_projection("t")?["thread"][key].is_null(),
            cleared,
            "{action}"
        );
    }
    let model = json!({"instanceId":"codex","model":"test-model","options":[{"id":"reasoningEffort","value":"high"}]});
    invoke(
        &services,
        &scope,
        "coop_thread_configure",
        json!({"threadId":"t","modelSelection":model}),
    )
    .await?;
    let read = invoke(
        &services,
        &scope,
        "coop_thread_configure",
        json!({"threadId":"t"}),
    )
    .await?;
    assert_eq!(read["modelSelection"], model);
    assert_eq!(read["runtimeMode"], "auto");
    Ok(())
}

#[tokio::test]
async fn interruption_and_wait_are_bound_to_the_requested_run() -> TestResult {
    let (_fixture, services, scope) = fixture()?;
    let shell = services.shell.as_ref().ok_or("missing store")?;
    let launch =
        json!({"projectId":"p","title":"Second","message":"first","clientRequestId":"launch"});
    let second = invoke(&services, &scope, "coop_thread_launch", launch.clone()).await?;
    assert_eq!(second["status"], "starting");
    assert_eq!(
        invoke(&services, &scope, "coop_thread_launch", launch).await?,
        second
    );
    let send = json!({"threadId":"t","message":"hello","clientRequestId":"same"});
    let run = invoke(&services, &scope, "coop_thread_send", send.clone()).await?;
    assert_eq!(
        invoke(&services, &scope, "coop_thread_send", send).await?,
        run
    );
    let saved = shell.current_sequence();
    for name in ["coop_thread_interrupt", "coop_thread_wait"] {
        assert!(
            invoke(
                &services,
                &scope,
                name,
                json!({"threadId":"t","runId":second["runId"]})
            )
            .await
            .is_err()
        );
    }
    assert_eq!(shell.current_sequence(), saved);
    let selected = json!({"threadId":"t","runId":run["runId"]});
    assert_eq!(
        invoke(&services, &scope, "coop_thread_interrupt", selected.clone()).await?["status"],
        "interrupt_requested"
    );
    let waited = invoke(&services, &scope, "coop_thread_wait", selected.clone()).await?;
    assert_eq!(waited["status"], "interrupted");
    assert_eq!(waited["timedOut"], false);
    let next = invoke(
        &services,
        &scope,
        "coop_thread_send",
        json!({"threadId":"t","message":"next","freshContext":true}),
    )
    .await?;
    assert_eq!(
        invoke(&services, &scope, "coop_thread_interrupt", selected).await?["status"],
        "interrupted"
    );
    assert_eq!(
        runs::active(shell, "t")?.ok_or("missing run")?["id"],
        next["runId"]
    );
    Ok(())
}

#[tokio::test]
async fn live_caller_and_project_ownership_guard_mutations() -> TestResult {
    let (fixture, services, mut scope) = fixture()?;
    let shell = services.shell.as_ref().ok_or("missing store")?;
    let destination = fixture.0.join("projects").join("existing");
    std::fs::create_dir_all(&destination)?;
    let clone = json!({"repository":"owner/example","destinationPath":"existing"});
    let plan = refs::clone_plan(&fixture.0, &clone)?;
    assert_eq!(plan["remoteUrl"], "https://github.com/owner/example.git");
    assert!(
        invoke(&services, &scope, "coop_project_clone", clone)
            .await
            .is_err()
    );
    assert!(destination.is_dir());
    for args in [
        json!({"repository":"owner/example","destinationPath":"../escape"}),
        json!({"remoteUrl":"file:///tmp/repo","destinationPath":"test"}),
        json!({"remoteUrl":"https://github.com/owner/repo?x","destinationPath":"test"}),
    ] {
        assert!(refs::clone_plan(&fixture.0, &args).is_err());
    }
    for id in ["empty", "proj_scratch"] {
        shell.mutate_project(
            &json!({"type":"project.create","projectId":id,"workspaceRoot":fixture.0.join(id)}),
        )?;
    }
    for id in ["proj_scratch", "p"] {
        assert!(
            invoke(
                &services,
                &scope,
                "coop_project_delete",
                json!({"projectId":id})
            )
            .await
            .is_err()
        );
    }
    let deleted = invoke(
        &services,
        &scope,
        "coop_project_delete",
        json!({"projectId":"empty"}),
    )
    .await?;
    assert!(deleted["deletedAt"].is_string());
    assert!(project(shell, "empty").is_err());
    scope.client = None;
    scope.thread = Some(McpThreadScope {
        thread_id: "t".into(),
        provider_session_id: "session".into(),
        provider_instance_id: "codex".into(),
        subagent: false,
        profile_tier: McpProfileTier::SmartTiered,
        prewarmed_groups: vec![],
        read_only: false,
    });
    assert!(
        invoke(&services, &scope, "coop_worktree_status", json!({}))
            .await
            .is_err()
    );
    shell.dispatch_command(&json!({"type":"message.dispatch","commandId":"start","threadId":"t",
        "messageId":"m","text":"hello","attachments":[],"dispatchMode":{"type":"start_immediately"}}))?;
    let status = invoke(&services, &scope, "coop_worktree_status", json!({})).await?;
    assert_eq!(status["attached"], false);
    assert_eq!(status["projectWorkspaceRoot"], json!(fixture.0));
    assert!(
        invoke(
            &services,
            &scope,
            "coop_thread_launch",
            json!({"title":"Escalate","runtimeMode":"full-access"})
        )
        .await
        .is_err()
    );
    let batch = json!({"threads":[{"title":"First"},{"title":"Second","prompt":"Start"}],"clientRequestId":"stable"});
    let first = invoke(&services, &scope, "create_threads", batch.clone()).await?;
    assert_eq!(first["threads"][0]["status"], "idle");
    assert_ne!(
        first["threads"][0]["threadId"],
        first["threads"][1]["threadId"]
    );
    assert!(first["threads"][1]["runId"].is_string());
    assert_eq!(
        invoke(&services, &scope, "create_threads", batch).await?,
        first
    );
    assert!(
        invoke(
            &services,
            &scope,
            "create_threads",
            json!({"threads":[{"runtimeMode":"full-access"}]})
        )
        .await
        .is_err()
    );
    scope.thread.as_mut().ok_or("thread")?.provider_instance_id = "other".into();
    assert!(
        invoke(
            &services,
            &scope,
            "coop_thread_organize",
            json!({"action":"settle"})
        )
        .await
        .is_err()
    );
    assert!(thread(shell, "t")?["settledAt"].is_null());
    Ok(())
}
