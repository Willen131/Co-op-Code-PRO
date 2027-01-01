//! A delayed setup callback must not restore a configuration disabled by WebSocket RPC.
use super::*;

struct Home(PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn changed_model_inventory_pushes_latest_instance_on_existing_stream()
-> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::temp_dir().join(format!("coop-catalog-{}", crate::random_hex(12)));
    std::fs::create_dir(&path)?;
    let home = Home(path);
    let config = LiveWsRpcConfig {
        environment_id: "local".into(),
        home_dir: home.0.clone(),
        cwd: home.0.to_string_lossy().into_owned(),
        server_mode: ServerMode::Desktop,
        bind_host: "127.0.0.1".into(),
        cookie_name: "catalog".into(),
    };
    let settings = Arc::new(SettingsStore::open(&home.0));
    let (config_tx, _) = broadcast::channel(4);
    let (changes, catalog) = tokio::sync::watch::channel(());
    let WsRpcOutcome::LiveStream { mut rx, .. } = handle_subscribe_server_config_parts(
        &config, &settings, &config_tx, catalog, &json!({}),
    ) else {
        return Err("missing config stream".into());
    };
    settings.apply_patch(&json!({"providerInstances":{
        "work":{"driver":"antigravity","enabled":false}
    }}))?;
    changes.send(())?;
    let event = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await?.ok_or("stream ended before catalog refresh")?;
    assert_eq!(event["type"], "providerStatuses");
    let providers = event["payload"]["providers"].as_array().ok_or("missing providers")?;
    assert!(providers.iter().any(|p| p["instanceId"] == "work" && p["driver"] == "antigravity"));
    drop(rx);
    tokio::time::timeout(std::time::Duration::from_secs(1), changes.closed()).await?;
    Ok(())
}

#[tokio::test]
async fn delayed_provider_refresh_observes_the_last_settings_commit()
-> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::temp_dir().join(format!("coop-refresh-{}", crate::random_hex(12)));
    std::fs::create_dir(&path)?;
    let home = Home(path);
    let data = home.0.join("userdata");
    std::fs::create_dir(&data)?;
    let mut entries = json!({});
    for driver in coop_server_runtime::built_in_provider_drivers() {
        let kind = driver.metadata().driver_kind;
        entries[kind] = json!({"driver":kind, "enabled":false});
    }
    entries["work"] = json!({
        "driver":"codex", "enabled":true, "config":{"binaryPath":std::env::current_exe()?}
    });
    std::fs::write(
        data.join("settings.json"),
        serde_json::to_vec(&json!({"providerInstances":&entries}))?,
    )?;
    let sqlite = Arc::new(SqliteKernel::open(&data.join("statev2.sqlite"))?);
    let live = LiveWsRpcDispatcher::new(
        LiveWsRpcConfig {
            environment_id: "local".into(),
            home_dir: home.0.clone(),
            cwd: home.0.to_string_lossy().into_owned(),
            server_mode: ServerMode::Desktop,
            bind_host: "127.0.0.1".into(),
            cookie_name: "refresh".into(),
        },
        Arc::clone(&sqlite),
        PtySessionPool::default(),
    );
    let context = live.sync_context();
    let shell = &context.shell;
    shell.start_configured_with_meta(None, None, None, None, Default::default(), Default::default())?;
    let stale = context.settings.snapshot();
    shell.refresh_providers_from_settings(&stale);
    let executor = shell.executor().ok_or("missing execution service")?;
    assert!(executor.is_codex_instance("work"));
    entries["work"]["enabled"] = false.into();
    context.dispatch_sync("server.updateSettings", &json!({"patch":{"providerInstances":entries}}))?;
    assert!(!executor.is_codex_instance("work"));
    shell.refresh_providers_from_settings(&stale);
    assert!(!executor.is_codex_instance("work"));
    shell.shutdown_provider().await;
    sqlite.shutdown()?;
    Ok(())
}
