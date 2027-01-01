use super::*;
use crate::provider_rpc::tests::Fixture;
use coop_server_runtime::coop_sandbox::{ShadowLinkKind, shadow_home::create_shadow_link};

pub(in crate::provider_rpc) fn isolated_home() -> std::io::Result<Fixture> {
    let home = std::env::temp_dir().join(format!("provider-remove-{}", crate::random_hex(12)));
    fs::create_dir(&home)?;
    Ok(Fixture(home.canonicalize()?))
}

// Reproduce the on-disk manifest without calling prepare(), which reads host skills.
pub(in crate::provider_rpc) fn project(
    profile: &Path,
    mappings: &[(&str, &str, &str)],
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let cache = profile.join(".coop-managed-skills");
    let mut entries = Vec::new();
    for &(source, relative, snapshot) in mappings {
        let target = cache.join(snapshot);
        let link = profile.join(relative);
        fs::create_dir_all(target.join("demo"))?;
        fs::write(target.join("demo/SKILL.md"), source)?;
        fs::create_dir_all(link.parent().ok_or("missing link parent")?)?;
        create_shadow_link(&target, &link, ShadowLinkKind::Directory)?;
        entries.push(json!({"source":source,"link":relative,"snapshot":snapshot}));
    }
    fs::write(
        cache.join("manifest.json"),
        serde_json::to_vec(&json!({"version":1,"mappings":entries}))?,
    )?;
    fs::write(profile.join("settings.json"), "user settings")?;
    Ok(())
}

pub(in crate::provider_rpc) fn assert_detached(
    profile: &Path,
    mappings: &[(&str, &str, &str)],
) -> std::io::Result<()> {
    for &(source, relative, snapshot) in mappings {
        assert!(matches!(
            fs::symlink_metadata(profile.join(relative)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound
        ));
        let target = profile.join(".coop-managed-skills").join(snapshot);
        assert_eq!(fs::read_to_string(target.join("demo/SKILL.md"))?, source);
    }
    assert_eq!(
        fs::read_to_string(profile.join("settings.json"))?,
        "user settings"
    );
    Ok(())
}

#[test]
fn codex_removal_checks_install_then_detaches_all_shadow_profiles()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let home = isolated_home()?;
    let dir = write_test_package(&home.0)?;
    let install = Installation::new(&home.0);
    let profiles = home.0.join("userdata/providers/codex");
    let first = profiles.join("codex/shadow");
    let second = profiles.join("work/shadow");
    let mappings = [(".codex/skills", "skills", "codex")];
    project(&first, &mappings)?;
    assert!(install.remove().is_err());
    assert!(first.join("skills/demo/SKILL.md").is_file());

    fs::write(
        dir.join(".install-complete.json"),
        json!({"version":VERSION,"target":TARGET,"sha256":SHA}).to_string(),
    )?;
    let manifest = first.join(".coop-managed-skills/manifest.json");
    let original = fs::read(&manifest)?;
    fs::write(&manifest, "{}")?;
    assert!(matches!(
        install.remove(),
        Err(GatewayError::ServiceUnavailable { .. })
    ));
    assert!(executable(&home.0).is_some());
    assert!(first.join("skills/demo/SKILL.md").is_file());

    fs::write(manifest, original)?;
    project(&second, &mappings)?;
    assert_eq!(install.remove()?["canRemove"], false);
    assert!(!dir.try_exists()?);
    assert!(!install.root.join("active.json").try_exists()?);
    assert_detached(&first, &mappings)?;
    assert_detached(&second, &mappings)?;
    Ok(())
}
