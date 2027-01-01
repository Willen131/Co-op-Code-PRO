use super::*;
use std::fs;
use std::path::PathBuf;

struct Home(PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn aliased_antigravity_inventory_keeps_default_levels_without_broadcasting_xhigh()
-> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::temp_dir().join(format!("coop-inventory-{}", crate::auth::random_hex(12)));
    fs::create_dir(&path)?;
    let home = Home(path);
    fs::create_dir(home.0.join("caches"))?;
    let file = home.0.join("caches/work.json");
    let mut models: Vec<_> = ["gemini-4-neon", "gemini-4-carbon"]
        .into_iter()
        .map(|slug| {
            json!({
                "slug":slug, "name":slug, "isDefault":slug == "gemini-4-neon", "isCustom":false,
                "capabilities":{"optionDescriptors":[{
                    "id":"thought_level","type":"select","label":"Thinking","currentValue":"high",
                    "options":[
                        {"id":"low","label":"Low"}, {"id":"medium","label":"Medium"},
                        {"id":"high","label":"High"}, {"id":"xhigh","label":"Extra high"}
                    ]
                }]}
            })
        })
        .collect();
    models[0]["maxContextTokens"] = json!(512_000);
    models[1]["contextWindowTokens"] = json!(1_048_576);
    let original = serde_json::to_vec(&json!({"provider":{"models":models}}))?;
    fs::write(&file, &original)?;
    let settings = json!({"providerInstances":{"work":{"driver":"antigravity","enabled":true}}});
    let snapshot = build_providers_snapshot_for_home(&home.0, &settings);
    let work = snapshot
        .iter()
        .find(|p| p["instanceId"] == "work")
        .ok_or("missing work")?;
    assert_eq!(work["models"][0], models[0]);
    assert_eq!(work["models"][1]["maxContextTokens"], 1_048_576);
    let choices = &work["models"][1]["capabilities"]["optionDescriptors"][0]["options"];
    assert_eq!(
        choices,
        &json!([
            {"id":"low","label":"Low"}, {"id":"medium","label":"Medium"}, {"id":"high","label":"High"}
        ])
    );
    let mut selection =
        json!({"instanceId":"work","model":"gemini-4-carbon","options":{"effort":"xhigh"}});
    crate::provider_option_sanitizer::sanitize_selection_with_providers(
        &settings,
        &snapshot,
        &mut selection,
        None,
        true,
        true,
    )?;
    assert_eq!(
        selection["options"],
        json!([{"id":"thought_level","value":"high"}])
    );
    assert_eq!(fs::read(&file)?, original);
    Ok(())
}

#[test]
fn raw_agy_session_models_keep_current_id_and_clean_display_names()
-> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("coop-raw-agy-{}", crate::auth::random_hex(12)));
    fs::create_dir(&root)?;
    let home = Home(root);
    fs::create_dir(home.0.join("caches"))?;
    let cache = json!({"provider":{"models":{
        "currentModelId":"gemini-4-neon-low",
        "availableModels":[
            {"modelId":"gemini-4-neon-high","name":"Gemini 4 Neon (High)","shortName":"Neon High"},
            {"modelId":"gemini-4-neon-low","name":"Gemini 4 Neon (Low)",
             "aliases":["antigravity-default","gemini-4-neon-low"]},
            {"modelId":"claude-opus-5-5-high","name":"Claude Opus 5.5 High"},
            {"modelId":"gemini-pro-orchestrator-neon","name":"Orchestrator Neon"}
        ]
    }}});
    fs::write(home.0.join("caches/work.json"), cache.to_string())?;
    let settings = json!({"providerInstances":{"work":{"driver":"antigravity"}}});
    let providers = build_providers_snapshot_for_home(&home.0, &settings);
    let models = providers
        .iter()
        .find(|row| row["instanceId"] == "work")
        .and_then(|p| p["models"].as_array())
        .ok_or("missing agy models")?;
    assert_eq!(models.len(), 3);
    assert_eq!(models[0]["name"], "Gemini 4 Neon");
    assert_eq!(models[0]["shortName"], "Neon");
    assert_eq!(models[0]["aliases"], json!(["antigravity-default"]));
    assert_eq!(models[0]["isDefault"], true);
    assert_eq!(
        models[0]["capabilities"]["optionDescriptors"][0]["currentValue"],
        "low"
    );
    assert_eq!(models[1]["name"], "Claude Opus 5.5");
    let desc = &models[1]["capabilities"]["optionDescriptors"][0];
    assert!(desc.get("currentValue").is_none());
    assert_eq!(desc["options"][0]["isDefault"], true);
    assert_eq!(models[2]["slug"], "gemini-pro-orchestrator-neon");
    assert_eq!(models[2]["name"], "Orchestrator Neon");
    assert_eq!(models[2]["isCustom"], false);
    assert_eq!(models[2].get("capabilities"), Some(&Value::Null));
    let mut selection = json!({"instanceId":"work","model":"claude-opus-5-5-high"});
    crate::provider_option_sanitizer::sanitize_selection_with_providers(
        &settings,
        &providers,
        &mut selection,
        None,
        false,
        true,
    )?;
    assert_eq!(selection["model"], "claude-opus-5-5");
    assert_eq!(
        selection["options"],
        json!([{"id":"thought_level","value":"high"}])
    );
    Ok(())
}

#[test]
fn tier_catalog_keeps_defaults_metadata_and_custom_or_literal_models()
-> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("coop-tiers-{}", crate::auth::random_hex(12)));
    fs::create_dir(&root)?;
    let home = Home(root);
    let caches = home.0.join("caches");
    fs::create_dir(&caches)?;
    let original = json!([
        {"slug":"a-high","name":"a-high","isCustom":false,"maxContextTokens":32000,
             "capabilities":{"optionDescriptors":[{"id":"contextWindow","type":"select","options":[]}] }},
        {"slug":"b","name":"B"},
        {"slug":"a-low","name":"a-low","isDefault":true},
        {"slug":"b-high","name":"B high"},
        {"slug":"c-high","name":"Custom","isCustom":true}
    ]);
    let settings = json!({"providerInstances":{
        "work":{"driver":"antigravity"}, "remote":{"driver":"grok"}
    }});
    for instance in ["work", "remote"] {
        fs::write(
            caches.join(format!("{instance}.json")),
            json!({"models":original}).to_string(),
        )?;
    }
    let providers = build_providers_snapshot_for_home(&home.0, &settings);
    let provider = |id: &str| {
        providers
            .iter()
            .find(|p| p["instanceId"] == id)
            .ok_or("missing provider")
    };
    assert_eq!(provider("remote")?["models"], original);
    let models = provider("work")?["models"].as_array().ok_or("models")?;
    assert_eq!(models.len(), 4);
    assert_eq!(models[0]["slug"], "a");
    assert_eq!(models[0]["isDefault"], true);
    assert_eq!(models[0]["maxContextTokens"], 32000);
    let opts = &models[0]["capabilities"]["optionDescriptors"];
    assert_eq!(opts[0]["id"], "contextWindow");
    assert_eq!(opts[1]["currentValue"], "low");
    assert_eq!(opts[1]["role"], "reasoning");
    for (idx, source) in [(1, 1), (2, 3), (3, 4)] {
        assert_eq!(models[idx]["slug"], original[source]["slug"]);
    }
    Ok(())
}

#[test]
fn model_windows_follow_driver_and_catalog_without_editing_the_cache()
-> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::temp_dir().join(format!("coop-windows-{}", crate::auth::random_hex(12)));
    fs::create_dir(&path)?;
    let home = Home(path);
    let caches = home.0.join("caches");
    fs::create_dir(&caches)?;
    let models = json!([
        {"slug":"gemini-4-neon","isCustom":false},
        {"slug":"gemini-4-carbon","isCustom":false,"maxContextTokens":0},
        {"slug":"claude-opus-5-5","isCustom":false,"capabilities":{"optionDescriptors":[{
            "type":"select","id":"contextWindow","currentValue":"300K",
            "options":[{"id":"1m","isDefault":true},{"id":"300K"}]
        }]}},
        {"slug":"claude-opus-4-8","isCustom":false,"contextUsage":{"maxTokens":400_000}},
        {"slug":"gemini-4-neon-preview","isCustom":false},
        {"slug":"gemini-4-neon","isCustom":true},
        {"slug":"auto","isCustom":false,"maxContextTokens":null},
        {"slug":"new-model","capabilities":{"optionDescriptors":[{
            "type":"select","id":"contextWindow","options":[{"id":"2m","isDefault":true}]
        }]}}
    ]);
    let inventory = serde_json::to_vec(&json!({"models":models}))?;
    let mut settings = json!({"providerInstances":{}});
    for (instance, driver) in [
        ("work", "cursor"),
        ("remote", "antigravity"),
        ("other", "acpRegistry"),
    ] {
        fs::write(caches.join(format!("{instance}.json")), &inventory)?;
        settings["providerInstances"][instance] = json!({"driver":driver,"enabled":true});
    }
    let providers = build_providers_snapshot_for_home(&home.0, &settings);
    let inventory_for = |id: &str| {
        providers
            .iter()
            .find(|p| p["instanceId"] == id)
            .and_then(|p| p["models"].as_array())
            .filter(|rows| rows.len() == 8)
            .ok_or("missing provider models")
    };
    let cursor = inventory_for("work")?;
    let antigravity = inventory_for("remote")?;
    let mut normalized = models.as_array().ok_or("fixture")?.clone();
    normalized[1] = json!({"slug":"gemini-4-carbon","isCustom":false});
    normalized[3]["maxContextTokens"] = json!(400_000);
    normalized[6] = json!({"slug":"auto","isCustom":false});
    assert_eq!(antigravity, &normalized);
    assert_eq!(inventory_for("other")?, &normalized);
    normalized[2]["maxContextTokens"] = json!(300_000);
    normalized[7]["maxContextTokens"] = json!(2_000_000);
    assert_eq!(cursor, &normalized);
    assert_eq!(cursor[2]["maxContextTokens"], 300_000);
    assert_eq!(cursor[3]["maxContextTokens"], 400_000);
    assert_eq!(cursor[7]["maxContextTokens"], 2_000_000);
    for index in [4, 5, 6] {
        assert!(cursor[index].get("maxContextTokens").is_none());
        assert!(antigravity[index].get("maxContextTokens").is_none());
    }
    assert_eq!(fs::read(caches.join("work.json"))?, inventory);
    Ok(())
}

#[test]
fn all_drivers_promote_valid_limits_and_keep_instance_overrides_local()
-> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::temp_dir().join(format!("coop-limits-{}", crate::auth::random_hex(12)));
    fs::create_dir(&path)?;
    let home = Home(path);
    let caches = home.0.join("caches");
    fs::create_dir(&caches)?;
    let models = json!([
        {"slug":"usage","contextUsage":{"maxTokens":1001},"contextWindow":999},
        {"slug":"model","modelContextWindow":1002},
        {"slug":"window","contextWindow":1003},
        {"slug":"snake","context_window":1004},
        {"slug":"tokens","contextWindowTokens":1005},
        {"slug":"input","limit":{"input":1006,"context":9999}},
        {"slug":"context","limit":{"input":0,"context":1007}},
        {"slug":"inputs","limits":{"input":1008}},
        {"slug":"contexts","limits":{"context":1009}},
        {"slug":"nested-input","model":{"limit":{"input":1010}}},
        {"slug":"nested-context","model":{"limit":{"context":1011}}},
        {"slug":"window-limit","window":{"limit":1012}},
        {"slug":"canonical","maxContextTokens":1013,"contextUsage":{"maxTokens":999}},
        {"slug":"invalid","maxContextTokens":-1,"modelContextWindow":1.1,
         "contextWindow":"123","context_window":true,"contextWindowTokens":0,
         "limit":{"input":9007199254740992_u64},"maxTokens":123,"autoCompactThreshold":0},
        {"slug":"same","isCustom":false,"name":"Catalog","maxContextTokens":9000,
         "autoCompactThreshold":8000,"isDefault":true,"capabilities":{"optionDescriptors":[]}}
    ]);
    let inventory = serde_json::to_vec(&json!({"provider":{"models":models}}))?;
    let mut settings = json!({"providerInstances":{}});
    let drivers = built_in_provider_drivers();
    for driver in &drivers {
        let kind = driver.metadata().driver_kind;
        fs::write(caches.join(format!("{kind}.json")), &inventory)?;
    }
    fs::write(caches.join("work.json"), &inventory)?;
    settings["providerInstances"]["work"] = json!({"driver":"codex","config":{
        "customModels":[
            {"slug":"same","maxContextTokens":4321,"autoCompactThreshold":3210},
            {"slug":"usage","maxContextTokens":0,"autoCompactThreshold":900},
            {"slug":" private ","name":"Private","maxContextTokens":6000,
             "autoCompactThreshold":5000,"capabilities":{"optionDescriptors":[]}},
            "private","legacy"," ",{"slug":"bad","maxContextTokens":-2,"autoCompactThreshold":"1"}
        ]
    }});
    let snapshot = build_providers_snapshot_for_home(&home.0, &settings);
    assert_eq!(
        snapshot.len(),
        coop_server_runtime::BUILT_IN_DRIVER_COUNT + 1
    );
    for provider in &snapshot {
        let id = provider["instanceId"].as_str().ok_or("missing id")?;
        assert_eq!(provider["reportsContextWindow"], true, "{id}");
        let rows = provider["models"].as_array().ok_or("missing models")?;
        assert_eq!(rows.len(), if id == "work" { 18 } else { 15 }, "{id}");
        for (i, row) in rows[..13].iter().enumerate() {
            assert_eq!(row["maxContextTokens"], 1001 + i, "{id} model {i}");
        }
        assert!(rows[13].get("maxContextTokens").is_none(), "{id}");
        assert!(rows[13].get("autoCompactThreshold").is_none(), "{id}");
        let mut expected = models[14].clone();
        if id == "work" {
            expected["maxContextTokens"] = json!(4321);
            expected["autoCompactThreshold"] = json!(3210);
            assert_eq!(rows[0]["autoCompactThreshold"], 900);
            assert_eq!(
                rows[15],
                json!({"slug":"private","name":"Private","isCustom":true,
                "maxContextTokens":6000,"autoCompactThreshold":5000,
                "capabilities":{"optionDescriptors":[]}})
            );
            assert_eq!(
                rows[16],
                json!({"slug":"legacy","name":"legacy","isCustom":true,"capabilities":null})
            );
            assert_eq!(
                rows[17],
                json!({"slug":"bad","name":"bad","isCustom":true,"capabilities":null})
            );
        } else {
            assert!(rows[0].get("autoCompactThreshold").is_none());
        }
        assert_eq!(rows[14], expected, "{id}");
        assert_eq!(fs::read(caches.join(format!("{id}.json")))?, inventory);
    }
    Ok(())
}

#[test]
fn invalid_context_window_values_do_not_become_limits() {
    for value in [
        "max",
        "0k",
        "-5m",
        "1.5m",
        "64kb",
        "18446744073709551615m",
        "1兆",
    ] {
        let mut rows = [
            json!({"slug":"unknown","capabilities":{"optionDescriptors":[{
                "type":"select","id":"contextWindow","currentValue":value
            }]}}),
        ];
        context_window::hydrate("cursor", &mut rows);
        assert!(rows[0].get("maxContextTokens").is_none(), "{value}");
    }
}

#[test]
fn cache_cannot_grant_conversation_rollback() {
    use super::capabilities::supports_conversation_rollback as supports;
    assert!(!supports(
        false,
        Some(&json!({"provider":{"supportsConversationRollback":true}}))
    ));
    assert!(!supports(
        true,
        Some(&json!({"supportsConversationRollback":false}))
    ));
    assert!(supports(true, None));
}

#[test]
fn setup_matches_gateway_dispatch_for_every_driver() {
    let stale = json!({"provider":{"setup":{"canAuthenticate":true,"canInstall":true}}});
    for driver in built_in_provider_drivers() {
        let kind = driver.metadata().driver_kind;
        let (auth, install) = match kind {
            "antigravity" => (true, true),
            "acpRegistry" => (true, false),
            "codex" | "claudeAgent" | "cursor" | "grok" | "fx" | "opencode" | "kiro" | "pi"
            | "muse" => (false, false),
            _ => panic!("missing setup decision for {kind}"),
        };
        for cache in [None, Some(&stale)] {
            let setup = capabilities::provider_setup(kind, false, &Value::Null, cache);
            assert_eq!(setup["canAuthenticate"], auth, "{kind}");
            assert_eq!(setup["canInstall"], install, "{kind}");
        }
    }
    let managed = capabilities::provider_setup("codex", true, &Value::Null, None);
    assert_eq!(managed, json!({"canAuthenticate":true,"canInstall":true}));
    let denied = json!({"setup":{"canInstall":false,"canAuthenticate":false}});
    let setup = capabilities::provider_setup("antigravity", false, &Value::Null, Some(&denied));
    assert_eq!(setup["canAuthenticate"], false);
    assert_eq!(setup["canInstall"], false);
}

#[tokio::test]
async fn live_version_is_bound_to_instance_executable_and_profile()
-> Result<(), Box<dyn std::error::Error>> {
    let home = Home(std::env::temp_dir().join(format!("agy-{}", crate::auth::random_hex(12))));
    let profile = home.0.join("first");
    fs::create_dir_all(&profile)?;
    let program = home
        .0
        .join(if cfg!(windows) { "probe.cmd" } else { "probe" });
    let write_probe = |version: &str| -> std::io::Result<()> {
        #[cfg(windows)]
        fs::write(
            &program,
            format!(
                "@echo off\r\nif not \"%~1\"==\"--version\" exit /b 2\r\nif not \"%ANTIGRAVITY_PROFILE_DIR%\"==\"%USERPROFILE%\" exit /b 3\r\necho agy v{version}\r\n"
            ),
        )?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::write(
                &program,
                format!(
                    "#!/bin/sh\n[ \"$1\" = --version ] && [ \"$ANTIGRAVITY_PROFILE_DIR\" = \"$HOME\" ] || exit 2\necho agy v{version}\n"
                ),
            )?;
            fs::set_permissions(&program, fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    };
    write_probe("1.5.9")?;
    fs::create_dir(home.0.join("caches"))?;
    let legacy = home.0.join("caches/work.json");
    let original = br#"{"installed":true,"version":"old","installedVersion":"older","auth":{"status":"authenticated"}}"#;
    fs::write(&legacy, original)?;
    let mut config = json!({"binaryPath":program,"homePath":profile});
    let snapshot = |id: &str, config: &Value| {
        let settings = json!({"providerInstances":{(id):{"driver":"antigravity","config":config}}});
        build_providers_snapshot_for_home(&home.0, &settings)
            .into_iter()
            .find(|p| p["instanceId"] == id)
            .ok_or("missing instance")
    };
    let before = snapshot("work", &config)?;
    assert!(before["version"].is_null());
    assert_eq!(before["auth"]["status"], "unauthenticated");
    assert_eq!(before["setup"]["canInstall"], false);
    assert_eq!(before["setup"]["canAuthenticate"], true);
    assert_eq!(
        refresh_antigravity_version(&home.0, "work", &config)
            .await
            .as_deref(),
        Some("1.5.9")
    );
    let current = snapshot("work", &config)?;
    assert_eq!(current["installedVersion"], "1.5.9");
    assert_eq!(current["version"], "1.5.9");
    assert_eq!(current["runtimePaths"]["homePath"], json!(profile));
    assert!(snapshot("other", &config)?["version"].is_null());
    assert!(
        refresh_antigravity_version(&home.0, "../work", &config)
            .await
            .is_none()
    );
    config["homePath"] = json!(home.0.join("second"));
    assert!(snapshot("work", &config)?["version"].is_null());
    config["homePath"] = json!(profile);
    write_probe("1.10.12")?;
    assert!(snapshot("work", &config)?["version"].is_null());
    assert_eq!(
        refresh_antigravity_version(&home.0, "work", &config)
            .await
            .as_deref(),
        Some("1.10.12")
    );
    assert_eq!(snapshot("work", &config)?["version"], "1.10.12");
    write_probe("not-a-version")?;
    assert!(
        refresh_antigravity_version(&home.0, "work", &config)
            .await
            .is_none()
    );
    fs::remove_file(&program)?;
    let missing = snapshot("work", &config)?;
    assert_eq!(missing["installed"], false);
    assert!(missing["installedVersion"].is_null());
    assert_eq!(fs::read(legacy)?, original);
    Ok(())
}
