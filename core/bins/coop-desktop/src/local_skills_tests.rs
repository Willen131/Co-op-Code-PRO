use super::*;
use std::path::PathBuf;

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> io::Result<Self> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)
            .ok_or_else(|| io::Error::other("Workspace missing"))?
            .join(".tmp")
            .join(format!("local-skills-test-{}", rand::random::<u64>()));
        fs::create_dir_all(&root)?;
        let test = Self(root);
        fs::create_dir_all(test.0.join(".agents/skills/demo/assets"))?;
        fs::create_dir_all(test.0.join("sub"))?;
        fs::create_dir_all(test.0.join("userdata"))?;
        fs::write(test.0.join(".git"), "gitdir: synthetic")?;
        fs::write(test.file(), "---\r\ndescription: 'Demo'\r\n---\r\n\n# Body")?;
        Ok(test)
    }
    fn file(&self) -> PathBuf {
        self.0.join(".agents/skills/demo/SKILL.md")
    }
    fn request(&self, action: &str) -> Value {
        json!({"cwd":self.0.join("sub"),"action":action,"provider":"codex","skill":{"name":"demo","path":self.file()}})
    }
    fn call(&self, request: &Value) -> Result<Value, String> {
        run(
            &self.0,
            None,
            request,
            |_| Err("Unexpected dialog".into()),
            |_| Err("Unexpected trash".into()),
        )
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn disable_detail_and_restore_from_registry() -> TestResult {
    let f = Fixture::new()?;
    let dir = f.0.join(".agents/skills/demo");
    fs::write(dir.join("assets/guide.md"), "docs")?;
    fs::create_dir(dir.join("node_modules"))?;
    fs::write(dir.join("node_modules/skip"), "skip")?;
    let mut list = f.request("list");
    list["skills"] = json!([list["skill"], list["skill"]]);
    let rows = f.call(&list)?;
    assert_eq!(rows.as_array().map(Vec::len), Some(1));
    assert_eq!(rows[0]["canToggle"], true);
    assert_eq!(f.call(&f.request("disable"))?, true);
    assert!(f.call(&f.request("disable")).is_err());
    assert!(!f.file().exists());
    assert_eq!(f.call(&f.request("list"))?[0]["enabled"], false);
    let detail = f.call(&f.request("detail"))?;
    assert_eq!(detail["bodyMarkdown"], "# Body");
    assert_eq!(detail["description"], "Demo");
    assert_eq!(detail["bundledFiles"], json!(["assets/guide.md"]));
    assert!(detail["updatedAtMs"].is_number());
    assert_eq!(detail["enabled"], false);
    let edited = "---\ndescription: 修改后的说明\n---\n# Edited\n";
    fs::write(f.file().with_file_name("SKILL.md.coop-disabled"), edited)?;
    let refreshed = f.call(&f.request("detail"))?;
    assert_eq!(refreshed["description"], "修改后的说明");
    assert_eq!(refreshed["rawContent"], edited);
    assert_eq!(refreshed["bodyMarkdown"], "# Edited\n");
    assert_eq!(f.call(&f.request("enable"))?, true);
    assert_eq!(fs::read_to_string(f.file())?, edited);
    assert_eq!(f.call(&list)?[0]["enabled"], true);
    assert_eq!(fs::read_to_string(paths::registry(&f.0))?, "{}");
    assert_eq!(f.call(&f.request("list"))?[0]["enabled"], true);
    Ok(())
}

#[test]
fn disk_skills_without_provider_or_registry_round_trip() -> TestResult {
    let f = Fixture::new()?;
    let dir = f.0.join(".codex/skills/paused");
    fs::create_dir_all(&dir)?;
    fs::write(
        dir.join("SKILL.md.coop-disabled"),
        "---\nname: paused-tool\ndescription: 'Offline'\n---\nBody",
    )?;
    for skip in [".system", "nested/child"] {
        let dir = f.0.join(".codex/skills").join(skip);
        fs::create_dir_all(&dir)?;
        fs::write(dir.join("SKILL.md"), "skip")?;
    }
    let rows = f.call(&f.request("list"))?;
    let rows = rows.as_array().ok_or("missing skills")?;
    assert_eq!(rows.len(), 2);
    let paused = rows
        .iter()
        .find(|s| s["name"] == "paused-tool")
        .ok_or("missing paused skill")?;
    assert_eq!(paused["description"], "Offline");
    assert_eq!(paused["enabled"], false);
    assert_eq!(paused["canToggle"], true);
    assert_eq!(
        Path::new(paused["path"].as_str().ok_or("missing path")?),
        dir.join("SKILL.md")
    );
    let mut request = f.request("enable");
    request["skill"] = paused.clone();
    assert_eq!(f.call(&request)?, true);
    assert!(dir.join("SKILL.md").is_file());
    request["action"] = json!("disable");
    assert_eq!(f.call(&request)?, true);
    assert!(dir.join("SKILL.md.coop-disabled").is_file());
    let mut list = f.request("list");
    list["skills"] = json!([{
        "name":"from-provider",
        "path":dir.join("SKILL.md.coop-disabled").to_string_lossy().replace('\\', "/")
    }]);
    let merged = f.call(&list)?;
    assert_eq!(merged.as_array().map(Vec::len), Some(2));
    assert_eq!(merged[0]["enabled"], false);
    assert_eq!(merged[0]["canToggle"], true);
    assert_eq!(merged[0]["name"], "from-provider");
    request["action"] = json!("enable");
    request["skill"] = merged[0].clone();
    assert_eq!(f.call(&request)?, true);
    assert_eq!(fs::read_to_string(paths::registry(&f.0))?, "{}");
    Ok(())
}

#[test]
fn plugin_details_are_read_only_and_deleted_folders_leave_the_list() -> TestResult {
    let f = Fixture::new()?;
    let dir = f.0.join(".agents/plugins/kit/skills/scan");
    fs::create_dir_all(&dir)?;
    let path = dir.join("SKILL.md");
    fs::write(&path, "---\nname: scan\n---\nPlugin body")?;
    let rows = f.call(&f.request("list"))?;
    let plugin = rows
        .as_array()
        .ok_or("skills")?
        .iter()
        .find(|row| row["scope"] == "plugin")
        .ok_or("missing plugin")?;
    assert_eq!(plugin["name"], "scan");
    assert_eq!(plugin["manageable"], false);
    let mut request = f.request("detail");
    request["skill"] = plugin.clone();
    assert_eq!(f.call(&request)?["bodyMarkdown"], "Plugin body");
    request["skill"]["scope"] = json!("project");
    request["action"] = json!("disable");
    assert!(f.call(&request).is_err());
    assert_eq!(
        fs::read_to_string(&path)?,
        "---\nname: scan\n---\nPlugin body"
    );
    let mut list = f.request("list");
    list["skills"] = rows;
    fs::rename(&dir, f.0.join("plugin-moved"))?;
    fs::rename(f.file().parent().ok_or("demo")?, f.0.join("demo-moved"))?;
    assert_eq!(f.call(&list)?, json!([]));
    Ok(())
}

#[test]
fn reject_untrusted_paths_protected_scopes_and_wrong_environment() -> TestResult {
    let f = Fixture::new()?;
    let mut request = f.request("detail");
    assert_eq!(manage(&f.0, "host", &request)?, Value::Null);
    for path in [
        f.0.join("sub/../.agents/skills/demo/SKILL.md"),
        f.0.join("SKILL.md"),
        PathBuf::from(r"\\example\demo\SKILL.md"),
        f.0.join(".agents/skills/demo/assets/SKILL.md"),
    ] {
        request["skill"]["path"] = json!(path);
        assert_eq!(f.call(&request)?, Value::Null);
    }
    let mut disable = f.request("disable");
    disable["skill"]["scope"] = "Plugin".into();
    assert!(f.call(&disable).is_err());
    assert!(f.file().is_file());
    Ok(())
}

#[test]
fn trash_requires_confirmation_and_rechecks_target() -> TestResult {
    let f = Fixture::new()?;
    let req = f.request("trash");
    assert_eq!(
        run(
            &f.0,
            None,
            &req,
            |_| Ok(false),
            |_| Err("unexpected".into())
        )?,
        false
    );
    assert!(f.file().is_file());
    let moved = f.0.join("moved");
    let result = run(
        &f.0,
        None,
        &req,
        |p| {
            fs::rename(p, &moved)
                .map(|_| true)
                .map_err(|e| e.to_string())
        },
        |_| Err("unexpected".into()),
    );
    assert_eq!(result, Err(CHANGED.into()));
    fs::rename(&moved, f.file())?;
    let replaced = run(
        &f.0,
        None,
        &req,
        |p| {
            fs::write(p, "changed during confirmation")
                .map(|_| true)
                .map_err(|e| e.to_string())
        },
        |_| Err("unexpected".into()),
    );
    assert_eq!(replaced, Err(CHANGED.into()));
    assert!(run(&f.0, None, &req, |_| Ok(true), |_| Ok(())).is_err());
    assert_eq!(
        run(
            &f.0,
            None,
            &req,
            |_| Ok(true),
            |p| fs::rename(p, &moved).map_err(|e| e.to_string())
        )?,
        true
    );
    assert!(moved.is_file());
    assert_eq!(f.call(&f.request("detail"))?, Value::Null);
    fs::rename(&moved, f.file())?;
    assert_eq!(
        f.call(&f.request("detail"))?["rawContent"],
        "changed during confirmation"
    );
    assert_eq!(f.call(&f.request("disable"))?, true);
    assert_eq!(f.call(&f.request("list"))?[0]["enabled"], false);
    assert_eq!(
        run(
            &f.0,
            None,
            &req,
            |_| Ok(true),
            |p| { fs::rename(p, &moved).map_err(|e| e.to_string()) }
        )?,
        true
    );
    assert_eq!(f.call(&f.request("list"))?, json!([]));
    assert_eq!(fs::read_to_string(paths::registry(&f.0))?, "{}");
    fs::rename(&moved, f.file())?;
    assert_eq!(f.call(&f.request("detail"))?["enabled"], true);
    Ok(())
}

#[test]
fn provider_rows_are_manageable_only_in_this_workspace_or_its_home() -> TestResult {
    let f = Fixture::new()?;
    let user = f.0.join("user");
    let mut rows = Vec::new();
    for (base, folders) in [
        (
            &user,
            &[
                ".codex",
                ".claude",
                ".agents",
                ".gemini",
                ".opencode",
                ".cursor",
                ".claw",
                ".factory",
                ".gemini/config",
                ".gemini/antigravity-cli",
                ".config/opencode",
                ".grok",
                ".fx",
                ".kiro",
                ".pi/agent",
                ".muse",
            ][..],
        ),
        (
            &f.0,
            &[
                ".codex",
                ".claude",
                ".agents",
                ".gemini",
                ".opencode",
                ".cursor",
                ".claw",
                ".factory",
                ".agent",
                ".grok",
                ".fx",
                ".kiro",
                ".pi",
                ".muse",
            ][..],
        ),
    ] {
        for folder in folders {
            let dir = base.join(folder).join("skills").join("本地示例");
            fs::create_dir_all(&dir)?;
            let path = dir.join("SKILL.md");
            fs::write(&path, format!("---\ndescription: {folder}\n---\nBody"))?;
            rows.push(json!({"path":path,"name":"本地示例","shortDescription":"provider"}));
        }
    }
    let check = |payload: &Value| {
        run(
            &f.0,
            Some(&user),
            payload,
            |_| Err("dialog".into()),
            |_| Err("trash".into()),
        )
    };
    let cases: [(&str, &[&str], &[&str]); 11] = [
        ("codex", &[".codex", ".agents"], &[".codex", ".agents"]),
        ("claudeAgent", &[".claude"], &[".claude"]),
        ("cursor", &[".cursor", ".agents"], &[".cursor", ".agents"]),
        ("grok", &[".grok", ".agents"], &[".grok", ".agents"]),
        ("fx", &[".fx", ".agents"], &[".fx", ".agents"]),
        (
            "opencode",
            &[".config/opencode", ".agents", ".opencode", ".claude"],
            &[".opencode", ".agents", ".claude"],
        ),
        (
            "antigravity",
            &[".gemini/config", ".gemini/antigravity-cli"],
            &[".gemini", ".agents", ".agent"],
        ),
        ("kiro", &[".kiro", ".agents"], &[".kiro", ".agents"]),
        ("pi", &[".pi/agent", ".agents"], &[".pi", ".agents"]),
        ("muse", &[".muse", ".agents"], &[".muse", ".agents"]),
        ("acpRegistry", &[".agents"], &[".agents"]),
    ];
    let mut tested = cases.map(|(driver, _, _)| driver);
    let mut builtins = coop_server_runtime::BUILT_IN_USAGE_DRIVER_KINDS;
    tested.sort_unstable();
    builtins.sort_unstable();
    assert_eq!(tested, builtins);
    for (driver, homes, projects) in cases {
        let mut expected = Vec::new();
        for (base, folders, scope) in [(&user, homes, "user"), (&f.0, projects, "project")] {
            for folder in folders {
                expected.push((base.join(folder).join("skills/本地示例/SKILL.md"), scope));
            }
        }
        if projects.contains(&".agents") {
            expected.push((f.file(), "project"));
        }
        expected.sort_unstable();
        let mut list = json!({"action":"list","cwd":f.0.join("sub"),"provider":driver});
        let scanned = check(&list)?;
        list["skills"] = json!(rows);
        let merged = check(&list)?;
        for result in [&scanned, &merged] {
            let mut actual = Vec::new();
            for item in result.as_array().ok_or("missing skills")? {
                assert_eq!(item["manageable"], true, "{driver}");
                assert_eq!(item["canToggle"], true, "{driver}");
                assert_eq!(item["enabled"], true, "{driver}");
                actual.push((
                    PathBuf::from(item["path"].as_str().ok_or("missing path")?),
                    item["scope"].as_str().ok_or("missing scope")?,
                ));
            }
            actual.sort_unstable();
            assert_eq!(actual, expected, "{driver}");
        }
        let items = merged.as_array().ok_or("missing rows")?;
        let mut request = f.request("detail");
        request["provider"] = driver.into();
        for skill in items {
            request["skill"] = skill.clone();
            let expected_body = if Path::new(skill["path"].as_str().ok_or("path")?) == f.file() {
                assert_eq!(skill["name"], "demo");
                "# Body"
            } else {
                assert_eq!(skill["name"], "本地示例");
                assert_eq!(skill["description"], "provider");
                "Body"
            };
            assert_eq!(check(&request)?["bodyMarkdown"], expected_body, "{driver}");
        }
        let foreign = if driver == "codex" {
            ".claude"
        } else {
            ".codex"
        };
        let path = user.join(foreign).join("skills/本地示例/SKILL.md");
        request["skill"] = json!({"path":path,"name":"本地示例"});
        assert_eq!(check(&request)?, Value::Null, "{driver}");
        request["action"] = json!("disable");
        assert_eq!(check(&request), Err(CHANGED.into()), "{driver}");
        assert!(path.is_file(), "{driver}");
        request["skill"] = items[0].clone();
        assert_eq!(check(&request)?, true, "{driver}");
        assert_eq!(check(&list)?[0]["enabled"], false, "{driver}");
        request["action"] = json!("enable");
        assert_eq!(check(&request)?, true, "{driver}");
        assert_eq!(check(&list)?[0]["enabled"], true, "{driver}");
    }
    Ok(())
}

#[test]
fn detail_limits_active_and_disabled_documents_by_byte_length() -> TestResult {
    let f = Fixture::new()?;
    let request = f.request("detail");
    let exact = "é".repeat(128 * 1024);
    fs::write(f.file(), &exact)?;
    assert_eq!(f.call(&request)?["rawContent"], exact);
    let oversized = format!("{exact}x");
    fs::write(f.file(), &oversized)?;
    assert_eq!(f.call(&request)?, Value::Null);
    assert_eq!(f.call(&f.request("disable"))?, true);
    assert_eq!(f.call(&request)?, Value::Null);
    let disabled = f.file().with_file_name("SKILL.md.coop-disabled");
    assert_eq!(fs::read_to_string(&disabled)?, oversized);
    fs::write(&disabled, "binary\0data")?;
    assert_eq!(f.call(&request)?, Value::Null);
    fs::write(&disabled, &exact)?;
    assert_eq!(f.call(&request)?["rawContent"], exact);
    Ok(())
}

#[test]
fn detail_counts_empty_directories_against_one_bundle_budget() -> TestResult {
    let f = Fixture::new()?;
    let assets = f.0.join(".agents/skills/demo/assets");
    fs::create_dir(assets.join("nested"))?;
    fs::write(assets.join("nested/guide.md"), "guide")?;
    // SKILL.md, assets, nested and 497 empty directories consume all 500 entries.
    for i in 0..497 {
        fs::create_dir(assets.join(format!("empty-{i}")))?;
    }
    let request = f.request("detail");
    assert_eq!(f.call(&request)?["bundledFiles"], json!([]));
    fs::remove_dir(assets.join("empty-0"))?;
    assert_eq!(
        f.call(&request)?["bundledFiles"],
        json!(["assets/nested/guide.md"])
    );
    Ok(())
}

#[test]
fn conflicting_files_are_read_only_and_bundles_are_bounded() -> TestResult {
    let f = Fixture::new()?;
    for i in 0..55 {
        fs::write(
            f.0.join(format!(".agents/skills/demo/assets/doc-{i:02}")),
            "",
        )?;
    }
    fs::write(
        f.file().with_file_name("SKILL.md.coop-disabled"),
        "conflict",
    )?;
    let mut list = f.request("list");
    list["skills"] = json!([list["skill"]]);
    assert_eq!(f.call(&list)?[0]["manageable"], false);
    assert!(f.call(&f.request("disable")).is_err());
    let detail = f.call(&f.request("detail"))?;
    assert_eq!(detail["bundledFiles"].as_array().map(Vec::len), Some(50));
    assert_eq!(detail["bundledFiles"][49], "assets/doc-49");
    Ok(())
}

#[cfg(windows)]
#[test]
fn registry_replace_failure_rolls_back_file_rename() -> TestResult {
    use std::os::windows::fs::OpenOptionsExt;
    let f = Fixture::new()?;
    let registry = paths::registry(&f.0);
    fs::write(&registry, "{}")?;
    let _locked = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&registry)?;
    assert!(f.call(&f.request("disable")).is_err());
    assert!(f.file().is_file());
    assert_eq!(fs::read_to_string(registry)?, "{}");
    assert_eq!(fs::read_dir(f.0.join("userdata"))?.count(), 1);
    Ok(())
}
