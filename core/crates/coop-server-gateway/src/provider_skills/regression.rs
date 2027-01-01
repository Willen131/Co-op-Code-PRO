use super::*;
use std::path::PathBuf;
type ResultTest = Result<(), Box<dyn std::error::Error>>;

struct Home(PathBuf);
impl Home {
    fn new() -> io::Result<Self> {
        let dir = paths::real(&std::env::temp_dir())
            .ok_or_else(|| io::Error::other("temp"))?
            .join(format!("skill-instance-{}", rand::random::<u64>()));
        fs::create_dir(&dir)?;
        Ok(Self(dir))
    }
    fn write(&self, relative: &str, content: &str) -> io::Result<PathBuf> {
        let path = self.0.join(relative);
        fs::create_dir_all(path.parent().ok_or_else(|| io::Error::other("parent"))?)?;
        fs::write(&path, content)?;
        Ok(path)
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn workspace_refresh_and_preview_share_one_profile() -> ResultTest {
    let h = Home::new()?;
    let settings = json!({"providerInstances":{
        "work":{"driver":"claudeAgent","config":{"homePath":h.0.join("work")}},
        "other":{"driver":"claudeAgent","config":{"homePath":h.0.join("other")}}
    }});
    h.write("userdata/settings.json", &settings.to_string())?;
    let other = h.write("other/skills/private/SKILL.md", "secret")?;
    h.write(".claude/skills/global/SKILL.md", "global")?;
    h.write(
        "work/skills/alpha/SKILL.md",
        "---\nuser-invocable: false\n---\nAlpha",
    )?;
    let tool = h.write(
        "work/plugins/cache/team/tools/v1/skills/review/SKILL.md",
        "Review",
    )?;
    h.write(
        "project/.claude/skills/beta/SKILL.md",
        "---\ndisable-model-invocation: true\n---\nBeta",
    )?;
    h.write("project/.codex/skills/wrong/SKILL.md", "Wrong")?;
    let cwd = h.0.join("project");
    fs::create_dir(cwd.join(".git"))?;
    let request = json!({"instanceId":"work","cwd":cwd,"workspaceSnapshotsOnDemand":true});
    let cache = json!({"skills":[{"name":"leaked","path":other}],"workspaceSnapshots":[
        {"cwd":cwd,"slashCommands":[{"name":"kept"}],"skills":[]},
        {"cwd":h.0,"skills":[]}
    ]});
    h.write("caches/work.json", &cache.to_string())?;
    let mut entry = json!({"instanceId":"work","checkedAt":"2026-12-31T00:00:00Z","workspaceSnapshots":cache["workspaceSnapshots"]});
    let snapshot = Snapshot {
        home: &h.0,
        settings: &settings,
        user: Some(h.0.clone()),
        records: Default::default(),
    };
    snapshot.hydrate(&mut entry, &cache, &request);
    assert_eq!(entry["skills"].as_array().map(Vec::len), Some(2));
    assert_eq!(entry["skills"][0]["userInvocable"], false);
    assert_eq!(
        entry["workspaceSnapshots"].as_array().map(Vec::len),
        Some(1)
    );
    let ws = &entry["workspaceSnapshots"][0];
    assert_eq!(ws["checkedAt"], entry["checkedAt"]);
    assert_eq!(ws["slashCommands"][0]["name"], "kept");
    assert_eq!(ws["skills"].as_array().map(Vec::len), Some(3));
    assert_eq!(ws["skills"][1]["name"], "beta");
    assert_eq!(ws["skills"][1]["userInvocationOnly"], true);
    assert_eq!(ws["skills"][2]["name"], "tools:review");
    let list = catalog(&h.0, Some(&h.0), &request)?;
    assert_eq!(list["skills"].as_array().map(Vec::len), Some(3));
    assert_eq!(list["skills"][2]["canTrash"], false);
    let read = |path: &Path| {
        preview(
            &h.0,
            Some(&h.0),
            &json!({"instanceId":"work","cwd":cwd,"skillPath":path}),
            false,
        )
    };
    assert_eq!(read(&tool)?["bodyMarkdown"], "Review");
    assert!(read(&other).is_err());
    fs::remove_file(tool)?;
    snapshot.hydrate(&mut entry, &cache, &request);
    assert_eq!(
        entry["workspaceSnapshots"][0]["skills"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
    Ok(())
}

#[test]
fn builtin_is_immutable_even_when_cache_claims_user_scope() -> ResultTest {
    let h = Home::new()?;
    let skill = h.write(".gemini/builtin/skills/help/SKILL.md", "help")?;
    h.write(
        "caches/antigravity.json",
        &json!({"skills":[{"scope":"user","path":skill,"name":"help"}]}).to_string(),
    )?;
    let req = json!({"instanceId":"antigravity","skillPath":skill});
    let list = catalog(&h.0, Some(&h.0), &req)?;
    assert_eq!(list["skills"][0]["scope"], "builtin");
    assert_eq!(list["skills"][0]["canTrash"], false);
    assert_eq!(list["skills"][0]["canToggle"], false);
    assert_eq!(
        preview(&h.0, Some(&h.0), &req, false)?["bodyMarkdown"],
        "help"
    );
    Ok(())
}

#[cfg(any(windows, unix))]
#[test]
fn only_skill_directory_aliases_can_cross_trusted_collections() -> ResultTest {
    #[cfg(unix)]
    use std::os::unix::fs::{symlink as symlink_dir, symlink as symlink_file};
    #[cfg(windows)]
    use std::os::windows::fs::{symlink_dir, symlink_file};
    let h = Home::new()?;
    let source = h.write(".codex/skills/source/SKILL.md", "Shared")?;
    let outside = h.write("private/skills/escape/SKILL.md", "Private")?;
    let root = h.0.join(".agents/skills");
    fs::create_dir_all(root.join("file"))?;
    symlink_dir(source.parent().ok_or("source")?, root.join("alias"))?;
    symlink_file(&source, root.join("file/SKILL.md"))?;
    symlink_dir(outside.parent().ok_or("outside")?, root.join("escape"))?;
    let roots =
        paths::instance_roots(&h.0, &Value::Null, "codex", Some(&h.0), None).ok_or("roots")?;
    let alias = root.join("alias/SKILL.md");
    let state = paths::inspect(&alias, &roots).ok_or("alias")?;
    assert_eq!(state.from, root.join("alias"));
    assert_eq!(state.actual, source);
    let db = rusqlite::Connection::open_in_memory()?;
    db.execute_batch(include_str!(
        "../../../coop-sqlite/src/migrations/tables.sql"
    ))?;
    db.execute(
        "INSERT INTO orchestration_v2_projection_skill_usages
        (thread_id,source_id,provider_instance_id,skill_key,skill_path,used_at)
        VALUES ('t','a','codex','alias',?1,'1'),('t','b','codex','source',?2,'2')",
        [alias.to_string_lossy(), source.to_string_lossy()],
    )?;
    let mut entries = catalog(&h.0, Some(&h.0), &json!({"instanceId":"codex"}))?["skills"].take();
    let rows = entries.as_array_mut().ok_or("rows")?;
    usage::Index::new(rows).merge(&db, "codex", rows)?;
    assert_eq!(rows[0]["name"], "alias");
    assert_eq!(rows[0]["usageCount"], 0);
    assert_eq!(rows[1]["name"], "source");
    assert_eq!(rows[1]["usageCount"], 2);
    fs::rename(&state.from, &state.to)?;
    assert_eq!(fs::read_to_string(&source)?, "Shared");
    assert!(paths::inspect(&alias, &roots).is_some_and(|s| s.disabled));
    assert!(paths::inspect(&root.join("file/SKILL.md"), &roots).is_none());
    assert!(paths::inspect(&root.join("escape/SKILL.md"), &roots).is_none());
    fs::rename(&root, h.0.join("old"))?;
    symlink_dir(h.0.join("private/skills"), &root)?;
    assert!(paths::inspect(&root.join("escape/SKILL.md"), &roots).is_none());
    let list = catalog(&h.0, Some(&h.0), &json!({"instanceId":"codex"}))?;
    assert_eq!(list["skills"].as_array().map(Vec::len), Some(1));
    assert_eq!(list["skills"][0]["name"], "source");
    Ok(())
}

#[test]
fn aggregate_restores_mirrors_before_unique_name_and_excludes_rollbacks() -> ResultTest {
    let db = rusqlite::Connection::open_in_memory()?;
    db.execute_batch(include_str!(
        "../../../coop-sqlite/src/migrations/tables.sql"
    ))?;
    db.execute_batch("
        INSERT INTO orchestration_v2_projection_runs
          (run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
        VALUES ('gone','t',1,'work','rolled_back','1','{}');
        INSERT INTO orchestration_v2_projection_skill_usages
          (thread_id,source_id,provider_instance_id,run_id,skill_key,skill_path,used_at)
        VALUES ('t','1','work',NULL,'unique','/providers/codex-shadow/hash/skills/doc/SKILL.md','1'),
               ('t','2','work',NULL,'doc','/repo/.agents/skills/doc/SKILL.md.coop-disabled','2'),
               ('t','3','work',NULL,'doc',NULL,'3'),
               ('t','4','work',NULL,'unique','/old/path/SKILL.md','4'),
               ('t','5','work',NULL,'doc','/p/.coop-managed-skills/codex/doc/SKILL.md','5'),
               ('t','6','work',NULL,'doc','/p/config/plugins/coop-user-agents-skills/skills/doc/SKILL.md','6'),
               ('t','7','other',NULL,'unique',NULL,'7'),
               ('t','8','work','gone','unique',NULL,'8'),
               ('t','9','work',NULL,'doc','/p/.coop-managed-skills/gemini/doc/SKILL.md','9');")?;
    let mut rows = [
        json!({"name":"doc","path":"/home/.codex/skills/doc/SKILL.md","scope":"user"}),
        json!({"name":"doc","path":"/repo/.agents/skills/doc/SKILL.md","scope":"project"}),
        json!({"name":"unique","path":"/home/.codex/skills/read/SKILL.md","scope":"user"}),
        json!({"name":"doc","path":"/home/.agents/skills/doc/SKILL.md","scope":"user"}),
        json!({"name":"doc","path":"/home/.gemini/config/skills/doc/SKILL.md","scope":"user"}),
    ];
    usage::Index::new(&rows).merge(&db, "work", &mut rows)?;
    for (row, (count, last)) in rows
        .iter()
        .zip([(2, "5"), (1, "2"), (1, "4"), (1, "6"), (1, "9")])
    {
        assert_eq!(row["usageCount"], count);
        assert_eq!(row["lastUsedAt"], last);
    }
    Ok(())
}
