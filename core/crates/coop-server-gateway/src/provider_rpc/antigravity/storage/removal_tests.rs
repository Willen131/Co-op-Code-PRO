use super::*;
use install::removal_tests::{assert_detached, isolated_home, project};

#[test]
fn antigravity_removal_checks_layout_then_detaches_all_profiles()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let home = isolated_home()?;
    let root = root(&home.0);
    let dir = root.join("1.6.2").join(acp_catalog::target());
    fs::create_dir_all(&dir)?;
    let exe = dir.join(NAME);
    fs::write(&exe, b"fixture")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o700))?;
    }
    fs::write(root.join("active.json"), r#"{"version":"1.6.2"}"#)?;
    fs::write(
        dir.join(MARKER),
        json!({"version":"1.6.2","platform":acp_catalog::target(),"entrypoint":NAME,
            "agentId":"antigravity-acp","sha256":"b".repeat(64)})
        .to_string(),
    )?;
    assert!(managed(&home.0, &exe));
    let profiles = home.0.join("userdata/providers/antigravity");
    let first = profiles.join("antigravity");
    let second = profiles.join("work");
    let mappings = [
        (".gemini/config/skills", "config/skills", "gemini"),
        (
            ".gemini/antigravity-cli/skills",
            "antigravity-cli/skills",
            "cli",
        ),
        (
            ".agents/skills",
            "config/plugins/coop-user-agents-skills/skills",
            "agents",
        ),
    ];
    project(&first, &mappings)?;
    let foreign = dir.join("foreign");
    fs::write(&foreign, "user data")?;
    assert!(matches!(
        remove(&home.0),
        Err(GatewayError::Forbidden { .. })
    ));
    assert!(first.join("config/skills/demo/SKILL.md").is_file());
    fs::remove_file(foreign)?;

    let manifest = first.join(".coop-managed-skills/manifest.json");
    let original = fs::read(&manifest)?;
    fs::write(&manifest, "{}")?;
    assert!(matches!(
        remove(&home.0),
        Err(GatewayError::ServiceUnavailable { .. })
    ));
    assert!(managed(&home.0, &exe));
    assert!(first.join("config/skills/demo/SKILL.md").is_file());

    fs::write(manifest, original)?;
    project(&second, &mappings)?;
    remove(&home.0)?;
    assert!(!dir.try_exists()?);
    assert!(!root.join("active.json").try_exists()?);
    assert_detached(&first, &mappings)?;
    assert_detached(&second, &mappings)?;
    Ok(())
}
