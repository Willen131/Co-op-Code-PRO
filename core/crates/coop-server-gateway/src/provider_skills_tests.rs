use super::*;
use std::path::PathBuf;

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> io::Result<Self> {
        let root = paths::real(&std::env::temp_dir())
            .ok_or_else(|| io::Error::other("Missing temporary directory"))?
            .join(format!("provider-skills-test-{}", rand::random::<u64>()));
        fs::create_dir(&root)?;
        let fixture = Self(root);
        fs::create_dir(fixture.0.join(".git"))?;
        Ok(fixture)
    }

    fn write(&self, relative: &str, text: &str) -> io::Result<PathBuf> {
        let file = self.0.join(relative);
        fs::create_dir_all(
            file.parent()
                .ok_or_else(|| io::Error::other("Missing parent"))?,
        )?;
        fs::write(&file, text)?;
        Ok(file)
    }

    fn rows(&self) -> Result<Value, GatewayError> {
        let result = catalog(&self.0, None, &json!({"instanceId":"codex","cwd":self.0}))?;
        Ok(result["skills"].clone())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn workspace_replaces_machine_skills_and_keeps_only_valid_disabled_records()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::new()?;
    let root = fixture.0.clone();
    for dir in [
        "caches",
        "userdata",
        ".agents/skills/demo",
        ".agents/skills/paused",
    ] {
        fs::create_dir_all(root.join(dir))?;
    }
    let demo = root.join(".agents/skills/demo/SKILL.md");
    let paused = root.join(".agents/skills/paused/SKILL.md");
    let outside = root.join("SKILL.md");
    fs::write(
        &demo,
        "---\r\ndescription: 'Demo instructions'\r\n---\r\n\r\n# Demo\n",
    )?;
    fs::write(paused.with_file_name("SKILL.md.coop-disabled"), "paused")?;
    fs::write(outside.with_file_name("SKILL.md.coop-disabled"), "private")?;
    let cache = json!({"provider":{
        "skills":[{"name":"demo","path":demo,"enabled":false,"displayName":"Demo"}],
        "workspaceSnapshots":[{"cwd":root,"skills":[{"name":"builtin","path":outside,"scope":"system"}]}]
    }});
    fs::write(root.join("caches/codex.json"), serde_json::to_vec(&cache)?)?;
    let records = json!({
        (demo.to_string_lossy()):{"skill":{"name":"stale"}},
        (paused.to_string_lossy()):{"skill":{"name":"paused"}},
        (outside.to_string_lossy()):{"skill":{"name":"outside"}},
    });
    fs::write(paths::registry(&root), serde_json::to_vec(&records)?)?;
    let get = |request: Value| catalog(&root, Some(&root), &request).map_err(|e| format!("{e:?}"));
    let machine = get(json!({"instanceId":"codex"}))?;
    let rows = &machine["skills"];
    assert_eq!(rows.as_array().map(Vec::len), Some(2));
    assert_eq!(rows[0]["displayName"], "Demo");
    assert_eq!(rows[0]["disabledReason"], "disabled_by_provider");
    assert_eq!(rows[1]["name"], "paused");
    assert_eq!(rows[1]["enabled"], false);
    assert_eq!(rows[1]["canToggle"], true);
    assert!(rows[1]["updatedAtMs"].is_number());
    let workspace = get(json!({"instanceId":"codex","cwd":root}))?;
    assert_eq!(workspace["skills"][0]["name"], "builtin");
    assert_eq!(workspace["skills"][0]["canTrash"], false);
    assert_eq!(workspace["skills"][1]["name"], "demo");
    assert_eq!(workspace["skills"][1]["enabled"], true);
    assert_eq!(workspace["skills"][2]["name"], "paused");
    fs::write(paths::registry(&root), "{}")?;
    let uncached = get(json!({"instanceId":"codex","cwd":root}))?;
    assert_eq!(uncached["skills"][2]["enabled"], false);
    assert_eq!(uncached["skills"][2]["canToggle"], true);
    assert!(get(json!({"instanceId":"../../other"})).is_err());
    assert!(get(json!({"instanceId":"unknown"})).is_err());
    let read = |file: &Path, relative: Option<&str>| {
        let mut input = json!({"instanceId":"codex","skillPath":file});
        if let Some(s) = relative {
            input["relativePath"] = json!(s);
        }
        preview(&root, Some(&root), &input, relative.is_some())
    };
    let dir = demo.parent().ok_or("skill dir")?;
    fs::create_dir(dir.join("docs"))?;
    fs::write(dir.join("docs/guide.txt"), "guide")?;
    let detail = read(&demo, None)?;
    assert_eq!(detail["bodyMarkdown"], "# Demo\n");
    assert_eq!(detail["description"], "Demo instructions");
    assert_eq!(detail["bundledFiles"], json!(["docs/guide.txt"]));
    assert_eq!(read(&paused, None)?["rawContent"], "paused");
    assert_eq!(read(&demo, Some("docs/guide.txt"))?["content"], "guide");
    assert!(read(&outside, None).is_err());
    for path in [
        "../paused/SKILL.md",
        "SKILL.md",
        ".git/config",
        "docs/../SKILL.md",
        "docs/guide.txt:ads",
        "docs\\\\guide.txt",
    ] {
        assert!(read(&demo, Some(path)).is_err(), "{path}");
    }
    fs::write(dir.join("docs/guide.txt"), b"\x00")?;
    assert!(read(&demo, Some("docs/guide.txt")).is_err());
    fs::write(dir.join("docs/guide.txt"), vec![b'A'; 256 * 1024 + 1])?;
    assert!(read(&demo, Some("docs/guide.txt")).is_err());
    Ok(())
}

#[test]
fn plugin_skills_are_read_only_and_scan_depth_is_fixed() -> TestResult {
    let f = Fixture::new()?;
    let first = f.write(
        "plugins/toolkit/skills/demo/SKILL.md",
        "---\nname: alpha\n---\nDemo",
    )?;
    let paused = f.write(
        ".codex/plugins/tools/skills/paused/SKILL.md.coop-disabled",
        "Paused",
    )?;
    f.write(".agents/skills/plugins/extra/skills/tool/SKILL.md", "Body")?;
    for path in [
        "plugins/.private/skills/hidden/SKILL.md",
        "plugins/node_modules/skills/hidden/SKILL.md",
        "plugins/toolkit/skills/demo/extra/SKILL.md",
        ".agents/skills/group/extra/SKILL.md",
    ] {
        f.write(path, "Excluded")?;
    }
    let rows = f.rows()?;
    let skills = rows.as_array().ok_or("skills")?;
    assert_eq!(skills.len(), 3);
    for row in skills {
        assert_eq!(row["scope"], "plugin");
        assert_eq!(row["manageable"], false);
        assert_eq!(row["canToggle"], false);
        assert_eq!(row["canTrash"], false);
    }
    assert_eq!(rows[0]["name"], "alpha");
    assert_eq!(rows[1]["enabled"], false);
    assert_eq!(rows[2]["name"], "tool");
    for (file, body) in [
        (first, "Demo"),
        (paused.with_file_name("SKILL.md"), "Paused"),
    ] {
        let request = json!({"instanceId":"codex","cwd":f.0,"skillPath":file});
        let detail = preview(&f.0, None, &request, false)?;
        assert_eq!(detail["bodyMarkdown"], body);
        let roots = coop_server_runtime::skill_roots::collections("codex", None, None, Some(&f.0));
        assert!(!roots.is_empty());
        assert!(paths::inspect(&file, &roots).is_none());
    }
    Ok(())
}

#[test]
fn refresh_rechecks_headers_and_drops_deleted_provider_and_plugin_directories() -> TestResult {
    use std::time::{Duration, UNIX_EPOCH};
    let f = Fixture::new()?;
    let dir = ".agents/skills/edit/SKILL.md";
    let file = f.write(dir, "---\nname: one\n---\n")?;
    let previous = f.rows()?;
    assert_eq!(previous[0]["name"], "one");
    assert_eq!(previous, f.rows()?);
    f.write(dir, "---\nname: two\n---\n")?;
    fs::File::options()
        .write(true)
        .open(&file)?
        .set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_000))?;
    assert_eq!(f.rows()?[0]["name"], "two");
    let plugin = f.write("plugins/toolkit/skills/demo/SKILL.md", "Body")?;
    let cache = json!({"skills":[
        {"path":file,"name":"cached"},
        {"path":plugin,"name":"demo","scope":"plugin"},
    ]});
    f.write("caches/codex.json", &cache.to_string())?;
    assert_eq!(f.rows()?[0]["name"], "cached");
    fs::rename(file.parent().ok_or("edit")?, f.0.join("moved"))?;
    fs::remove_file(&plugin)?;
    assert_eq!(f.rows()?, json!([]));
    fs::rename(f.0.join("moved"), file.parent().ok_or("edit")?)?;
    assert_eq!(f.rows()?[0]["name"], "cached");
    Ok(())
}

#[cfg(windows)]
#[test]
fn drive_aliases_match_one_snapshot_and_keep_unc_remote() -> TestResult {
    let f = Fixture::new()?;
    let file = f.write(".agents/skills/demo/SKILL.md", "Demo")?;
    let alias = format!(
        "/{}",
        file.to_string_lossy().replace('\\', "/").to_lowercase()
    );
    let cwd = format!(r"\\?\{}", f.0.to_string_lossy().to_uppercase());
    let cache =
        json!({"workspaceSnapshots":[{"cwd":cwd,"skills":[{"name":"snapshot","path":alias}]}]});
    f.write("caches/codex.json", &cache.to_string())?;
    let rows = f.rows()?;
    assert_eq!(rows.as_array().map(Vec::len), Some(1));
    assert_eq!(rows[0]["name"], "snapshot");
    assert_eq!(rows[0]["manageable"], true);
    let request = json!({"instanceId":"codex","cwd":cwd,"skillPath":alias});
    assert_eq!(
        preview(&f.0, None, &request, false)?["bodyMarkdown"],
        "Demo"
    );
    let unc = r"\\?\UNC\Server\Share\SKILL.md";
    assert!(!paths::valid(Path::new(paths::normalize(unc))));
    assert_eq!(paths::path_key(unc), r"\\server\share\skill.md");
    assert_eq!(
        paths::path_key(unc),
        paths::path_key("//Server/Share/SKILL.md")
    );
    assert!(!paths::valid(Path::new(paths::normalize(
        r"\\?\GLOBALROOT\Device\path"
    ))));
    Ok(())
}

#[cfg(any(windows, unix))]
#[test]
fn symlinks_respect_path_components_and_disabled_state() -> TestResult {
    #[cfg(unix)]
    use std::os::unix::fs::symlink as symlink_dir;
    #[cfg(windows)]
    use std::os::windows::fs::symlink_dir;
    let f = Fixture::new()?;
    let doc = f.write(".agents/skills/.internal/demo/SKILL.md", "Body")?;
    let outside = f.write(".agents/skills-other/demo/SKILL.md", "Private")?;
    let base = f.0.join(".agents/skills");
    let alias = base.join("Alias");
    symlink_dir(doc.parent().ok_or("demo")?, &alias)?;
    symlink_dir(outside.parent().ok_or("outside")?, base.join("escape"))?;
    let cwd = if cfg!(windows) {
        f.0.to_string_lossy().to_ascii_uppercase()
    } else {
        f.0.to_string_lossy().into_owned()
    };
    let input = json!({"instanceId":"codex","cwd":cwd,"skillPath":alias.join("SKILL.md")});
    let rows = catalog(&f.0, None, &input)?;
    assert_eq!(rows["skills"].as_array().map(Vec::len), Some(1));
    assert_eq!(rows["skills"][0]["name"], "Alias");
    assert_eq!(rows["skills"][0]["canToggle"], true);
    assert_eq!(preview(&f.0, None, &input, false)?["bodyMarkdown"], "Body");
    fs::rename(&alias, base.join("Alias.coop-disabled"))?;
    assert_eq!(f.rows()?[0]["enabled"], false);
    assert_eq!(preview(&f.0, None, &input, false)?["bodyMarkdown"], "Body");
    Ok(())
}
