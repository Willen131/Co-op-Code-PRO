//! Verify dual-home arbitration across legacy markers, forked histories, blank projects, and settings-only homes.
//! Explicit HomeEnvSnapshot only; isolated temp_dir sandboxes cleaned on Drop; error-propagating tests.

use coop_sqlite::{
    HOME_POINTER_FILE, HomeEnvSnapshot, HomeResolution, HomeSource, LEGACY_DIR_NAMES,
    has_real_user_data, preferred_home, resolve_default_home_dir_from,
};
use rusqlite::Connection;
use serde_json::json;
use std::error::Error;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

type TestResult = Result<(), Box<dyn Error>>;

static NEXT_SANDBOX_ID: AtomicU64 = AtomicU64::new(1);

struct TempHomeSandbox {
    root: PathBuf,
    profile: PathBuf,
    local_app_data: PathBuf,
    app_data: PathBuf,
}

impl TempHomeSandbox {
    fn new(label: &str) -> Result<Self, Box<dyn Error>> {
        let raw_temp = std::env::temp_dir();
        let base = match fs::canonicalize(&raw_temp) {
            Ok(canonical) => strip_windows_verbatim(canonical),
            Err(_) => raw_temp,
        };
        let seq = NEXT_SANDBOX_ID.fetch_add(1, Ordering::Relaxed);
        let nanos = match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(elapsed) => elapsed.as_nanos(),
            Err(_) => 0,
        };
        let root = base.join(format!(
            "coop-home-dual-arb-{label}-{}-{seq}-{nanos}",
            std::process::id()
        ));
        let profile = root.join("profile");
        let local_app_data = root.join("local");
        let app_data = root.join("roaming");
        fs::create_dir_all(&profile)?;
        fs::create_dir_all(&local_app_data)?;
        fs::create_dir_all(&app_data)?;
        Ok(Self {
            root,
            profile,
            local_app_data,
            app_data,
        })
    }

    fn pro_home(&self) -> PathBuf {
        self.profile.join(".coop-code")
    }

    fn local_legacy(&self, name: &str) -> PathBuf {
        self.local_app_data.join(name)
    }

    fn roaming_legacy(&self, name: &str) -> PathBuf {
        self.app_data.join(name)
    }

    fn env(&self) -> HomeEnvSnapshot {
        HomeEnvSnapshot {
            is_windows: true,
            coop_code_home: None,
            user_profile: Some(self.profile.clone()),
            home: None,
            local_app_data: Some(self.local_app_data.clone()),
            app_data: Some(self.app_data.clone()),
        }
    }
}

impl Drop for TempHomeSandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn strip_windows_verbatim(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(stripped) = path
            .to_str()
            .and_then(|raw| raw.strip_prefix(r"\\?\"))
            .map(PathBuf::from)
            .filter(|candidate| candidate.is_absolute())
        {
            return stripped;
        }
    }
    path
}

fn set_mtime(path: &Path, secs_since_epoch: u64) -> TestResult {
    let ts = UNIX_EPOCH + Duration::from_secs(secs_since_epoch);
    File::options().write(true).open(path)?.set_modified(ts)?;
    Ok(())
}

fn write_settings(home: &Path, body: &str, mtime_secs: u64) -> TestResult {
    let dir = home.join("userdata");
    fs::create_dir_all(&dir)?;
    let path = dir.join("settings.json");
    fs::write(&path, body)?;
    set_mtime(&path, mtime_secs)?;
    Ok(())
}

struct EventRow<'a> {
    seq: i64,
    event_id: &'a str,
    stream_id: &'a str,
    event_type: &'a str,
    occurred_at: &'a str,
}

fn event<'a>(
    seq: i64,
    event_id: &'a str,
    stream_id: &'a str,
    event_type: &'a str,
    occurred_at: &'a str,
) -> EventRow<'a> {
    EventRow {
        seq,
        event_id,
        stream_id,
        event_type,
        occurred_at,
    }
}

fn create_state_v2(
    home: &Path,
    projects: &[(&str, &str)],
    conversations: &[(&str, &str, &str, &str)],
    events: &[EventRow<'_>],
    mtime_secs: u64,
) -> TestResult {
    let dir = home.join("userdata");
    fs::create_dir_all(&dir)?;
    let db_path = dir.join("statev2.sqlite");
    if db_path.try_exists()? {
        fs::remove_file(&db_path)?;
    }
    let db = Connection::open(&db_path)?;
    db.execute_batch(
        "CREATE TABLE orchestration_events (
            sequence INTEGER PRIMARY KEY, event_id TEXT UNIQUE, stream_id TEXT,
            event_type TEXT, occurred_at TEXT
         );
         CREATE TABLE projection_projects(project_id TEXT PRIMARY KEY, created_at TEXT);
         CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT PRIMARY KEY, project_id TEXT);
         CREATE TABLE orchestration_v2_projection_messages(message_id TEXT PRIMARY KEY, thread_id TEXT, created_at TEXT);",
    )?;
    for &(project, time) in projects {
        db.execute("INSERT INTO projection_projects VALUES (?1, ?2)", (project, time))?;
    }
    for &(project, thread, message, time) in conversations {
        db.execute("INSERT OR IGNORE INTO projection_projects VALUES (?1, ?2)", (project, time))?;
        db.execute(
            "INSERT OR IGNORE INTO orchestration_v2_projection_threads VALUES (?1, ?2)",
            (thread, project),
        )?;
        db.execute(
            "INSERT INTO orchestration_v2_projection_messages VALUES (?1, ?2, ?3)",
            (message, thread, time),
        )?;
    }
    for ev in events {
        db.execute(
            "INSERT INTO orchestration_events VALUES (?1, ?2, ?3, ?4, ?5)",
            (ev.seq, ev.event_id, ev.stream_id, ev.event_type, ev.occurred_at),
        )?;
    }
    drop(db);
    set_mtime(&db_path, mtime_secs)?;
    Ok(())
}

#[test]
fn legacy_with_newer_events_and_providers_wins_despite_migration_marker_and_forked_history()
-> TestResult {
    let sandbox = TempHomeSandbox::new("marker-fork")?;
    let pro = sandbox.pro_home();
    let legacy = sandbox.local_legacy("CoopCodeOffline");
    let env = sandbox.env();

    create_state_v2(
        &pro,
        &[],
        &[
            ("proj-1", "thr-shared", "msg-shared", "2026-05-01T08:00:00.000Z"),
            ("proj-1", "thr-pro-fork", "msg-pro-2", "2026-05-05T09:00:00.000Z"),
        ],
        &[
            event(1, "evt-common-1", "thr-shared", "thread.message.created", "2026-05-01T08:00:00.000Z"),
            event(2, "evt-pro-fork-2", "thr-pro-fork", "thread.message.created", "2026-05-05T09:00:00.000Z"),
        ],
        1_778_000_000,
    )?;
    write_settings(&pro, "{}", 1_785_000_000)?;
    let marker = pro.join("userdata/.migrated-from-legacy-v1.json");
    fs::write(
        &marker,
        json!({ "source": legacy.to_string_lossy(), "version": 1 }).to_string(),
    )?;
    set_mtime(&marker, 1_785_000_000)?;

    create_state_v2(
        &legacy,
        &[],
        &[
            ("proj-1", "thr-shared", "msg-shared", "2026-05-01T08:00:00.000Z"),
            ("proj-1", "thr-legacy-2", "msg-leg-2", "2026-05-20T10:00:00.000Z"),
            ("proj-1", "thr-legacy-2", "msg-leg-3", "2026-05-25T15:30:00.000Z"),
        ],
        &[
            event(1, "evt-common-1", "thr-shared", "thread.message.created", "2026-05-01T08:00:00.000Z"),
            event(2, "evt-legacy-fork-2", "thr-legacy-2", "thread.message.created", "2026-05-20T10:00:00.000Z"),
            event(3, "evt-legacy-3", "thr-legacy-2", "thread.message.created", "2026-05-25T15:30:00.000Z"),
        ],
        1_779_700_000,
    )?;
    write_settings(
        &legacy,
        &json!({
            "providerInstances": {
                "claude-main": { "driver": "claude" },
                "codex-work": { "driver": "codex" }
            }
        })
        .to_string(),
        1_779_700_000,
    )?;

    assert!(has_real_user_data(&pro));
    assert!(has_real_user_data(&legacy));
    let expected = HomeResolution {
        path: legacy.clone(),
        source: HomeSource::LegacyAdopted,
    };
    assert_eq!(resolve_default_home_dir_from(&env), expected);
    assert_eq!(preferred_home(&pro, [legacy.clone()]), legacy);
    assert!(!pro.join(HOME_POINTER_FILE).try_exists()?);

    let stale = sandbox.roaming_legacy("Co-op Code");
    fs::write(
        &marker,
        json!({ "source": stale.to_string_lossy(), "version": 1 }).to_string(),
    )?;
    assert_eq!(resolve_default_home_dir_from(&env), expected);
    Ok(())
}

#[test]
fn newer_pro_home_is_retained_over_older_legacy_with_providers() -> TestResult {
    let sandbox = TempHomeSandbox::new("pro-newer")?;
    let pro = sandbox.pro_home();
    let legacy = sandbox.local_legacy("CoopCodeOffline");
    let env = sandbox.env();

    create_state_v2(
        &legacy,
        &[],
        &[
            ("proj-1", "thr-shared", "msg-shared", "2026-05-01T08:00:00.000Z"),
            ("proj-1", "thr-leg-2", "msg-leg-2", "2026-05-08T08:00:00.000Z"),
            ("proj-1", "thr-leg-3", "msg-leg-3", "2026-05-10T10:00:00.000Z"),
            ("proj-1", "thr-leg-3", "msg-leg-4", "2026-05-10T10:00:00.000Z"),
        ],
        &[
            event(1, "evt-common-1", "thr-shared", "thread.message.created", "2026-05-01T08:00:00.000Z"),
            event(2, "evt-leg-old-2", "thr-leg-3", "thread.message.created", "2026-05-10T10:00:00.000Z"),
        ],
        1_778_400_000,
    )?;
    write_settings(
        &legacy,
        &json!({
            "providerInstances": {
                "claude-main": { "driver": "claude" },
                "codex-work": { "driver": "codex" }
            }
        })
        .to_string(),
        1_790_000_000,
    )?;

    create_state_v2(
        &pro,
        &[],
        &[
            ("proj-1", "thr-shared", "msg-shared", "2026-05-01T08:00:00.000Z"),
            ("proj-1", "thr-pro-new", "msg-pro-new", "2026-06-15T16:00:00.000Z"),
        ],
        &[
            event(1, "evt-common-1", "thr-shared", "thread.message.created", "2026-05-01T08:00:00.000Z"),
            event(2, "evt-pro-new-2", "thr-pro-new", "thread.message.created", "2026-06-15T16:00:00.000Z"),
        ],
        1_781_500_000,
    )?;
    write_settings(
        &pro,
        &json!({ "providerInstances": { "codex-pro": { "driver": "codex" } } }).to_string(),
        1_781_500_000,
    )?;

    let expected = HomeResolution {
        path: pro.clone(),
        source: HomeSource::ProDefault,
    };
    assert_eq!(resolve_default_home_dir_from(&env), expected);
    assert_eq!(preferred_home(&pro, [legacy.clone()]), pro);

    fs::write(
        pro.join("userdata/.migrated-from-legacy-v1.json"),
        json!({ "source": legacy.to_string_lossy(), "version": 1 }).to_string(),
    )?;
    assert_eq!(resolve_default_home_dir_from(&env), expected);
    Ok(())
}

#[test]
fn multiple_legacy_homes_select_newest_populated_candidate() -> TestResult {
    let &[offline_name, coop_name, beta_name, nightly_name, ..] = LEGACY_DIR_NAMES else {
        return Err("LEGACY_DIR_NAMES must contain at least 4 entries".into());
    };
    let sandbox = TempHomeSandbox::new("multi-legacy")?;
    let pro = sandbox.pro_home();
    let offline = sandbox.local_legacy(offline_name);
    let coop = sandbox.local_legacy(coop_name);
    let beta = sandbox.roaming_legacy(beta_name);
    let nightly = sandbox.local_legacy(nightly_name);
    let env = sandbox.env();

    let seed_chat = |home: &Path, id: &str, occurred_at: &str, mtime: u64| -> TestResult {
        create_state_v2(
            home,
            &[],
            &[("proj-1", id, id, occurred_at)],
            &[event(1, id, id, "thread.message.created", occurred_at)],
            mtime,
        )
    };

    seed_chat(&pro, "evt-pro", "2026-05-01T08:00:00.000Z", 1_777_600_000)?;
    seed_chat(&offline, "evt-off", "2026-05-10T08:00:00.000Z", 1_778_400_000)?;
    seed_chat(&beta, "evt-beta", "2026-05-18T08:00:00.000Z", 1_779_100_000)?;
    seed_chat(&coop, "evt-coop", "2026-05-28T12:00:00.000Z", 1_780_000_000)?;
    write_settings(
        &nightly,
        &json!({ "providerInstances": { "nightly-p": { "driver": "codex" } } }).to_string(),
        1_795_000_000,
    )?;

    assert_eq!(
        resolve_default_home_dir_from(&env),
        HomeResolution {
            path: coop,
            source: HomeSource::LegacyAdopted,
        }
    );

    // On an identical event timestamp tie between legacy directories, earlier candidate order wins.
    seed_chat(&offline, "evt-off-tie", "2026-05-28T12:00:00.000Z", 1_780_000_000)?;
    assert_eq!(
        resolve_default_home_dir_from(&env),
        HomeResolution {
            path: offline,
            source: HomeSource::LegacyAdopted,
        }
    );
    Ok(())
}

#[test]
fn conversations_and_events_beat_newer_blank_project_pro_home() -> TestResult {
    let sandbox = TempHomeSandbox::new("blank-project")?;
    let pro = sandbox.pro_home();
    let legacy = sandbox.local_legacy("Co-op Code");
    let env = sandbox.env();

    create_state_v2(
        &pro,
        &[("proj-blank", "2026-06-20T12:00:00.000Z")],
        &[],
        &[event(1, "evt-project-created", "proj-blank", "project.created", "2026-06-20T12:00:00.000Z")],
        1_782_000_000,
    )?;
    write_settings(&pro, "{}", 1_782_000_000)?;

    create_state_v2(
        &legacy,
        &[],
        &[("proj-old", "thr-old", "msg-old", "2026-04-15T09:00:00.000Z")],
        &[event(1, "evt-old-chat", "thr-old", "thread.message.created", "2026-04-15T09:00:00.000Z")],
        1_776_200_000,
    )?;
    assert_eq!(
        resolve_default_home_dir_from(&env),
        HomeResolution {
            path: legacy.clone(),
            source: HomeSource::LegacyAdopted,
        }
    );

    // Event-only non-project history also outranks a newer blank project.
    create_state_v2(
        &legacy,
        &[],
        &[],
        &[event(1, "evt-recover-thread", "thr-recover", "thread.created", "2026-04-15T09:00:00.000Z")],
        1_776_200_000,
    )?;
    assert_eq!(
        resolve_default_home_dir_from(&env),
        HomeResolution {
            path: legacy.clone(),
            source: HomeSource::LegacyAdopted,
        }
    );

    // A bootstrap project alone must not displace an intentionally configured profile.
    fs::remove_file(legacy.join("userdata/statev2.sqlite"))?;
    write_settings(
        &legacy,
        &json!({ "providerInstances": { "p1": { "driver": "codex" } } }).to_string(),
        1_795_000_000,
    )?;
    assert_eq!(resolve_default_home_dir_from(&env).path, legacy);
    Ok(())
}

#[test]
fn settings_only_uses_deterministic_mtime_and_default_tie_break() -> TestResult {
    let sandbox = TempHomeSandbox::new("settings-only")?;
    let pro = sandbox.pro_home();
    let legacy = sandbox.local_legacy("CoopCodeOffline");
    let env = sandbox.env();

    let t_older = 1_700_000_000;
    let t_newer = 1_700_100_000;
    let t_tie = 1_700_150_000;
    let t_latest = 1_700_200_000;

    let one_provider = json!({
        "providerInstances": {
            "codex-default": { "driver": "codex" }
        }
    })
    .to_string();

    // Empty settings.json (including empty containers) is not real user data, even with a newer mtime.
    write_settings(
        &pro,
        &json!({ "providerInstances": {}, "agentPresets": [] }).to_string(),
        t_latest,
    )?;
    write_settings(&legacy, &one_provider, t_older)?;
    assert!(!has_real_user_data(&pro));
    assert!(has_real_user_data(&legacy));
    assert_eq!(
        resolve_default_home_dir_from(&env),
        HomeResolution {
            path: legacy.clone(),
            source: HomeSource::LegacyAdopted,
        }
    );

    // Equal scale + deterministic mtime: newer legacy settings wins.
    write_settings(&pro, &one_provider, t_older)?;
    write_settings(&legacy, &one_provider, t_newer)?;
    assert!(has_real_user_data(&pro));
    assert_eq!(
        resolve_default_home_dir_from(&env),
        HomeResolution {
            path: legacy.clone(),
            source: HomeSource::LegacyAdopted,
        }
    );

    // Reverse: newer pro settings wins.
    write_settings(&pro, &one_provider, t_latest)?;
    assert_eq!(
        resolve_default_home_dir_from(&env),
        HomeResolution {
            path: pro.clone(),
            source: HomeSource::ProDefault,
        }
    );

    // With identical timestamps, a configured preset breaks the tie.
    write_settings(&pro, &one_provider, t_tie)?;
    write_settings(
        &legacy,
        r#"{"providerInstances":{"work":{}},"agentPresets":[{"name":"writer"}]}"#,
        t_tie,
    )?;
    assert_eq!(resolve_default_home_dir_from(&env).path, legacy);

    // Exact mtime and scale tie keeps the default pro home.
    write_settings(&legacy, &one_provider, t_tie)?;
    assert_eq!(
        resolve_default_home_dir_from(&env),
        HomeResolution {
            path: pro,
            source: HomeSource::ProDefault,
        }
    );
    Ok(())
}

#[test]
fn message_counts_break_equal_activity_ties_across_schema_generations() -> TestResult {
    let sandbox = TempHomeSandbox::new("messages")?;
    let pro = sandbox.pro_home();
    let legacy = sandbox.local_legacy("CoopCode");
    let env = sandbox.env();
    for (home, file, table) in [
        (&pro, "statev2.sqlite", "orchestration_v2_projection_messages"),
        (&legacy, "state.sqlite", "projection_thread_messages"),
    ] {
        fs::create_dir_all(home.join("userdata"))?;
        let db = Connection::open(home.join("userdata").join(file))?;
        db.execute_batch(&format!(
            "CREATE TABLE {table}(id);
             INSERT INTO {table} VALUES(1);
             CREATE TABLE orchestration_v2_events(occurred_at);
             INSERT INTO orchestration_v2_events VALUES('2026-01-02T03:00:00+03:00');"
        ))?;
        if home == &legacy {
            db.execute_batch("INSERT INTO projection_thread_messages VALUES(2)")?;
        }
    }
    assert_eq!(resolve_default_home_dir_from(&env).path, legacy);
    let db = Connection::open(pro.join("userdata/statev2.sqlite"))?;
    db.execute_batch(
        "INSERT INTO orchestration_v2_events VALUES('2026-01-02T00:00:01Z'), ('2025-12-01T00:00:00Z');"
    )?;
    assert_eq!(resolve_default_home_dir_from(&env).path, pro);
    Ok(())
}

#[test]
fn v1_history_is_considered_only_when_the_kernel_would_import_it() -> TestResult {
    let sandbox = TempHomeSandbox::new("coexisting")?;
    let legacy = sandbox.local_legacy("CoopCodeOffline");
    let env = sandbox.env();
    let dir = legacy.join("userdata");
    fs::create_dir_all(&dir)?;
    Connection::open(dir.join("state.sqlite"))?.execute_batch(
        "CREATE TABLE projection_threads(id); INSERT INTO projection_threads VALUES (1)"
    )?;
    assert_eq!(resolve_default_home_dir_from(&env).path, legacy);
    Connection::open(dir.join("statev2.sqlite"))?.execute_batch(
        "CREATE TABLE orchestration_v2_projection_threads(id)"
    )?;
    assert_eq!(resolve_default_home_dir_from(&env).source, HomeSource::ProDefault);
    assert!(!sandbox.pro_home().join(HOME_POINTER_FILE).try_exists()?);
    Ok(())
}
