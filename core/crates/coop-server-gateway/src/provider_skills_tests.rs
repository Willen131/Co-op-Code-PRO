use super::*;

#[test]
fn workspace_replaces_machine_skills_and_keeps_only_valid_disabled_records()
-> Result<(), Box<dyn std::error::Error>> {
    let root = fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.tmp"))?;
    let root = Path::new(root.to_str().ok_or("path")?.trim_start_matches(r"\\?\"))
        .join(format!("provider-skills-test-{}", rand::random::<u64>()));
    fs::create_dir(&root)?;
    struct Cleanup<'a>(&'a Path);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(self.0);
        }
    }
    let _cleanup = Cleanup(&root);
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
