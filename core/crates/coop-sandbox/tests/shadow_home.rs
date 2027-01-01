use std::collections::BTreeMap;
use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use coop_sandbox::shadow_home::{
    SHADOW_MANIFEST_FILE, ShadowFileStamp, ShadowHomeSynchronizer, ShadowLinkKind,
    ShadowMirrorRefresh, create_shadow_link, heal_shadow_local_entries,
    is_shadow_local_database_entry, is_shadow_transient_entry, is_shadow_unlinkable_entry,
    mirror_shadow_file, read_shadow_manifest, refresh_shadow_mirror, sanitize_codex_config_toml,
    write_shadow_manifest,
};
use coop_sandbox::SandboxError;

fn unique_temp_dir(label: &str) -> Result<std::path::PathBuf, Box<dyn std::error::Error>> {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "coop-sandbox-shadow-{label}-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

#[test]
fn exclusion_filters_match_transient_and_database_rules() {
    for transient in [
        "lock",
        ".claude.json.lock",
        ".DS_Store",
        "Thumbs.db",
        "state.sqlite-wal",
        "state.sqlite-shm",
        "state.sqlite-journal",
        "app.db-wal",
        "app.sqlite.lock",
        "daemon.pid",
        "ipc.sock",
        "foo.tmp",
        "foo.tmp.1234",
    ] {
        assert!(is_shadow_transient_entry(transient), "expected transient: {transient}");
        assert!(is_shadow_unlinkable_entry(transient));
    }
    // Bare `.tmp` is NOT transient (Codex bundled marketplaces live under `.tmp`).
    assert!(!is_shadow_transient_entry(".tmp"));
    assert!(!is_shadow_unlinkable_entry(".tmp"));

    for db in ["state.sqlite", "cache.sqlite3", "history.db"] {
        assert!(is_shadow_local_database_entry(db), "expected local db: {db}");
        assert!(is_shadow_unlinkable_entry(db));
    }
    assert!(!is_shadow_local_database_entry("state.sqlite-wal"));
    assert!(is_shadow_unlinkable_entry(SHADOW_MANIFEST_FILE));
}

#[test]
fn manifest_atomic_roundtrip_and_unsafe_name_rejection() -> Result<(), Box<dyn std::error::Error>> {
    let root = unique_temp_dir("manifest")?;
    let mut entries = BTreeMap::new();
    entries.insert(
        String::from("prefs.json"),
        ShadowFileStamp {
            mtime_ms: 1_700_000_000_000,
            size: 42,
        },
    );
    write_shadow_manifest(&root, &entries)?;
    assert!(!root.join(format!("{SHADOW_MANIFEST_FILE}.coop-tmp")).exists());
    assert_eq!(read_shadow_manifest(&root), entries);

    // Unsafe traversal key must be rejected on write.
    let mut bad = BTreeMap::new();
    bad.insert(
        String::from("../escape"),
        ShadowFileStamp {
            mtime_ms: 1,
            size: 1,
        },
    );
    assert!(matches!(
        write_shadow_manifest(&root, &bad),
        Err(SandboxError::ShadowHomeInvalidEntryName { .. })
    ));

    // Corrupt manifest falls back to empty map.
    fs::write(root.join(SHADOW_MANIFEST_FILE), b"{not valid json")?;
    assert!(read_shadow_manifest(&root).is_empty());

    let _ = fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn sanitize_codex_config_toml_strips_conflicting_keys_and_hooks_tables() {
    let raw = r#"
model = "gpt-5"
openai_base_url = "https://proxy.example/v1"
"model_provider" = "custom"
model_catalog_json = """
{ "line": 1,
  "line": 2 }
"""
model_context_window = 200000
experimental_realtime_webrtc_call_base_url = "https://rt.example"
keep_array = [
  "a",
  "b",
]

[hooks.Interrupt]
command = "echo stop"

[[hooks.state]]
enabled = true

[hooks.other]
enabled = true

[profiles.dev]
model_provider = "kept_inside_table"
"#;
    let out = sanitize_codex_config_toml(raw);
    assert!(out.contains("model = \"gpt-5\""));
    assert!(out.contains("keep_array = ["));
    assert!(out.contains("[hooks.other]"));
    assert!(out.contains("[profiles.dev]"));
    assert!(out.contains("model_provider = \"kept_inside_table\""));
    assert!(!out.contains("openai_base_url"));
    assert!(!out.contains("\"model_provider\""));
    assert!(!out.contains("model_catalog_json"));
    assert!(!out.contains("model_context_window"));
    assert!(!out.contains("experimental_realtime_webrtc_call_base_url"));
    assert!(!out.contains("[hooks.Interrupt]"));
    assert!(!out.contains("[[hooks.state]]"));
}

#[tokio::test]
async fn materialize_codex_shadow_home_links_dirs_sanitizes_config_and_defers_active_locks()
-> Result<(), Box<dyn std::error::Error>> {
    let root = unique_temp_dir("materialize")?;
    let shared = root.join("shared");
    let shadow = root.join("shadow");
    fs::create_dir_all(&shared)?;
    fs::create_dir_all(shadow.join("thread-writer-locks"))?;
    fs::write(shadow.join("thread-writer-locks").join("active.lock"), b"1")?;
    fs::write(
        shared.join("config.toml"),
        "model = \"gpt-5\"\nopenai_base_url = \"https://bad\"\n",
    )?;
    fs::write(shared.join("shared-note.txt"), b"hello-shared")?;
    fs::write(shared.join("local.sqlite"), b"db-bytes")?;

    let sync = ShadowHomeSynchronizer::new();
    // Identical paths must conflict.
    assert!(matches!(
        sync.materialize_codex_shadow_home(&shared, &shared).await,
        Err(SandboxError::ShadowHomePathConflict { .. })
    ));

    let report = sync.materialize_codex_shadow_home(&shared, &shadow).await?;
    assert!(report.config_synced);
    assert!(report.deferred.iter().any(|d| d == "thread-writer-locks"));
    assert!(shadow.join("sessions").exists());
    assert!(!shadow.join("local.sqlite").exists());

    let sanitized = fs::read_to_string(shadow.join("config.toml"))?;
    assert!(sanitized.contains("model = \"gpt-5\""));
    assert!(!sanitized.contains("openai_base_url"));

    // Mirror refresh test (SourceMissing + Unchanged + Updated).
    let src_file = shared.join("mirror-src.txt");
    let dst_file = shadow.join("mirror-dst.txt");
    fs::write(&src_file, b"v1")?;
    let stamp = mirror_shadow_file(&src_file, &dst_file)?;
    assert_eq!(
        refresh_shadow_mirror(&src_file, &dst_file, stamp)?,
        ShadowMirrorRefresh::Unchanged
    );
    fs::write(&src_file, b"v2-longer")?;
    assert!(matches!(
        refresh_shadow_mirror(&src_file, &dst_file, stamp)?,
        ShadowMirrorRefresh::Updated { .. }
    ));
    fs::remove_file(&src_file)?;
    assert_eq!(
        refresh_shadow_mirror(&src_file, &dst_file, stamp)?,
        ShadowMirrorRefresh::SourceMissing
    );
    assert!(!dst_file.exists());

    // Healing a directory junction/link for a local DB entry should unlink without touching shared.
    let db_dir_src = shared.join("legacy.db");
    fs::create_dir_all(&db_dir_src)?;
    let db_dir_link = shadow.join("legacy.db");
    let _ = create_shadow_link(&db_dir_src, &db_dir_link, ShadowLinkKind::Directory)?;
    let heal = heal_shadow_local_entries(&shared, &shadow);
    assert!(heal.healed_databases.iter().any(|n| n == "legacy.db") || !heal.warnings.is_empty());
    assert!(db_dir_src.exists());

    let _ = fs::remove_dir_all(&root);
    Ok(())
}
