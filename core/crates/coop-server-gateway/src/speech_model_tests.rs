use super::*;
use sha2::{Digest, Sha256};

#[path = "speech_loopback_tests.rs"]
mod loopback;

#[test]
fn local_text_uses_whole_aliases_and_keeps_correction_cue() -> Result<(), GatewayError> {
    let options = json!({"speechLanguage":"en-US","speechRemoveFillerWords":true,
        "speechCorrectionWord":"um actually","speechCustomWords":[
        {"term":"C++","aliases":["cee plus plus"]},{"term":"Co-op Code","aliases":["coop","coop code"]}]});
    let rules = speech_text::Rules::new(&options, false)?;
    let input = "Um, coop code uses cee plus plus. Uncooperative coop! Um actually, uh, yes.";
    assert_eq!(
        rules.apply(input, false),
        "Um, Co-op Code uses C++. Uncooperative Co-op Code! Um actually, uh, yes."
    );
    assert_eq!(
        rules.apply(input, true),
        "Co-op Code uses C++. Uncooperative Co-op Code! Um actually, yes."
    );
    assert_eq!(rules.apply("在coop里，C++", true), "在Co-op Code里，C++");
    Ok(())
}

#[tokio::test]
async fn link_select_verify_remove_and_persist_without_touching_source()
-> Result<(), Box<dyn std::error::Error>> {
    let home = std::env::temp_dir().join(format!("coop-speech-{}", crate::auth::random_hex(12)));
    fs::create_dir_all(&home)?;
    let settings = Arc::new(SettingsStore::open(&home));
    let mut service = LocalSpeech::new(&home, Arc::clone(&settings))?;
    assert!(!service.catalog.models.is_empty());
    assert!(service.catalog.models.iter().all(|m| m.filename.starts_with("whisper-")));
    for family in ["small", "medium", "large-v3", "large-v3-turbo"] {
        assert!(service.catalog.models.iter().any(|m| m.id == format!("handy-computer/whisper-{family}-gguf")));
    }
    let model = service
        .catalog
        .models
        .iter_mut()
        .find(|m| m.filename.starts_with("whisper-tiny-"))
        .ok_or("missing whisper")?;
    model.size = 6;
    model.sha256 = format!("{:x}", Sha256::digest(b"abcdef"));
    let id = model.id.clone();
    let destination = service.root.join(&model.filename);
    let source = home.join("example.gguf");
    fs::write(&source, b"abcdeg")?;
    let service = Arc::new(service);
    let call =
        |action: &'static str, payload: Value| service.clone().control(action, payload, false);
    let target = json!({"modelId":id});
    assert_eq!(service.status()?["state"], "missing-model");
    assert!(call("models/select", target.clone()).await.is_err());
    fs::create_dir_all(&service.root)?;
    fs::write(&destination, b"abcdeg")?;
    assert!(call("models/select", target.clone()).await.is_err());
    assert_ne!(settings.snapshot()["speechModelId"], id);
    call("models/remove", target.clone()).await?;
    assert!(call("models/link", json!({"path":source})).await.is_err());
    assert!(
        call("models/remove", json!({"modelId":"../foo"}))
            .await
            .is_err()
    );
    assert!(
        call("acceleration", json!({"acceleration":"gpu:1"}))
            .await
            .is_err()
    );
    assert!(call("post-process", json!({})).await.is_err());
    fs::write(&source, b"abcdef")?;
    let linked = call("models/link", json!({"path":source})).await?;
    let active = linked["models"]
        .as_array()
        .and_then(|ms| ms.iter().find(|m| m["active"] == true))
        .ok_or("missing active")?;
    assert_eq!(active["id"], id);
    assert!(active.get("linkedFrom").is_none());
    assert!(active.get("benchmark").is_none());
    let visible = service.models(true, true)?;
    assert!(visible["models"].as_array().is_some_and(|ms| {
        ms.iter()
            .any(|m| m["id"] == id && m["linkedFrom"].is_string() && m["benchmark"].is_object())
    }));
    call("models/select", target.clone()).await?;
    call("acceleration", json!({"acceleration":"cpu"})).await?;
    call("model-unload-timeout", json!({"timeout":"immediately"})).await?;
    let saved = SettingsStore::open(&home).snapshot();
    assert_eq!(saved["speechModelId"], id);
    assert_eq!(saved["speechAcceleration"], "cpu");
    assert_eq!(saved["speechModelUnloadTimeout"], "immediately");
    assert!(service.prepare(&json!({})).is_err());
    assert_eq!(service.status()?["state"], "missing-model");
    call("models/remove", target).await?;
    assert_eq!(service.status()?["state"], "missing-model");
    assert_eq!(fs::read(&source)?, b"abcdef");
    fs::remove_dir_all(home)?;
    Ok(())
}

#[tokio::test]
async fn cancellation_waits_for_matching_transfer_and_clears_progress()
-> Result<(), Box<dyn std::error::Error>> {
    let home = std::env::temp_dir().join(format!("coop-speech-{}", crate::auth::random_hex(12)));
    let service = Arc::new(LocalSpeech::new(
        &home,
        Arc::new(SettingsStore::open(&home)),
    )?);
    let model = &service.catalog.models[0];
    let permit = service.reserve()?;
    let cancel = Arc::new(Notify::new());
    *service.download.lock() = Some((model.id.clone(), cancel.clone()));
    let guard = DownloadGuard(&service.download);
    assert_eq!(
        service.models(false, false)?["models"][0]["state"],
        "downloading"
    );
    assert!(
        service
            .clone()
            .control("models/remove", json!({"modelId":model.id}), false)
            .await
            .is_err()
    );
    let payload = json!({"modelId":model.id});
    let (_, response) = tokio::join!(
        async {
            cancel.notified().await;
            drop(guard);
            drop(permit);
        },
        service.clone().control("models/cancel", payload, false)
    );
    assert_eq!(response?["models"][0]["state"], "downloadable");
    Ok(())
}
