use super::*;

struct Home(PathBuf);
impl Home {
    fn new() -> io::Result<Self> {
        let path = std::env::temp_dir().join(format!("acp-models-{:032x}", rand::random::<u128>()));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }

    fn cache(&self, instance: &str, config: &Value) -> io::Result<Cache> {
        Cache::new(
            &self.0,
            instance,
            "antigravity",
            config,
            &std::env::current_exe()?,
        )
        .ok_or(io::ErrorKind::InvalidInput.into())
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn custom_profile_prefers_explicit_then_active_then_legacy() -> io::Result<()> {
    use super::super::antigravity_profile;
    let home = Home::new()?;
    let profile = |cfg: &Value| antigravity_profile(&home.0, "work", cfg);
    let current = profile(&Value::Null).ok_or(io::ErrorKind::InvalidInput)?;
    let legacy = home
        .0
        .join("userdata/providers/antigravity")
        .join(format!("{:x}", Sha256::digest(b"work")));
    fs::create_dir_all(&legacy)?;
    assert_eq!(profile(&Value::Null), Some(legacy));
    fs::create_dir(&current)?;
    assert_eq!(profile(&Value::Null), Some(current));
    let custom = home.0.join("custom");
    assert_eq!(profile(&json!({"homePath":custom})), Some(custom));
    assert!(antigravity_profile(&home.0, "antigravity", &Value::Null).is_none());
    Ok(())
}

fn response(model: &str) -> Value {
    json!({"models":{"currentModelId":model},"configOptions":[
        {"id":"thought_level","currentValue":"high","options":[{"value":"low"},{"id":"high"}]},
        {"id":"access","currentValue":"private","options":[{"id":"private"}]}
    ]})
}

fn inventory() -> Vec<Value> {
    let descriptor = json!({
        "id":"thought_level", "type":"select", "currentValue":"high", "role":"reasoning",
        "options":[{"id":"low"},{"id":"medium"},{"id":"high"},{"id":"xhigh"}]
    });
    ["carbon", "neon", "custom", "other"]
        .into_iter()
        .map(|slug| {
            json!({
                "slug":slug, "isDefault":slug == "neon", "isCustom":slug == "custom",
                "capabilities":{"optionDescriptors":[descriptor, {"id":"agent"}]}
            })
        })
        .collect()
}

fn levels(model: &Value) -> Vec<&str> {
    model["capabilities"]["optionDescriptors"][0]["options"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|choice| choice["id"].as_str())
        .collect()
}

#[test]
fn verified_models_keep_levels_even_when_the_default_offers_the_same_choices() {
    let mut models = inventory();
    models[0]["capabilitiesProbed"] = json!(true);
    levels::prune_broadcast(&mut models);
    assert_eq!(levels(&models[0]), ["low", "medium", "high", "xhigh"]);
    assert_eq!(levels(&models[3]), ["low", "medium", "high"]);
}

#[test]
fn only_unverified_default_copies_lose_the_top_level() -> io::Result<()> {
    let home = Home::new()?;
    let mut models = inventory();
    models[3]["capabilities"]["optionDescriptors"][0]["currentValue"] = json!("medium");
    let original = models.clone();
    hydrate(&home.0, "work", "antigravity", &Value::Null, &mut models);
    assert_eq!(levels(&models[0]), ["low", "medium", "high"]);
    assert_eq!(
        models[0]["capabilities"]["optionDescriptors"][1]["id"],
        "agent"
    );
    assert_eq!(&models[1..], &original[1..]);
    let mut other = original.clone();
    hydrate(&home.0, "work", "kiro", &Value::Null, &mut other);
    assert_eq!(other, original);
    Ok(())
}

#[tokio::test]
async fn partial_learning_is_persistent_scoped_and_only_published_on_change() -> io::Result<()> {
    let home = Home::new()?;
    let config = json!({"binaryPath":std::env::current_exe()?});
    let (tx, mut rx) = tokio::sync::watch::channel(());
    let mut cache = home.cache("work", &config)?;
    cache.changes = Some(tx);
    let meta = ProgramMeta {
        acp_cache: Some(cache),
        ..Default::default()
    };
    let evidence = LevelEvidence {
        rejected: vec!["xhigh".into()],
        accepted: Some("high".into()),
    };
    let refresh = |instance: &str| {
        let mut models = inventory();
        models[0]["capabilities"]["optionDescriptors"][0]["currentValue"] = json!("xhigh");
        hydrate(&home.0, instance, "antigravity", &config, &mut models);
        models
    };
    assert!(observe_levels(Some(&meta), "carbon", &json!({}), &evidence).await);
    assert!(matches!(rx.has_changed(), Ok(true)));
    rx.borrow_and_update();
    assert!(!observe_levels(Some(&meta), "carbon", &Value::Null, &evidence).await);
    assert!(matches!(rx.has_changed(), Ok(false)));
    let models = refresh("work");
    assert_eq!(levels(&models[0]), ["low", "medium", "high"]);
    assert_eq!(
        models[0]["capabilities"]["optionDescriptors"][0]["currentValue"],
        "high"
    );
    assert_eq!(levels(&models[1]), ["low", "medium", "high", "xhigh"]);
    assert_eq!(
        levels(&refresh("other")[0]),
        ["low", "medium", "high", "xhigh"]
    );
    let stale = json!({"configOptions":[{"id":"thought_level","options":[
        {"value":"high"},{"value":"xhigh"}
    ]}]});
    assert!(observe(Some(&meta), "antigravity", "carbon", &stale).await);
    assert_eq!(levels(&refresh("work")[0]), ["high"]);
    let confirmed = LevelEvidence {
        rejected: vec![],
        accepted: Some("xhigh".into()),
    };
    assert!(observe_levels(Some(&meta), "carbon", &json!({}), &confirmed).await);
    assert_eq!(levels(&refresh("work")[0]), ["high", "xhigh"]);
    Ok(())
}

#[tokio::test]
async fn concurrent_rejections_merge_without_leaving_an_empty_free_select() -> io::Result<()> {
    let home = Home::new()?;
    let cache = home.cache("work", &Value::Null)?;
    let meta = ProgramMeta {
        acp_cache: Some(cache.clone()),
        ..Default::default()
    };
    let upper = LevelEvidence {
        rejected: vec!["xhigh".into(), "high".into()],
        accepted: None,
    };
    let lower = LevelEvidence {
        rejected: vec!["medium".into(), "low".into()],
        accepted: None,
    };
    let a = observe_levels(Some(&meta), "neon", &Value::Null, &upper);
    let b = observe_levels(Some(&meta), "neon", &Value::Null, &lower);
    assert_eq!(tokio::join!(a, b), (true, true));
    let mut models = inventory();
    cache.apply(&mut models);
    assert_eq!(
        models[1]["capabilities"]["optionDescriptors"],
        json!([{"id":"agent"}])
    );
    assert_eq!(levels(&models[0]), ["low", "medium", "high", "xhigh"]);
    Ok(())
}

#[test]
fn legacy_unprobed_rows_drop_only_inferred_reasoning() -> io::Result<()> {
    let home = Home::new()?;
    let row = json!({"slug":"b","capabilitiesProbed":false,"capabilities":{"optionDescriptors":[
        {"id":"thought_level","options":[{"id":"xhigh"}]},
        {"id":"vendor","role":"reasoning"},
        {"id":"other","label":"Preserved"}
    ]}});
    let mut models = vec![row.clone(), row.clone(), row.clone(), row.clone()];
    models[1]["isCustom"] = json!(true);
    models[2]["capabilitiesProbed"] = json!(true);
    models[3]["capabilitiesProbed"] = Value::Null;
    let original = models.clone();
    hydrate(&home.0, "work", "antigravity", &Value::Null, &mut models);
    assert_eq!(
        models[0]["capabilities"]["optionDescriptors"],
        json!([{"id":"other","label":"Preserved"}])
    );
    assert_eq!(models[0]["capabilitiesProbed"], false);
    assert_eq!(&models[1..], &original[1..]);
    Ok(())
}

#[tokio::test]
async fn mixed_observation_reopens_by_base_and_empty_replaces_only_that_family() -> io::Result<()> {
    let home = Home::new()?;
    let meta = ProgramMeta {
        acp_cache: Some(home.cache("work", &Value::Null)?),
        ..Default::default()
    };
    let mut mixed = response("carbon-high");
    mixed["configOptions"][1] = json!({"id":"model","currentValue":"carbon"});
    let observe_mixed = |selected: &'static str, reply: Value| {
        let meta = &meta;
        async move { observe(Some(meta), "antigravity", selected, &reply).await }
    };
    assert!(observe_mixed("default", mixed.clone()).await);
    assert!(!observe_mixed("carbon-high", mixed.clone()).await);
    assert!(!observe_mixed("carbon-low", mixed.clone()).await);
    assert!(!observe_mixed("neon", mixed.clone()).await);
    let refresh = || -> io::Result<Vec<Value>> {
        let mut models = inventory();
        models.push(json!({"slug":"carbon-high"}));
        home.cache("work", &Value::Null)?.apply(&mut models);
        Ok(models)
    };
    let before = refresh()?;
    assert_eq!(levels(&before[0]), ["low", "high"]);
    assert_eq!(
        before[0]["capabilities"]["optionDescriptors"][0]["currentValue"],
        "high"
    );
    assert_eq!(before[4], json!({"slug":"carbon-high"}));
    mixed["configOptions"] = json!([]);
    assert!(observe_mixed("carbon", mixed).await);
    let after = refresh()?;
    assert_eq!(
        after[0]["capabilities"]["optionDescriptors"],
        json!([{"id":"agent"}])
    );
    assert_eq!(&after[1..], &before[1..]);
    Ok(())
}

#[tokio::test]
async fn full_snapshots_revoke_stale_choices_and_missing_fields_leave_them_unchanged()
-> io::Result<()> {
    let home = Home::new()?;
    let executable = std::env::current_exe()?;
    let config = json!({"binaryPath":executable});
    let mut settings =
        json!({"providerInstances":{"work":{"driver":"antigravity","config":config}}});
    for driver in crate::built_in_provider_drivers() {
        settings["providerInstances"][driver.metadata().driver_kind] = json!({"enabled":false});
    }
    let (_, meta) = super::super::discover_with_meta(&settings, None, Some(&home.0));
    let launch = meta.get("work").ok_or(io::ErrorKind::NotFound)?;
    let mut models =
        vec![json!({"slug":"b","capabilities":{"optionDescriptors":[{"id":"other"}]}})];
    let refresh = |models: &mut [Value]| hydrate(&home.0, "work", "antigravity", &config, models);
    observe(Some(launch), "antigravity", "b", &response("b")).await;
    observe(Some(launch), "antigravity", "b", &json!({})).await;
    let unrelated = json!({"configOptions":[{"id":"mode","options":[{"value":"plan"}]}]});
    refresh(&mut models);
    let descriptors = &models[0]["capabilities"]["optionDescriptors"];
    assert_eq!(descriptors[1]["id"], "thought_level");
    observe(Some(launch), "antigravity", "b", &unrelated).await;
    refresh(&mut models);
    assert_eq!(
        models[0]["capabilities"]["optionDescriptors"],
        json!([{"id":"other"}])
    );
    observe(Some(launch), "antigravity", "b", &response("b")).await;
    refresh(&mut models);
    assert_eq!(
        models[0]["capabilities"]["optionDescriptors"][1]["id"],
        "thought_level"
    );
    observe(
        Some(launch),
        "antigravity",
        "b",
        &json!({"configOptions":[]}),
    )
    .await;
    refresh(&mut models);
    assert_eq!(
        models[0]["capabilities"]["optionDescriptors"],
        json!([{"id":"other"}])
    );
    Ok(())
}

#[test]
fn a_replaced_executable_does_not_reuse_the_previous_inventory() -> io::Result<()> {
    let home = Home::new()?;
    let program = home.0.join("agy.exe");
    let config = json!({"binaryPath":program});
    fs::write(&program, b"first")?;
    let before = Cache::new(&home.0, "work", "antigravity", &config, &program)
        .ok_or(io::ErrorKind::InvalidInput)?;
    let item = Observation::from_session("antigravity", "a", &response("a"))
        .ok_or(io::ErrorKind::InvalidData)?;
    before.save(item, LevelEvidence::default())?;
    assert!(before.load().is_some());
    fs::write(&program, b"second")?;
    let after = Cache::new(&home.0, "work", "antigravity", &config, &program)
        .ok_or(io::ErrorKind::InvalidInput)?;
    assert_eq!(before.path, after.path);
    assert!(after.load().is_none());
    Ok(())
}

#[tokio::test]
async fn observed_levels_survive_reopen_without_crossing_profiles_or_models() -> io::Result<()> {
    let home = Home::new()?;
    let meta = ProgramMeta {
        acp_cache: Some(home.cache("work", &Value::Null)?),
        ..Default::default()
    };
    let mut models = vec![
        json!({"slug":"a","capabilities":{"optionDescriptors":[{"id":"thought_level","options":[{"id":"xhigh"}]}]}}),
        json!({"slug":"b","capabilitiesProbed":false,"capabilities":{"optionDescriptors":[
            {"id":"thought_level","label":"Thinking","options":[{"id":"high","label":"High"},{"id":"xhigh","label":"Extra"}]},
            {"id":"unrelated","label":"Other"}
        ]}}),
    ];
    let original = models.clone();
    observe(Some(&meta), "antigravity", "b", &response("a")).await;
    home.cache("work", &Value::Null)?.apply(&mut models);
    assert_eq!(models, original);
    observe(Some(&meta), "antigravity", "b", &response("b")).await;
    home.cache("personal", &Value::Null)?.apply(&mut models);
    home.cache("work", &json!({"homePath":"different"}))?
        .apply(&mut models);
    assert_eq!(models, original);
    home.cache("work", &Value::Null)?.apply(&mut models);
    assert_eq!(models[0], original[0]);
    let descriptors = &models[1]["capabilities"]["optionDescriptors"];
    assert_eq!(models[1]["capabilitiesProbed"], true);
    assert_eq!(descriptors[0]["currentValue"], "high");
    assert_eq!(
        descriptors[0]["options"],
        json!([{"id":"low","label":"low"},{"id":"high","label":"High"}])
    );
    assert_eq!(
        descriptors[1],
        original[1]["capabilities"]["optionDescriptors"][1]
    );
    assert_eq!(descriptors.as_array().map(Vec::len), Some(2));
    Ok(())
}

#[tokio::test]
async fn concurrent_sessions_merge_and_recover_from_interrupted_publication() -> io::Result<()> {
    let home = Home::new()?;
    let cache = home.cache("work", &Value::Null)?;
    let meta = ProgramMeta {
        acp_cache: Some(cache.clone()),
        ..Default::default()
    };
    fs::create_dir(home.0.join("acp-models"))?;
    fs::write(&cache.path, b"[bad")?;
    fs::write(cache.path.with_extension("pending"), b"partial")?;
    let a = response("a");
    let b = response("b");
    tokio::join!(
        observe(Some(&meta), "antigravity", "default", &a),
        observe(Some(&meta), "antigravity", "b", &b)
    );
    let mut models = vec![json!({"slug":"a"}), json!({"slug":"b"})];
    cache.apply(&mut models);
    assert_eq!(models.len(), 2);
    assert!(models.iter().all(|m| m["capabilitiesProbed"] == true));
    assert!(!cache.path.with_extension("pending").try_exists()?);
    let bytes = fs::read_to_string(&cache.path)?;
    assert!(!bytes.contains("private"));
    Ok(())
}

#[test]
fn unconfirmed_or_malformed_choices_do_not_poison_the_cache() {
    let mut reply = response("b");
    reply["models"] = Value::Null;
    assert!(Observation::from_session("antigravity", "default", &reply).is_none());
    reply["configOptions"][0]["options"] = json!([{"value":"--oops"}]);
    assert!(Observation::from_session("antigravity", "b", &reply).is_none());
    reply["configOptions"][0]["options"] = json!([{"group":"group","options":[{"value":"high"}]}]);
    assert!(Observation::from_session("antigravity", "b", &reply).is_some());
    assert!(
        Observation::from_session("grok", "b", &reply)
            .is_some_and(|record| record.options.is_empty())
    );
}

#[cfg(unix)]
#[test]
fn symlinked_observation_root_is_never_used() -> io::Result<()> {
    let home = Home::new()?;
    let outside = Home::new()?;
    std::os::unix::fs::symlink(&outside.0, home.0.join("acp-models"))?;
    let cache = home.cache("work", &Value::Null)?;
    let item = Observation::from_session("antigravity", "a", &response("a"))
        .ok_or(io::ErrorKind::InvalidData)?;
    assert!(cache.save(item, LevelEvidence::default()).is_err());
    assert!(fs::read_dir(&outside.0)?.next().is_none());
    Ok(())
}
