use super::*;
use serde_json::json;

#[test]
fn managed_codex_uses_only_the_verified_instance_profile() -> Result<(), Box<dyn std::error::Error>> {
    let mut entries = json!({});
    for driver in crate::built_in_provider_drivers() {
        entries[driver.metadata().driver_kind] = json!({"enabled":false});
    }
    for id in ["codex", "personal", "work"] {
        entries[id] = json!({
            "enabled": true, "driver":"codex",
            "config":{"setupMode":"managed","binaryPath":"codex"}
        });
    }
    let binary = std::env::current_exe()?;
    for (id, mode) in [("custom", "managed"), ("local", "existing")] {
        entries[id] = json!({
            "enabled":true,"driver":"codex","config":{"binaryPath":binary,"setupMode":mode}
        });
    }
    let settings = json!({"providerInstances": entries});
    let profiles = ["personal", "work"].map(|id| {
        (id.to_owned(), (binary.clone(), binary.with_file_name(id)))
    }).into();
    let (programs, meta) = StartupBinaries::default().discover(&settings, None, None, &profiles);
    assert!(!programs.contains_key("codex"));
    for id in ["personal", "work"] {
        let profile = meta.get(id).ok_or("missing managed profile")?;
        assert_eq!(profile.home_path, Some(binary.with_file_name(id)));
        assert!(profile.shadow_home_path.is_none());
        assert_eq!(programs.get(id).ok_or("missing managed binary")?.path, binary);
    }
    for id in ["custom", "local"] {
        assert_eq!(programs.get(id).ok_or("missing explicit binary")?.path, binary);
    }
    Ok(())
}
