use super::*;
use crate::settings_secrets::{SECRET_REDACTED, provider_env_slot, text_generator_slot};
use coop_server_runtime::ServerSecretStore;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn local_descriptor_advertises_voice_and_scratch_operations() {
    let descriptor = build_environment_descriptor_from_parts("local",ServerMode::Desktop,"127.0.0.1");
    for key in ["voiceTranscription","deleteThreadWithScratchFolder","threadProjectFromScratch",
        "databaseStorage","worktreesDirectory","secretSourceCheck","ignoredFileListing","ignoredFileSearch",
        "vcsBranchStatus","threadPullRequestLinking","projectOrganization","previewTunnelSetting",
        "commandOutputStreaming","triage","oneTimeSchedules","scheduledTaskThreadModes",
        "pullRequests","pullRequestChecks","issues","threadPullRequests","peerLinks"] {
        assert_eq!(descriptor["capabilities"][key],true,"{key}");
    }
    assert_ne!(descriptor["capabilities"]["usageLimitSources"], true);
    let scopes=crate::auth_schema::admin_client_scopes();
    let editors=crate::editor::available();
    assert_eq!(editors.contains(&"file-manager"), crate::editor::file_manager_available());
    #[cfg(windows)]
    assert!(editors.contains(&"file-manager"));
    if std::env::var_os("LOCALAPPDATA").is_some_and(|p|PathBuf::from(p).join("Programs/Antigravity IDE/Antigravity IDE.exe").is_file()) {
        assert!(editors.contains(&"antigravity"));
    }
    for scope in ["filesystem:read","filesystem:write","orchestration:operate"] {
        assert!(scopes.iter().any(|s|s==scope));
    }
}

#[test]
fn mobile_delegation_requires_enabled_profile_and_only_changes_enabled() -> TestResult {
    let home = Home::new();
    let store = SettingsStore::open(&home.0);
    assert!(store.set_mobile_delegation(true)?.is_none());
    assert_eq!(store.snapshot()["apiDelegation"]["enabled"], false);
    store.apply_patch(&json!({
        "textGenerators":{"writer":{"enabled":true}},
        "apiDelegation":{"specialists":[{"name":"writer","instanceId":"writer","model":"test"}]}
    }))?;
    assert!(store.set_mobile_delegation(true)?.is_some());
    let reopened = SettingsStore::open(&home.0);
    assert_eq!(reopened.snapshot()["apiDelegation"]["enabled"], true);
    let disabled = reopened.set_mobile_delegation(false)?.ok_or("disabled")?;
    assert_eq!(disabled["apiDelegation"]["specialists"][0]["name"], "writer");
    Ok(())
}

#[test]
fn replacing_text_model_drops_old_options_even_after_restart() -> TestResult {
    let home = Home::new();
    let store = SettingsStore::open(&home.0);
    let saved = store.apply_patch(
        &json!({"textGenerationModelSelection":{"options":[{"id":"flag","value":true}]}}),
    )?;
    assert_eq!(
        saved["textGenerationModelSelection"]["options"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
    store.apply_patch(&json!({"textGenerationModelSelection":{"model":"new-model"}}))?;
    let reopened = SettingsStore::open(&home.0).snapshot();
    assert_eq!(
        reopened["textGenerationModelSelection"],
        json!({"instanceId":"codex","model":"new-model"})
    );
    Ok(())
}

#[test]
fn invalid_environment_cannot_expose_or_persist_a_secret() -> TestResult {
    let home = Home::new();
    let store = SettingsStore::open(&home.0);
    let invalid =
        json!({"driver":"codex","environment":[{"sensitive":true,"value":"sample-secret"}]});
    assert!(store.apply_request(&json!({"patch":{},"providerInstanceMutation":{"operation":"upsert","instanceId":"work","instance":invalid}})).is_err());
    assert!(!store.path.exists());
    let saved = store.apply_patch(&json!({
        "providerInstances":{"work":{"driver":"codex","environment":[{"name":"KEY","sensitive":true}]}}
    }))?;
    assert_eq!(
        saved["providerInstances"]["work"]["environment"][0]["value"],
        ""
    );
    Ok(())
}

#[test]
fn migrates_inline_credentials_on_redacted_echo_and_handles_explicit_clear() -> TestResult {
    let home = Home::new();
    let store = SettingsStore::open(&home.0);
    let inline = json!({"providerInstances":{"work":{"driver":"opencode","config":{"serverPassword":"sample-password"},
       "environment":[{"name":"KEY","sensitive":true,"value":"sample-env"}]}}});
    crate::settings_secrets::persist_json_atomic_safe(&store.path, &inline)?;
    let store = SettingsStore::open(&home.0);
    let snapshot = store.snapshot();
    assert!(!snapshot.to_string().contains("sample-"));
    store.apply_patch(&json!({"providerInstances":snapshot["providerInstances"]}))?;
    let secrets = ServerSecretStore::new(&store.secrets_dir)?;
    let slot =
        crate::settings_secrets::provider_config_slot("work", "opencode", "serverPassword", None);
    assert_eq!(
        secrets.get(&slot)?.map(|v| v.expose_secret().to_vec()),
        Some(b"sample-password".to_vec())
    );
    assert!(!std::fs::read_to_string(&store.path)?.contains("sample-"));
    let mut instance = snapshot["providerInstances"]["work"].clone();
    instance["config"]["serverPassword"] = json!("");
    instance["environment"][0]["valueRedacted"] = json!(false);
    store.apply_patch(&json!({"providerInstances":{"work":instance}}))?;
    assert!(secrets.get(&slot)?.is_none());
    assert!(secrets.get(&provider_env_slot("work", "KEY"))?.is_none());
    Ok(())
}

#[test]
fn restores_credentials_after_settings_write_failure() -> TestResult {
    let home = Home::new();
    let mut store = SettingsStore::open(&home.0);
    store.apply_patch(&json!({"textGenerators":{"a":{"apiKey":"before"}}}))?;
    store.path = store.path.join("invalid");
    assert!(
        store
            .apply_patch(&json!({"textGenerators":{"a":{"apiKey":"after"}}}))
            .is_err()
    );
    let secrets = ServerSecretStore::new(&store.secrets_dir)?;
    assert_eq!(
        secrets
            .get(&text_generator_slot("a", "apiKey", None))?
            .map(|v| v.expose_secret().to_vec()),
        Some(b"before".to_vec())
    );
    Ok(())
}

#[test]
fn echoed_references_survive_until_provider_removal() -> TestResult {
    let home = Home::new();
    let store = SettingsStore::open(&home.0);
    let reference = json!({"provider":"vault","reference":"op://vault/item/field"});
    store.apply_patch(&json!({
        "secretProviders":{"vault":{"kind":"one_password","label":"test","config":{"account":"test"}}},
        "cloudSpeechCredentials":{"openai":reference},
        "providerInstances":{"a":{"driver":"codex","environment":[{"name":"KEY","value":"","sensitive":true,"secret":reference}]}}
    }))?;
    let updated =
        store.apply_patch(&json!({"cloudSpeechCredentials":{"openai":SECRET_REDACTED}}))?;
    assert_eq!(updated["cloudSpeechCredentials"]["openai"], reference);
    let saved = store.apply_patch(&json!({"secretProviders":{"vault":null}}))?;
    assert_eq!(saved["cloudSpeechCredentials"]["openai"], "");
    assert_eq!(saved["providerInstances"]["a"]["environment"], json!([]));
    Ok(())
}

struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("coop-settings-{}", crate::auth::random_hex(12))))
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn applies_ordered_model_deltas_after_migration() -> TestResult {
    let home = Home::new();
    let store = SettingsStore::open(&home.0);
    let migrate = json!({
        "favorites":[{"provider":"a","model":"one"}],
        "providerModelPreferences":{"a":{"hiddenModels":["one","two"],"modelOrder":["two"]}}
    });
    store.apply_patch(&json!({
        "migrateModelPreferences":migrate,
        "setModelFavorites":[
            {"provider":"b","model":"one","favorite":true},
            {"provider":"b","model":"one","favorite":true},
            {"provider":"a","model":"one","favorite":false}
        ],
        "setModelsHidden":[
            {"provider":"a","model":"one","hidden":true},
            {"provider":"b","model":"two","hidden":true}
        ],
        "setProviderModelOrder":{"provider":"b","modelOrder":["one","two"]}
    }))?;
    let saved = SettingsStore::open(&home.0).apply_patch(&json!({
        "migrateModelPreferences":migrate,
        "setModelsHidden":[{"provider":"b","model":"two","hidden":false}]
    }))?;
    assert_eq!(saved["favorites"], json!([{"provider":"b","model":"one"}]));
    assert_eq!(
        saved["providerModelPreferences"],
        json!({
            "a":{"hiddenModels":["two","one"],"modelOrder":["two"]},
            "b":{"hiddenModels":[],"modelOrder":["one","two"]}
        })
    );
    Ok(())
}

#[test]
fn nested_updates_replace_entries_and_keep_sibling_settings() -> TestResult {
    let home = Home::new();
    let store = SettingsStore::open(&home.0);
    store.apply_patch(&json!({
        "apiDelegation":{"enabled":true},
        "storageCleanup":{"worktreeAfterDays":7},
        "usageMonitoring":{"dashboards":{"a":{"old":true},"b":{},"c":{}},"keep":true},
        "textGenerators":{"a":{"apiKey":"sample"},"b":{}}
    }))?;
    store.apply_patch(&json!({
        "apiDelegation":{"rule":"test"},
        "worktreeCleanup":{"mode":"custom","rules":{"worktreeOnMerge":true}},
        "usageMonitoring":{"dashboards":{"a":{"new":true},"b":null}},
        "textGenerators":{"a":null}
    }))?;
    let saved = SettingsStore::open(&home.0).snapshot();
    assert_eq!(saved["apiDelegation"]["enabled"], true);
    assert_eq!(saved["apiDelegation"]["credentialGuardMode"], "redact");
    assert_eq!(saved["worktreeCleanup"]["rules"]["worktreeAfterDays"], 7);
    assert_eq!(
        saved["usageMonitoring"],
        json!({"dashboards":{"a":{"new":true},"c":{}},"keep":true})
    );
    assert_eq!(saved["textGenerators"], json!({"b":{}}));
    assert!(
        ServerSecretStore::new(&store.secrets_dir)?
            .get(&text_generator_slot("a", "apiKey", None))?
            .is_none()
    );
    Ok(())
}

#[test]
fn instance_create_rejects_duplicates_and_removal_clears_secrets() -> TestResult {
    let home = Home::new();
    let store = SettingsStore::open(&home.0);
    let create = json!({
        "operation":"create","instanceId":"work",
        "instance":{"driver":"codex","environment":[{"name":"KEY","value":"sample-env","sensitive":true}]}
    });
    let saved = store.apply_request(
        &json!({"patch":{"defaultAutoPull":true},"providerInstanceMutation":create}),
    )?;
    assert_eq!(saved["defaultAutoPull"], true);
    assert_eq!(
        saved["providerInstances"]["work"]["environment"][0]["valueRedacted"],
        true
    );
    assert!(
        store
            .apply_request(
                &json!({"providerInstanceMutation":create,"patch":{"defaultAutoPull":false}})
            )
            .is_err()
    );
    assert_eq!(
        SettingsStore::open(&home.0).snapshot()["defaultAutoPull"],
        true
    );
    let secrets = ServerSecretStore::new(&store.secrets_dir)?;
    let slot = provider_env_slot("work", "KEY");
    assert!(secrets.get(&slot)?.is_some());
    let mut instance = saved["providerInstances"]["work"].clone();
    instance["displayName"] = json!("Renamed");
    let edited=store.apply_request(&json!({"patch":{},"providerInstanceMutation":{"operation":"upsert","instanceId":"work","instance":instance}}))?;
    assert_eq!(edited["providerInstances"]["work"], instance);
    assert_eq!(
        secrets.get(&slot)?.map(|v| v.expose_secret().to_vec()),
        Some(b"sample-env".to_vec())
    );
    store.apply_request(
        &json!({"patch":{},"providerInstanceMutation":{"operation":"remove","instanceId":"work"}}),
    )?;
    assert!(secrets.get(&slot)?.is_none());
    Ok(())
}

#[test]
fn host_and_device_secrets_are_redacted_and_can_be_cleared() -> TestResult {
    let home = Home::new();
    let store = SettingsStore::open(&home.0);
    let saved = store.apply_patch(&json!({
        "sourceControlHosts":{"github":{"tokens":{" EXAMPLE.ORG ":"sample-github"}}},
        "easDeviceHosts":[{"id":"a","accessToken":"sample-eas"}],
        "simlockDeviceHosts":[{"id":"a","agentToken":"sample-simlock","gatewayUrl":"https://one.invalid"}]
    }))?;
    assert!(!saved.to_string().contains("sample-"));
    assert!(!std::fs::read_to_string(&store.path)?.contains("sample-"));
    let slot = "source-control-Z2l0aHVi-dG9rZW5z-ZXhhbXBsZS5vcmc";
    let secrets = ServerSecretStore::new(&store.secrets_dir)?;
    let updated = SettingsStore::open(&home.0).apply_patch(&json!({
        "sourceControlHosts":{"github":{"tokens":{"second.org":"sample-second"}}},
        "simlockDeviceHosts":[{"id":"a","agentToken":SECRET_REDACTED,"gatewayUrl":"https://two.invalid"}]
    }))?;
    assert_eq!(
        updated["sourceControlHosts"]["github"]["tokens"]["example.org"],
        SECRET_REDACTED
    );
    assert_eq!(updated["simlockDeviceHosts"][0]["agentToken"], "");
    assert_eq!(
        secrets.get(slot)?.map(|v| v.expose_secret().to_vec()),
        Some(b"sample-github".to_vec())
    );
    SettingsStore::open(&home.0)
        .apply_patch(&json!({"sourceControlHosts":{"github":{"tokens":{}}}}))?;
    assert!(secrets.get(slot)?.is_none());
    Ok(())
}

#[test]
fn worktrees_directory_patch_maintains_previous_directories() -> TestResult {
    let home = Home::new();
    let store = SettingsStore::open(&home.0);
    let first = store.apply_patch(&json!({"worktreesDirectory":"/a"}))?;
    assert_eq!(first["previousWorktreesDirectories"], json!([]));
    let second = store.apply_patch(&json!({"worktreesDirectory":"/b"}))?;
    assert_eq!(second["previousWorktreesDirectories"], json!(["/a"]));
    let reset = store.apply_patch(&json!({"worktreesDirectory":""}))?;
    assert_eq!(reset["previousWorktreesDirectories"], json!(["/a", "/b"]));
    let back = store.apply_patch(&json!({"worktreesDirectory":"/a"}))?;
    assert_eq!(back["previousWorktreesDirectories"], json!(["/b"]));
    Ok(())
}

#[test]
fn server_config_capabilities_and_provider_hydration_align() -> TestResult {
    let home = Home::new();
    let mut settings = default_server_settings();
    settings["providerInstances"] = json!({
        "codex-work": { "driver": "codex", "enabled": true },
        "kiro": { "driver": "kiro", "enabled": true }
    });
    std::fs::create_dir_all(home.0.join("caches"))?;
    std::fs::write(home.0.join("caches/kiro.json"), json!({"installed": true}).to_string())?;
    let cfg = build_server_config_snapshot(
        "local", ServerMode::Desktop, "127.0.0.1", "coop", &home.0, ".", settings,
    );
    let caps = &cfg["environment"]["capabilities"];
    for key in [
        "requiredWorktreeBootstrap", "projectSettingsOverrides", "projectProviderInstanceOverrides",
        "usagePriceOverrides", "projectCloneTracking", "environmentIcon", "serverBrowser",
        "mcpApprovalCodes", "linkedThreadRefreshes", "issueLinkedThreads",
        "projectWorktreeCleanup", "settledWorktreeCleanup", "shellOlderSettled",
    ] {
        assert_eq!(caps[key], true, "capability {key}");
    }
    assert_eq!(caps["agentActivityPublishing"], false);
    assert_eq!(caps["mcpHostedApproval"], false);
    assert_eq!(cfg["secretRequestReferences"], false);
    for key in [
        "shellOlderSettled", "threadLinkMetadata", "threadFind", "threadFindProgressive",
        "secretProviderSettings", "secretReferences",
    ] {
        assert_eq!(cfg[key], true, "ServerConfig.{key}");
    }
    assert!(cfg["newProjectsRoot"].as_str().is_some_and(|s| s.ends_with("projects")));
    let providers = cfg["providers"].as_array().ok_or("providers")?;
    let find = |id: &str| providers.iter().find(|p| p["instanceId"] == id);
    let codex_work = find("codex-work").ok_or("codex-work")?;
    assert_eq!(codex_work["supportsTextGeneration"], true);
    assert_eq!(codex_work["supportsConversationRollback"], true);
    assert_eq!(find("claudeAgent").ok_or("claude")?["supportsConversationRollback"], true);
    assert_eq!(find("grok").ok_or("grok")?["supportsConversationRollback"], false);
    assert_eq!(find("grok").ok_or("grok")?["supportedRuntimeModes"], json!(["approval-required","auto","full-access"]));
    assert_eq!(find("fx").ok_or("fx")?["supportsTextGeneration"], false);
    assert_eq!(find("fx").ok_or("fx")?["supportedRuntimeModes"], json!(["approval-required","auto"]));
    assert_eq!(find("pi").ok_or("pi")?["supportedRuntimeModes"], json!(["approval-required","auto-accept-edits","full-access"]));
    let kiro = find("kiro").ok_or("kiro")?;
    assert_eq!(kiro["supportedRuntimeModes"], json!(["approval-required","full-access"]));
    assert!(kiro["slashCommands"].as_array().is_some_and(|c| c.iter().any(|x| x["name"] == "compact")));
    let acp = find("acpRegistry").ok_or("acp")?;
    assert_eq!(acp["supportsTextGeneration"], false);
    assert_eq!(acp["configurableProviders"], true);
    assert_eq!(acp["nativeSessions"], json!({"canList":true,"canLoad":true,"canResume":true,"canDelete":true}));
    assert!(acp["setup"]["documentationUrl"].is_string());
    assert!(find("antigravity").ok_or("agy")?["setup"]["documentationUrl"].is_string());
    assert!(find("cursor").ok_or("cursor")?["setup"]["documentationUrl"].is_string());
    Ok(())
}

#[test]
fn ws_scope_matrix_enforces_all_guarded_and_dynamic_methods() {
    use crate::auth::AuthenticatedSession;
    let sess = |scopes: &[&str], mobile: bool, mcp: bool| AuthenticatedSession {
        session_id: "s".into(), subject: "u".into(),
        scopes: scopes.iter().map(|s| (*s).to_owned()).collect(),
        method: "browser-session-cookie".into(), jkt: None,
        is_mobile_access: mobile, is_mcp_client: mcp, expires_at: i64::MAX, renewable: false,
    };
    let read_only = sess(&["orchestration:read"], false, false);
    for method in [
        "terminal.open", "terminal.attach", "terminal.write", "terminal.resize", "terminal.close",
        "terminal.observe", "subscribeTerminalMetadata",
        "server.upsertKeybinding", "server.removeKeybinding", "peerLinks.list",
    ] {
        assert!(crate::check_rpc_permission(method, &read_only).is_err(), "{method}");
    }
    for method in [
        "server.probe", "subscribeServerConfig", "subscribeServerLifecycle",
        "server.getHostResources", "server.getStorageCleanupReport", "server.getDatabaseStorage",
        "agentSessions.scan",
    ] {
        assert!(crate::check_rpc_permission(method, &read_only).is_ok(), "{method}");
        assert!(crate::rpc_permissions::authorize(method, &json!({}), &read_only).is_ok(), "{method}");
    }
    assert!(crate::check_rpc_permission("server.probe", &sess(&[], false, false)).is_err());
    assert!(crate::check_rpc_permission("peerLinks.list", &sess(&["access:read"], false, false)).is_ok());
    assert!(crate::check_rpc_permission("terminal.open", &sess(&["terminal:operate"], false, false)).is_ok());
    assert!(crate::check_rpc_permission("terminal.observe", &sess(&["terminal:read"], false, false)).is_ok());
    assert!(crate::check_rpc_permission("server.upsertKeybinding", &sess(&["settings:write"], false, false)).is_ok());
    let op_only = sess(&["orchestration:operate"], false, false);
    assert!(crate::rpc_permissions::authorize("server.deleteThreadWithScratchFolder", &json!({}), &op_only).is_err());
    let op_fs = sess(&["orchestration:operate", "filesystem:write"], false, false);
    assert!(crate::rpc_permissions::authorize("server.deleteThreadWithScratchFolder", &json!({}), &op_fs).is_ok());
    let mobile_op = sess(&["orchestration:operate", "filesystem:write"], true, false);
    assert!(crate::rpc_permissions::authorize("server.deleteThreadWithScratchFolder", &json!({}), &mobile_op).is_err());
    assert!(crate::rpc_permissions::authorize("projects.createFromThread", &json!({}), &mobile_op).is_err());
    assert!(crate::rpc_permissions::authorize("server.prepareTriage", &json!({}), &mobile_op).is_err());
    assert!(crate::rpc_permissions::authorize("vcs.refreshStatus", &json!({"fetch":true}), &read_only).is_err());
    assert!(crate::rpc_permissions::authorize("device.list", &json!({"retryHostId":"h1"}), &read_only).is_err());
}

#[test]
fn shell_omit_older_settled_filters_old_rows_and_reports_counts() -> TestResult {
    let home = Home::new();
    std::fs::create_dir_all(&home.0)?;
    let db = coop_sqlite::SqliteKernel::open(&home.0.join("shell.sqlite"))?;
    db.submit_write(|tx| {
        tx.execute(
            "INSERT INTO projection_projects(project_id,title,workspace_root,scripts_json,created_at,updated_at) VALUES ('p1','P1','/tmp/p1','[]','2025-01-01T00:00:00Z','2025-01-01T00:00:00Z')",
            [],
        )?;
        let old_payload = json!({
            "lineage": {"parentThreadId": null, "relationshipToParent": null, "rootThreadId": "t_old"},
            "settledOverride": "settled",
            "settledAt": "2020-01-01T00:00:00Z"
        }).to_string();
        let active_payload = json!({
            "lineage": {"parentThreadId": null, "relationshipToParent": null, "rootThreadId": "t_live"},
            "settledOverride": null,
            "settledAt": null
        }).to_string();
        tx.execute(
            "INSERT INTO orchestration_v2_projection_threads(thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,updated_at,payload_json) VALUES ('t_old','p1','Old','codex','full-access','default','2020-01-01T00:00:00Z','2020-01-01T00:00:00Z',?1)",
            [old_payload],
        )?;
        tx.execute(
            "INSERT INTO orchestration_v2_projection_threads(thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,updated_at,payload_json) VALUES ('t_live','p1','Live','codex','full-access','default','2026-12-20T00:00:00Z','2026-12-20T00:00:00Z',?1)",
            [active_payload],
        )?;
        Ok(())
    })?;
    let full = crate::projection_sql_shell::load_client_shell_filtered(&db, 1, false, false)?;
    assert_eq!(full["threads"].as_array().map(Vec::len), Some(2));
    assert!(full.get("olderSettled").is_none());
    let filtered = crate::projection_sql_shell::load_client_shell_filtered(&db, 1, false, true)?;
    let threads = filtered["threads"].as_array().ok_or("threads")?;
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0]["id"], "t_live");
    assert_eq!(filtered["olderSettled"]["counts"], json!([{"projectId":"p1","count":1}]));
    Ok(())
}
