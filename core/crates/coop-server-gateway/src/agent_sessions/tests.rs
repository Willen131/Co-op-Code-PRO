use super::*;
use serde_json::json;
use std::{fs, path::PathBuf};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> std::io::Result<Self> {
        let path = std::env::temp_dir().join(format!("scan-{:016x}", rand::random::<u64>()));
        fs::create_dir(&path)?;
        fs::create_dir(path.join("userdata"))?;
        fs::create_dir(path.join("repo"))?;
        Ok(Self(path))
    }

    fn write(&self, name: &str, data: impl AsRef<[u8]>) -> std::io::Result<()> {
        let path = self.0.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, data)
    }

    fn run(&self, payload: Value) -> Result<Value, GatewayError> {
        scan_with(&payload, &self.0, &self.0, &|_| None)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn welcome_merges_sources_matches_project_and_excludes_subagents() -> TestResult {
    let f = Fixture::new()?;
    let repo = f.0.join("repo");
    let db = rusqlite::Connection::open(f.0.join("userdata/statev2.sqlite"))?;
    db.execute_batch(
        "CREATE TABLE projection_projects(project_id TEXT, workspace_root TEXT, deleted_at TEXT)",
    )?;
    db.execute(
        "INSERT INTO projection_projects VALUES('proj', ?1, NULL)",
        [repo.to_string_lossy()],
    )?;
    let line = json!({"cwd":repo,"prompt":"private text"}).to_string();
    f.write(".claude/projects/folder/one.jsonl", format!("bad\n{line}"))?;
    f.write(".claude/projects/folder/subagents/sub.jsonl", &line)?;
    f.write(
        ".codex/sessions/2026/01/02/rollout-a.jsonl",
        json!({"type":"session_meta","payload":{"cwd":repo}}).to_string(),
    )?;
    f.write(
        ".codex/sessions/2026/01/02/rollout-b.jsonl",
        format!(
            "{}\n{line}",
            json!({"type":"session_meta","payload":{"cwd":repo,"source":{"subAgent":{}}}})
        ),
    )?;
    f.write(".codex/sessions/2026/01/02/random.jsonl", &line)?;
    f.write(".pi/agent/sessions/file.jsonl", &line)?;
    let result = f.run(json!({}))?;
    assert_eq!(result["candidates"].as_array().map(Vec::len), Some(1));
    let item = &result["candidates"][0];
    assert_eq!(item["sources"], json!(["claudeAgent", "codex"]));
    assert_eq!(item["threadCount"], 2);
    assert_eq!(item["alreadyImported"], true);
    assert_eq!(item["projectId"], "proj");
    assert_eq!(item["title"], "repo");
    assert_eq!(item["path"], json!(repo));
    assert!(
        item["lastActiveAt"]
            .as_str()
            .is_some_and(|s| s.ends_with('Z'))
    );
    assert!(!result.to_string().contains("private text"));
    Ok(())
}

#[test]
fn uses_enabled_instances_and_omits_missing_or_unsafe_workspaces() -> TestResult {
    let f = Fixture::new()?;
    f.write(
        "userdata/settings.json",
        json!({"providerInstances":{
            "claudeAgent":{"driver":"claudeAgent","enabled":false},
            "codex":{"driver":"codex","config":{"homePath":"~/custom"}},
            "pi":{"driver":"pi","enabled":true},
            "gemini-cli":{"driver":"acpRegistry"}
        }})
        .to_string(),
    )?;
    let repo = f.0.join("repo");
    let line = json!({"cwd":repo}).to_string();
    for path in [
        ".claude/projects/x/a.jsonl",
        ".codex/sessions/2026/01/01/rollout-x.jsonl",
        "custom/sessions/2026/01/01/rollout-custom.jsonl",
        ".pi/agent/sessions/a/b.jsonl",
    ] {
        f.write(path, &line)?;
    }
    f.write(
        ".gemini/tmp/repo/.project_root",
        repo.to_string_lossy().as_bytes(),
    )?;
    f.write(".gemini/tmp/repo/chats/session-test.json", "{}")?;
    for (i, cwd) in [
        f.0.join("absent"),
        f.0.join("repo/../repo"),
        PathBuf::from("relative"),
    ]
    .iter()
    .enumerate()
    {
        f.write(
            &format!(".pi/agent/sessions/{i}.jsonl"),
            json!({"cwd":cwd}).to_string(),
        )?;
    }
    let result = f.run(json!({"toolsOnly":false}))?;
    let item = &result["candidates"][0];
    assert_eq!(item["sources"], json!(["codex", "pi", "gemini"]));
    assert_eq!(item["threadCount"], 3);
    assert_eq!(item["pendingCount"], 3);
    assert_eq!(item["alreadyImported"], false);
    Ok(())
}

#[test]
fn tools_only_avoids_settings_and_never_accepts_scan_paths() -> TestResult {
    let f = Fixture::new()?;
    f.write("userdata/settings.json", "invalid")?;
    let executable =
        f.0.join(".local/bin")
            .join(format!("claude{}", std::env::consts::EXE_SUFFIX));
    f.write(executable.to_str().ok_or("path")?, "")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))?;
    }
    let result = f.run(json!({"toolsOnly":true}))?;
    assert_eq!(result["candidates"], json!([]));
    assert_eq!(result["localTools"][0]["kind"], "claude-cli");
    assert_eq!(result["localTools"][0]["executable"], json!(executable));
    assert!(
        result["scannedAt"]
            .as_str()
            .is_some_and(|s| s.ends_with('Z'))
    );
    assert!(f.run(json!({})).is_err());
    for input in [
        Value::Null,
        json!({"toolsOnly":null}),
        json!({"toolsOnly":1}),
        json!({"path":"elsewhere"}),
    ] {
        assert!(matches!(f.run(input), Err(GatewayError::BadRequest { .. })));
    }
    Ok(())
}

#[test]
fn flags_unread_metadata_and_never_reads_past_the_prefix() -> TestResult {
    let f = Fixture::new()?;
    let tail = json!({"cwd":f.0.join("repo")});
    f.write(
        ".claude/projects/a/full.jsonl",
        format!("{}\n{tail}", "x".repeat(1024 * 1024)),
    )?;
    let result = f.run(json!({}))?;
    assert_eq!(result["truncated"], true);
    assert_eq!(result["candidates"], json!([]));
    Ok(())
}

#[test]
fn deduplicates_roots_and_reports_unsupported_rollouts() -> TestResult {
    let f = Fixture::new()?;
    f.write(
        ".codex/sessions/2026/01/01/rollout-old.jsonl.zst",
        "compressed",
    )?;
    let partial = f.run(json!({}))?;
    assert_eq!(partial["truncated"], true);
    f.write(
        "userdata/settings.json",
        json!({"providerInstances":{
            "other":{"driver":"codex","config":{"homePath":"~/.codex/"}}
        }})
        .to_string(),
    )?;
    f.write(
        ".codex/sessions/2026/01/01/rollout-a.jsonl",
        json!({"cwd":f.0.join("repo")}).to_string(),
    )?;
    f.write(
        ".claude/projects/a/one.jsonl",
        json!({"cwd":format!("{}/repo/",f.0.display())}).to_string(),
    )?;
    let data_home = fs::canonicalize(&f.0)?;
    let result = scan_with(&json!({}), &data_home, &f.0, &|_| None)?;
    assert_eq!(result["candidates"].as_array().map(Vec::len), Some(1));
    assert_eq!(result["candidates"][0]["threadCount"], 2);
    Ok(())
}
