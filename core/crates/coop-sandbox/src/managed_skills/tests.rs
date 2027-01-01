use super::*;
use crate::unlink_internal_links;

struct Fixture(PathBuf);

impl Fixture {
    fn new(name: &str) -> io::Result<Self> {
        let dir =
            std::env::temp_dir().join(format!("managed-skills-{}-{name}", std::process::id()));
        fs::create_dir(&dir)?;
        Ok(Self(fs::canonicalize(&dir)?))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = unlink_internal_links(&self.0);
        let _ = snapshot::discard(&self.0);
    }
}

fn package(dir: &Path, text: &str) -> io::Result<()> {
    fs::create_dir_all(dir.join("demo/scripts"))?;
    fs::write(dir.join("demo/scripts/tool.py"), "print(1)")?;
    fs::write(dir.join("demo/SKILL.md"), text)
}

#[test]
fn missing_collections_leave_local_directories_and_reject_redirected_parents()
-> Result<(), Box<dyn std::error::Error>> {
    let f = Fixture::new("parents")?;
    let root = std::env::temp_dir().join(f.0.file_name().ok_or("missing fixture name")?);
    let profile = root.join("profile");
    let local = profile.join("config/skills");
    let agy = ManagedSkills::Antigravity;
    package(&local, "local")?;
    agy.prepare_from(&root, &profile)?;
    assert!(lstat_optional(&profile.join(CACHE))?.is_none());
    let outside = root.join("outside");
    fs::create_dir(&outside)?;
    let plugins = profile.join("config/plugins");
    create_shadow_link(&outside, &plugins, ShadowLinkKind::Directory)?;
    package(&root.join(".agents/skills"), "agents")?;
    assert!(agy.prepare_from(&root, &profile).is_err());
    assert_eq!(fs::read_dir(&outside)?.count(), 0);
    remove_entry_without_following(&plugins)?;
    agy.prepare_from(&root, &profile)?;
    agy.prepare_from(&root, &profile)?;
    agy.detach(&profile)?;
    assert_eq!(fs::read_to_string(local.join("demo/SKILL.md"))?, "local");
    Ok(())
}

#[test]
fn antigravity_only_projects_skill_packages_and_detaches_on_removal() -> io::Result<()> {
    let f = Fixture::new("agy")?;
    let host = f.0.join("host");
    let profile = f.0.join("userdata/providers/antigravity/work");
    let agy = ManagedSkills::Antigravity;
    let pairs = [
        (".gemini/config/skills", "config/skills"),
        (".gemini/antigravity-cli/skills", "antigravity-cli/skills"),
        (
            ".agents/skills",
            "config/plugins/coop-user-agents-skills/skills",
        ),
    ];
    for (src, _) in pairs {
        package(&host.join(src), src)?;
        fs::write(host.join(src).join("auth.json"), "private")?;
        fs::write(host.join(src).join("demo/mcp.json"), "private")?;
    }
    package(&host.join(".codex/skills"), "other")?;
    fs::write(host.join(".gemini/config/settings.json"), "private")?;
    agy.prepare_from(&host, &profile)?;
    let mounted = agy.snapshot_roots(&profile)?;
    assert_eq!(mounted.len(), pairs.len());
    for (link, target) in mounted {
        assert!(target.starts_with(profile.join(CACHE)));
        assert_eq!(fs::canonicalize(link)?, fs::canonicalize(target)?);
    }
    assert!(!profile.join("config/settings.json").exists());
    assert!(!profile.join("skills").exists());
    fs::write(profile.join("auth.json"), "local")?;
    for (src, dst) in pairs {
        let link = profile.join(dst);
        assert!(is_symlink_or_reparse_point(&fs::symlink_metadata(&link)?));
        assert_eq!(fs::read_to_string(link.join("demo/SKILL.md"))?, src);
        assert!(!link.join("auth.json").exists());
        assert!(!link.join("demo/mcp.json").exists());
        assert_ne!(fs::canonicalize(&link)?, fs::canonicalize(host.join(src))?);
    }
    agy.detach_all(&f.0)?;
    assert!(agy.snapshot_roots(&profile)?.is_empty());
    for (src, dst) in pairs {
        assert!(lstat_optional(&profile.join(dst))?.is_none());
        assert_eq!(
            fs::read_to_string(host.join(src).join("demo/SKILL.md"))?,
            src
        );
    }
    assert_eq!(fs::read_to_string(profile.join("auth.json"))?, "local");
    agy.prepare_from(&host, &profile)?;
    assert!(profile.join("config/skills/demo/SKILL.md").is_file());
    Ok(())
}

#[test]
fn codex_repairs_dangling_links_and_preserves_host_after_local_changes() -> io::Result<()> {
    let f = Fixture::new("codex")?;
    let profile = f.0.join("shadow");
    let src = f.0.join(".codex/skills");
    let link = profile.join("skills");
    let codex = ManagedSkills::Codex;
    package(&src, "original")?;
    package(&f.0.join(".agents/skills"), "other")?;
    for name in [
        "config.toml",
        "auth.json",
        "sessions",
        "hooks",
        "rules",
        "mcp.json",
    ] {
        fs::write(f.0.join(".codex").join(name), "private")?;
    }
    codex.prepare_from(&f.0, &profile)?;
    assert_eq!(fs::read_dir(&profile)?.count(), 2);
    let doc = link.join("demo/SKILL.md");
    assert!(fs::metadata(&doc)?.permissions().readonly());
    assert_eq!(
        fs::read_to_string(link.join("demo/scripts/tool.py"))?,
        "print(1)"
    );
    let original = src.join("demo/SKILL.md");
    fs::set_permissions(&doc, fs::metadata(&original)?.permissions())?;
    fs::write(&doc, "local")?;
    assert_eq!(fs::read_to_string(&original)?, "original");
    assert!(!fs::metadata(&original)?.permissions().readonly());
    fs::write(&original, "updated")?;
    codex.prepare_from(&f.0, &profile)?;
    assert_eq!(fs::read_to_string(&doc)?, "updated");
    snapshot::discard(&fs::canonicalize(&link)?)?;
    assert!(!doc.exists());
    codex.prepare_from(&f.0, &profile)?;
    assert_eq!(fs::read_to_string(&doc)?, "updated");
    fs::remove_dir_all(src)?;
    codex.prepare_from(&f.0, &profile)?;
    assert!(lstat_optional(&link)?.is_none());
    Ok(())
}

#[test]
fn rejects_unowned_paths_hardlinks_and_tampered_manifests() -> Result<(), Box<dyn std::error::Error>>
{
    let f = Fixture::new("unsafe")?;
    let codex = ManagedSkills::Codex;
    let src = f.0.join(".codex/skills");
    let profile = f.0.join("shadow");
    let link = profile.join("skills");
    let outside = f.0.join("private");
    package(&outside, "private")?;
    fs::create_dir(f.0.join(".codex"))?;
    create_shadow_link(&outside, &src, ShadowLinkKind::Directory)?;
    assert!(codex.prepare_from(&f.0, &profile).is_err());
    remove_entry_without_following(&src)?;
    package(&src, "safe")?;
    fs::create_dir_all(&link)?;
    fs::write(link.join("kept"), "local")?;
    assert!(codex.prepare_from(&f.0, &profile).is_err());
    assert_eq!(fs::read_to_string(link.join("kept"))?, "local");
    fs::rename(&link, profile.join("local"))?;
    create_shadow_link(
        &outside,
        &src.join("demo/escape"),
        ShadowLinkKind::Directory,
    )?;
    let hard = src.join("demo/secret");
    fs::hard_link(outside.join("demo/SKILL.md"), &hard)?;
    assert!(codex.prepare_from(&f.0, &profile).is_err());
    fs::remove_file(hard)?;
    codex.prepare_from(&f.0, &profile)?;
    assert!(lstat_optional(&link.join("demo/escape"))?.is_none());
    remove_entry_without_following(&link)?;
    create_shadow_link(&outside, &link, ShadowLinkKind::Directory)?;
    assert!(codex.snapshot_roots(&profile).is_err());
    assert!(codex.prepare_from(&f.0, &profile).is_err());
    assert!(codex.detach(&profile).is_err());
    assert_eq!(fs::read_to_string(link.join("demo/SKILL.md"))?, "private");
    remove_entry_without_following(&link)?;
    fs::write(
        profile.join(CACHE).join(MANIFEST),
        r#"{"link":"../private"}"#,
    )?;
    assert!(codex.prepare_from(&f.0, &profile).is_err());
    assert!(lstat_optional(&link)?.is_none());
    assert!(codex.snapshot_roots(&profile).is_err());
    assert_eq!(
        fs::read_to_string(outside.join("demo/SKILL.md"))?,
        "private"
    );
    Ok(())
}
