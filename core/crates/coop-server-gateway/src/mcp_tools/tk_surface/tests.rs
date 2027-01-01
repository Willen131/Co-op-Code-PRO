use super::*;
use crate::{LiveWsRpcConfig, LiveWsRpcDispatcher};
use coop_mcp::{McpClientScope, McpProfileTier};
use coop_server_runtime::coop_pty::PtySessionPool;
use coop_sqlite::SqliteKernel;
use std::{fs, path::PathBuf};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct Home(PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture() -> TestResult<(Home, Arc<Services>, McpInvocationScope)> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../.tmp")
        .join(format!("mcp-surface-{}", crate::random_hex(12)));
    fs::create_dir_all(&path)?;
    let home = Home(path);
    let db = Arc::new(SqliteKernel::open(&home.0.join("test.sqlite"))?);
    let env = String::from("local");
    let dispatcher = Arc::new(LiveWsRpcDispatcher::new(
        LiveWsRpcConfig {
            environment_id: env.clone(),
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
    let services = Arc::new(Services {
        env: env.clone(),
        shell: Some(shell),
        dispatcher,
        attachments: None,
        expert: Default::default(),
        guides: Default::default(),
        diet: Default::default(),
        device_hub: Default::default(),
        owners: Default::default(),
    });
    let scope = McpInvocationScope {
        environment_id: env,
        request_namespace: "test".into(),
        client: Some(McpClientScope {
            subject: "user".into(),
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
        thread: None,
        capabilities: [McpCapability::Orchestration].into(),
        linked_environments: false,
        forge_available: false,
        issued_at_ms: 0,
    };
    Ok((home, services, scope))
}

#[tokio::test]
async fn usage_credentials_and_monitor_stream_are_scoped_and_redacted() -> TestResult {
    let (home, services, _scope) = fixture()?;
    services
        .dispatcher
        .settings()
        .ok_or("settings")?
        .apply_patch(&json!({"usageMonitoring":{"api":{"deepseek":true}}}))?;
    let mut user = crate::AuthenticatedSession {
        session_id: "s".into(),
        subject: "s".into(),
        scopes: vec!["orchestration:read".into()],
        method: "browser-session-cookie".into(),
        jkt: None,
        is_mobile_access: false,
        is_mcp_client: false,
        expires_at: i64::MAX,
        renewable: false,
    };
    let set = json!({"provider":"deepseek","key":"synthetic-only"});
    assert!(
        services
            .dispatcher
            .dispatch("server.setUsageMonitorCredential", set.clone(), &user)
            .await
            .is_err()
    );
    assert!(
        services
            .dispatcher
            .dispatch("server.usageMonitor", json!({}), &user)
            .await
            .is_err()
    );
    user.scopes.push("diagnostics:read".into());
    let crate::WsRpcOutcome::LiveStream {
        initial_chunks,
        mut rx,
        ..
    } = services
        .dispatcher
        .dispatch("server.usageMonitor", json!({}), &user)
        .await?
    else {
        return Err("expected stream".into());
    };
    assert_eq!(initial_chunks[0][0]["status"], "ready");
    user.scopes.push("providers:manage".into());
    services
        .dispatcher
        .dispatch("server.refreshUsageMonitor", json!({"tier":"api"}), &user)
        .await?;
    assert_eq!(
        rx.recv().await.ok_or("missing snapshot")?[0]["status"],
        "missingKey"
    );
    services
        .dispatcher
        .dispatch("server.setUsageMonitorCredential", set, &user)
        .await?;
    let changed = rx.recv().await.ok_or("no credential update")?;
    assert!(!changed.to_string().contains("synthetic-only"));
    assert!(
        home.0
            .join("userdata/secrets/usage-monitor-deepseek.bin")
            .is_file()
    );
    services
        .dispatcher
        .dispatch("server.clearUsageMonitor", json!({}), &user)
        .await?;
    assert_eq!(
        rx.recv().await.ok_or("missing clear")?[0]["status"],
        "disabled"
    );
    assert!(
        !home
            .0
            .join("userdata/secrets/usage-monitor-deepseek.bin")
            .exists()
    );
    Ok(())
}

#[tokio::test]
async fn peer_links_hide_secrets_and_unlink_only_the_selected_environment() -> TestResult {
    let (home, services, mut scope) = fixture()?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    let settings = services.dispatcher.settings().ok_or("settings")?;
    let name = "peer-link-0123456789abcdef0123456789abcdef";
    let secrets = coop_server_runtime::ServerSecretStore::new(home.0.join("userdata/secrets"))?;
    secrets.set(name, b"fixture")?;
    shell.sqlite().submit_write(move|tx|{
        tx.execute("INSERT INTO peer_environment_links(environment_id,secret_name,label,urls_json,access,linked_at,expires_at,fenced)
             VALUES('other',?,'Peer','[]','approval-required','2000-01-01T00:00:00Z','2001-01-01T00:00:00Z',1)",[name])?;
        Ok(())
    })?;
    assert!(
        peers::call(&services, &scope, "coop_environment_links", &json!({}))
            .await
            .is_err()
    );
    settings.apply_patch(&json!({"linkedEnvironmentsEnabled":true}))?;
    scope.linked_environments = true;
    let rendered = peers::call(&services, &scope, "coop_environment_links", &json!({})).await?;
    assert_eq!(rendered["links"][0]["status"], "expired");
    assert!(!rendered.to_string().contains(name));
    for removed in [true, false] {
        assert_eq!(
            peers::call(
                &services,
                &scope,
                "coop_environment_unlink",
                &json!({"environmentId":"other"})
            )
            .await?["removed"],
            removed
        );
    }
    assert!(secrets.get(name)?.is_none());
    shell.mutate_project(
        &json!({"type":"project.create","projectId":"p","title":"Test","workspaceRoot":home.0}),
    )?;
    shell.launch_thread(
        &json!({"threadId":"t","commandId":"create","projectId":"p","title":"Caller",
        "runtimeMode":"full-access","initialMessage":{"text":"hello","attachments":[]}}),
    )?;
    scope.client = None;
    scope.thread = Some(McpThreadScope {
        thread_id: "t".into(),
        provider_instance_id: "codex".into(),
        provider_session_id: "test".into(),
        subagent: false,
        profile_tier: McpProfileTier::SmartTiered,
        prewarmed_groups: vec![],
        read_only: false,
    });
    let request = json!({"hint":"target","clientRequestId":"first"});
    let ask = peers::call(&services, &scope, "coop_environment_link", &request).await?;
    assert_eq!(ask["status"], "pending");
    let again = peers::call(&services, &scope, "coop_environment_link", &request).await?;
    assert_eq!(ask, again);
    let card = shell.turn_item("t", ask["turnItemId"].as_str().ok_or("turn item")?)?;
    assert_eq!(card["item"]["type"], "link_request");
    assert_eq!(card["item"]["hint"], "target");
    let answer = json!({"threadId":"t","turnItemId":ask["turnItemId"],"answer":{"type":"decline"}});
    let user = crate::AuthenticatedSession {
        session_id: "s".into(),
        subject: "s".into(),
        scopes: vec!["access:write".into()],
        method: "browser-session-cookie".into(),
        jkt: None,
        is_mobile_access: false,
        is_mcp_client: false,
        expires_at: i64::MAX,
        renewable: false,
    };
    services
        .dispatcher
        .dispatch("peerLinks.answerRequest", answer.clone(), &user)
        .await?;
    assert!(
        services
            .dispatcher
            .dispatch("peerLinks.answerRequest", answer, &user)
            .await
            .is_err()
    );
    let item = shell.turn_item("t", ask["turnItemId"].as_str().ok_or("turn item")?)?;
    assert_eq!(item["item"]["linkStatus"], "declined");
    Ok(())
}

#[tokio::test]
async fn scheduled_mcp_mutates_durable_definitions_and_checks_limits() -> TestResult {
    let (home, services, mut scope) = fixture()?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    use crate::scheduled::worktree::git;
    git(&home.0, &["init", "-b", "main"]).await?;
    git(
        &home.0,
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
    shell.mutate_project(
        &json!({"type":"project.create","projectId":"p","title":"Test","workspaceRoot":home.0,
            "scripts":[{"command":"echo scheduled > initialized","runOnWorktreeCreate":true}]}),
    )?;
    let save = json!({"projectId":"p","prompt":"Check this","clientRequestId":"retry","schedule":{"type":"interval","everyMs":60000}});
    let call = super::super::tk_thread_project::call;
    let saved = call(&services, &scope, "schedule_task", &save)
        .await
        .ok_or("missing tool")??;
    assert_eq!(
        call(&services, &scope, "schedule_task", &save)
            .await
            .ok_or("missing tool")??,
        saved
    );
    let mut edit = json!({"scheduledTaskId":saved["scheduledTaskId"],"enabled":false});
    let updated = call(&services, &scope, "schedule_task", &edit)
        .await
        .ok_or("missing tool")??;
    assert_eq!(updated["title"], "Check this");
    assert_eq!(updated["enabled"], false);
    assert_eq!(updated["prompt"], "Check this");
    let run = call(
        &services,
        &scope,
        "run_scheduled_task_now",
        &json!({"taskId":saved["scheduledTaskId"]}),
    )
    .await
    .ok_or("run tool")??;
    assert_eq!(run["lastRunStatus"], "succeeded", "{run}");
    assert_eq!(run["runCount"], 1);
    let created = shell.thread_projection(run["threadId"].as_str().ok_or("run target")?)?;
    let tree = PathBuf::from(
        created["thread"]["worktreePath"]
            .as_str()
            .ok_or("worktree")?,
    );
    assert!(tree.join(".git").is_file());
    assert_eq!(std::fs::read_to_string(tree.join("initialized"))?.trim(), "scheduled");
    assert_eq!(created["messages"][0]["text"], "Check this");
    edit.as_object_mut().ok_or("edit")?.remove("enabled");
    scope.client.as_mut().ok_or("client")?.narrowed_runtime_mode = Some("auto".into());
    assert!(
        call(&services, &scope, "delete_scheduled_task", &edit)
            .await
            .ok_or("tool")?
            .is_err()
    );
    scope.client.as_mut().ok_or("client")?.narrowed_runtime_mode = Some("full-access".into());
    assert_eq!(
        call(&services, &scope, "delete_scheduled_task", &edit)
            .await
            .ok_or("tool")??["deleted"],
        true
    );
    Ok(())
}

#[tokio::test]
async fn environment_only_persists_permitted_fields_and_projects_public_preferences() -> TestResult
{
    let (home, services, mut scope) = fixture()?;
    let instructions = "🧭".repeat(4001);
    let result = invoke(
        &services,
        &scope,
        ENV_UPDATE,
        &json!({
            "environmentId":"local","defaultThreadEnvMode":"worktree",
            "backgroundActivity":{"profile":"performance"},
            "sourceControlWritingStyle":{"mode":"custom","customInstructions":instructions}
        }),
    )
    .await?;
    assert_eq!(
        result["sourceControlWritingStyle"]["customInstructions"],
        "🧭".repeat(4000)
    );
    assert_eq!(result["sourceControlWritingStyle"]["truncated"], true);
    assert_eq!(
        result["sourceControlWritingStyle"]["followChangeRequestTemplates"],
        true
    );
    assert_eq!(
        result["backgroundActivity"],
        json!({"profile":"performance"})
    );
    assert_eq!(result["defaultThreadEnvMode"], "worktree");
    let read = invoke(&services, &scope, ENV_READ, &json!({})).await?;
    assert_eq!(read["preferences"], result);
    assert_eq!(read["environmentId"], "local");
    assert!(read["preferences"].get("providerInstances").is_none());
    let stored = SettingsStore::open(&home.0).snapshot();
    assert!(stored.get("environmentId").is_none());
    assert_eq!(
        stored["sourceControlWritingStyle"]["customInstructions"],
        instructions
    );
    for input in [
        json!({"environmentId":"other","defaultThreadEnvMode":"local"}),
        json!({"defaultRuntimeMode":"auto"}),
        json!({"sourceControlWritingStyle":{"token":"bad"}}),
        json!({"backgroundActivity":{"profile":"custom"}}),
        json!({"backgroundActivity":{"profile":"balanced","overrides":{}}}),
    ] {
        assert!(invoke(&services, &scope, ENV_UPDATE, &input).await.is_err());
    }
    assert_eq!(SettingsStore::open(&home.0).snapshot(), stored);
    let cleared = invoke(
        &services,
        &scope,
        ENV_UPDATE,
        &json!({
            "defaultThreadEnvMode":null,"sourceControlWritingStyle":{"customInstructions":""}
        }),
    )
    .await?;
    assert!(cleared.get("defaultThreadEnvMode").is_none());
    assert_eq!(cleared["sourceControlWritingStyle"]["mode"], "custom");
    assert_eq!(
        cleared["sourceControlWritingStyle"]["customInstructions"],
        ""
    );
    scope.capabilities.clear();
    assert!(
        invoke(&services, &scope, ENV_READ, &json!({}))
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn builtin_theme_round_trip_requires_unlinked_full_access_and_keeps_appearance() -> TestResult
{
    let (home, services, mut scope) = fixture()?;
    let choice = json!({"themeId":"grove","appearance":"dark"});
    for invalid in [
        json!({}),
        json!({"themeId":"unknown"}),
        json!({"themeId":"grove","theme":{}}),
    ] {
        assert!(
            invoke(&services, &scope, THEME_SET, &invalid)
                .await
                .is_err()
        );
    }
    for (linked, mode) in [(true, "full-access"), (false, "auto")] {
        let client = scope.client.as_mut().ok_or("client")?;
        client.linked = linked;
        client.narrowed_runtime_mode = Some(mode.into());
        assert!(invoke(&services, &scope, THEME_SET, &choice).await.is_err());
    }
    scope.client.as_mut().ok_or("client")?.narrowed_runtime_mode = Some("full-access".into());
    let mut restricted = scope.clone();
    restricted
        .client
        .as_mut()
        .ok_or("client")?
        .scopes
        .retain(|s| s != "settings:write");
    assert!(
        invoke(&services, &restricted, THEME_SET, &choice)
            .await
            .is_err()
    );
    restricted = scope.clone();
    restricted
        .client
        .as_mut()
        .ok_or("client")?
        .narrowed_interaction_mode = Some("plan".into());
    assert!(
        invoke(&services, &restricted, THEME_SET, &choice)
            .await
            .is_err()
    );
    assert_eq!(
        invoke(&services, &scope, THEME_READ, &json!({})).await?["current"],
        ""
    );
    assert_eq!(
        invoke(&services, &scope, THEME_SET, &choice).await?,
        json!({"themeId":"grove","appearance":"dark","published":false})
    );
    assert_eq!(
        invoke(&services, &scope, THEME_READ, &json!({})).await?["current"],
        "grove"
    );
    let saved = SettingsStore::open(&home.0).snapshot();
    assert_ne!(saved["defaultThemeSetAt"], "");
    assert_eq!(saved["defaultAppearanceSetAt"], saved["defaultThemeSetAt"]);
    invoke(
        &services,
        &scope,
        THEME_SET,
        &json!({"themeId":"coop-code"}),
    )
    .await?;
    let reset = SettingsStore::open(&home.0).snapshot();
    assert_eq!(reset["defaultTheme"], "");
    assert_eq!(reset["defaultAppearance"], "dark");
    assert_eq!(
        reset["defaultAppearanceSetAt"],
        saved["defaultAppearanceSetAt"]
    );
    Ok(())
}

#[tokio::test]
async fn thread_access_tracks_provider_ownership_and_current_turn() -> TestResult {
    let (_home, services, mut scope) = fixture()?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    shell.sqlite().submit_write(|tx| {
        tx.execute_batch(r#"
            INSERT INTO orchestration_v2_projection_threads
              (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,updated_at,payload_json)
              VALUES ('t','p','title','codex','full-access','default','0','0','{}');
            INSERT INTO orchestration_v2_projection_runs
              (run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
              VALUES ('r','t',1,'codex','running','0','{"id":"r","status":"running"}');
        "#)?;
        Ok(())
    })?;
    scope.client = None;
    scope.thread = Some(McpThreadScope {
        thread_id: "t".into(),
        provider_session_id: "session".into(),
        provider_instance_id: "other".into(),
        subagent: false,
        profile_tier: McpProfileTier::FullEager,
        prewarmed_groups: vec![],
        read_only: false,
    });
    assert!(
        invoke(&services, &scope, ENV_READ, &json!({}))
            .await
            .is_err()
    );
    scope.thread.as_mut().ok_or("thread")?.provider_instance_id = "codex".into();
    let patch = json!({"enableProviderUpdateChecks":true});
    assert_eq!(
        invoke(&services, &scope, ENV_UPDATE, &patch).await?["enableProviderUpdateChecks"],
        true
    );
    shell.sqlite().submit_write(|tx| {
        tx.execute(
            "UPDATE orchestration_v2_projection_runs SET status='completed',completed_at='1' WHERE run_id='r'",
            [],
        )?;
        Ok(())
    })?;
    assert!(
        invoke(
            &services,
            &scope,
            ENV_UPDATE,
            &json!({"enableProviderUpdateChecks":false})
        )
        .await
        .is_err()
    );
    assert_eq!(
        invoke(&services, &scope, ENV_READ, &json!({})).await?["preferences"]["enableProviderUpdateChecks"],
        true
    );
    for name in [
        "device_list",
        "coop_preview_list",
        "preview_open",
        "html_render",
        "coop_project_list",
    ] {
        assert!(call(&services, &scope, name, &json!({})).await.is_none());
    }
    Ok(())
}
