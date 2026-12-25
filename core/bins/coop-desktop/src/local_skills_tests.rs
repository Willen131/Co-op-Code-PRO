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
            ][..],
        ),
    ] {
        for folder in folders {
            let dir = base.join(folder).join("skills").join("本地示例");
            fs::create_dir_all(&dir)?;
            let path = dir.join("SKILL.md");
            fs::write(&path, format!("---\ndescription: {folder}\n---\nBody"))?;
            rows.push(json!({"path":path,"name":"本地示例"}));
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
    let list = json!({"action":"list","cwd":f.0.join("sub"),"skills":rows});
    let scanned = check(&f.request("list"))?;
    let scanned = scanned.as_array().ok_or("missing disk skills")?;
    assert_eq!(scanned.iter().filter(|s| s["scope"] == "user").count(), 11);
    assert_eq!(
        scanned.iter().filter(|s| s["scope"] == "project").count(),
        10
    );
    let items = check(&list)?;
    let items = items.as_array().ok_or("missing rows")?;
    assert_eq!(items.len(), 21);
    for skill in items {
        assert_eq!(skill["manageable"], true);
        let read = json!({"action":"detail","cwd":f.0.join("sub"),"skill":skill});
        let expected = if skill["name"] == "demo" {
            "# Body"
        } else {
            "Body"
        };
        assert_eq!(check(&read)?["bodyMarkdown"], expected);
    }
    let mut request = f.request("disable");
    request["skill"] = items[0].clone();
    assert_eq!(check(&request)?, true);
    assert_eq!(check(&list)?[0]["enabled"], false);
    request["action"] = json!("enable");
    assert_eq!(check(&request)?, true);
    assert_eq!(check(&list)?[0]["enabled"], true);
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
