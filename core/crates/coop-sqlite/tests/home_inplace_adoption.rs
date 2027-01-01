use coop_sqlite::{
    HOME_POINTER_FILE, HomeEnvSnapshot, HomeResolution, HomeSource, LEGACY_DIR_NAMES,
    has_real_user_data, owner_lock::SqliteOwnerLock, preferred_home, prepare_default_home_from,
    read_home_pointer, resolve_default_home_dir_from, write_home_pointer_atomic,
};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::error::Error;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

type TestResult = Result<(), Box<dyn Error>>;

const MIGRATED_MARKER: &str = ".migrated-from-legacy-v1.json";

struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    fn new(label: &str) -> io::Result<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let pid = std::process::id();
        loop {
            let seq = NEXT.fetch_add(1, Ordering::Relaxed);
            let root =
                std::env::temp_dir().canonicalize()?.join(format!("coop-sqlite-home-adoption-{label}-{pid}-{seq}"));
            match fs::create_dir(&root) {
                Ok(()) => {
                    let sandbox = Self { root };
                    fs::create_dir_all(sandbox.profile())?;
                    fs::create_dir_all(sandbox.local_app_data())?;
                    fs::create_dir_all(sandbox.roaming_app_data())?;
                    return Ok(sandbox);
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            }
        }
    }

    fn profile(&self) -> PathBuf {
        self.root.join("profile")
    }

    fn pro_home(&self) -> PathBuf {
        self.profile().join(".coop-code")
    }

    fn local_app_data(&self) -> PathBuf {
        self.root.join("local")
    }

    fn roaming_app_data(&self) -> PathBuf {
        self.root.join("roaming")
    }

    fn windows_env(&self) -> HomeEnvSnapshot {
        HomeEnvSnapshot {
            is_windows: true,
            coop_code_home: None,
            user_profile: Some(self.profile()),
            home: None,
            local_app_data: Some(self.local_app_data()),
            app_data: Some(self.roaming_app_data()),
        }
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn seed_empty_shell(home: &Path) -> TestResult {
    let userdata = home.join("userdata");
    fs::create_dir_all(&userdata)?;
    fs::create_dir_all(home.join("EBWebView/Default/Cache"))?;
    fs::write(
        home.join("EBWebView/Default/Cache/data_0"),
        b"webview-cache",
    )?;
    fs::create_dir_all(home.join("desktop-userdata/EBWebView/Default"))?;
    fs::write(
        home.join("desktop-userdata/EBWebView/Default/Preferences"),
        b"{}",
    )?;
    fs::write(userdata.join("LOCK"), b"")?;
    fs::write(
        userdata.join("environment-id"),
        b"env-00000000000000000000000000000000\n",
    )?;
    fs::write(
        userdata.join("desktop-host-scope"),
        b"00000000000000000000000000000000\n",
    )?;
    fs::write(
        userdata.join("server-runtime.json"),
        br#"{"pid":1,"port":0}"#,
    )?;
    fs::write(userdata.join("settings.json"), b"{}")?;

    for db_name in ["statev2.sqlite", "state.sqlite"] {
        let db = Connection::open(userdata.join(db_name))?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE effect_sql_migrations(migration_id INTEGER PRIMARY KEY, name TEXT);
             CREATE TABLE projection_projects(project_id TEXT);
             CREATE TABLE projection_threads(thread_id TEXT);
             CREATE TABLE projection_thread_messages(message_id TEXT);
             CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT);
             CREATE TABLE orchestration_v2_projection_messages(message_id TEXT);
             CREATE TABLE orchestration_events(event_id TEXT);
             CREATE TABLE orchestration_v2_events(event_id TEXT);",
        )?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum RealPayload {
    Settings,
    StateV2Db,
    StateV1Db,
}

fn seed_real_payload(home: &Path, payload: RealPayload, marker: &str) -> TestResult {
    let userdata = home.join("userdata");
    fs::create_dir_all(&userdata)?;
    match payload {
        RealPayload::Settings => {
            let body = json!({
                "providerInstances": {
                    marker: {
                        "id": marker,
                        "driver": "codex"
                    }
                },
                "agentPresets": [
                    {
                        "id": format!("preset-{marker}"),
                        "name": marker
                    }
                ]
            });
            fs::write(
                userdata.join("settings.json"),
                serde_json::to_vec_pretty(&body)?,
            )?;
        }
        RealPayload::StateV2Db => {
            let db = Connection::open(userdata.join("statev2.sqlite"))?;
            db.execute_batch(
                "PRAGMA journal_mode=WAL;
                 CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT NOT NULL);",
            )?;
            db.execute(
                "INSERT INTO orchestration_v2_projection_threads(thread_id) VALUES (?1)",
                [marker],
            )?;
        }
        RealPayload::StateV1Db => {
            let db = Connection::open(userdata.join("state.sqlite"))?;
            db.execute_batch(
                "PRAGMA journal_mode=WAL;
                 CREATE TABLE projection_threads(thread_id TEXT NOT NULL);",
            )?;
            db.execute(
                "INSERT INTO projection_threads(thread_id) VALUES (?1)",
                [marker],
            )?;
        }
    }
    Ok(())
}

fn verify_payload_intact_in_place(home: &Path, payload: RealPayload, marker: &str) -> TestResult {
    let userdata = home.join("userdata");
    match payload {
        RealPayload::Settings => {
            let raw = fs::read_to_string(userdata.join("settings.json"))?;
            let parsed: Value = serde_json::from_str(&raw)?;
            assert_eq!(
                parsed["providerInstances"][marker]["id"].as_str(),
                Some(marker)
            );
        }
        RealPayload::StateV2Db => {
            let db = Connection::open_with_flags(
                userdata.join("statev2.sqlite"),
                OpenFlags::SQLITE_OPEN_READ_ONLY,
            )?;
            let found: String = db.query_row(
                "SELECT thread_id FROM orchestration_v2_projection_threads LIMIT 1",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(found, marker);
        }
        RealPayload::StateV1Db => {
            let db = Connection::open_with_flags(
                userdata.join("state.sqlite"),
                OpenFlags::SQLITE_OPEN_READ_ONLY,
            )?;
            let found: String = db.query_row(
                "SELECT thread_id FROM projection_threads LIMIT 1",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(found, marker);
        }
    }
    Ok(())
}

fn assert_no_temp_or_copied_files_in_pro_home(pro_home: &Path) -> TestResult {
    let mut has_pointer = false;
    for entry in fs::read_dir(pro_home)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        assert!(
            !name.ends_with(".tmp"),
            "unexpected leftover temp file in pro_home: {name}"
        );
        assert!(
            name == HOME_POINTER_FILE || name == "home-pointer.lock",
            "unexpected file or copied directory in pro_home: {name}"
        );
        if name == HOME_POINTER_FILE {
            has_pointer = true;
        }
    }
    assert!(has_pointer);
    Ok(())
}

fn assert_pointer_points_to(pro_home: &Path, expected_target: &Path) -> TestResult {
    let pointer_path = pro_home.join(HOME_POINTER_FILE);
    assert!(pointer_path.is_file());
    let raw = fs::read_to_string(&pointer_path)?;
    let parsed: Value = serde_json::from_str(&raw)?;
    let home_dir = parsed
        .get("homeDir")
        .and_then(Value::as_str)
        .ok_or("home-pointer.json missing string homeDir")?;
    assert_eq!(PathBuf::from(home_dir), expected_target);
    assert!(
        parsed
            .get("adoptedAt")
            .and_then(Value::as_str)
            .is_some_and(|ts| !ts.trim().is_empty())
    );
    assert_eq!(
        read_home_pointer(pro_home),
        Some(HomeResolution {
            path: expected_target.to_path_buf(),
            source: HomeSource::HomePointer,
        })
    );
    Ok(())
}

fn assert_inplace_adoption(
    sandbox: &Sandbox,
    legacy_home: &Path,
    payload: RealPayload,
    marker: &str,
) -> TestResult {
    seed_real_payload(legacy_home, payload, marker)?;
    let env = sandbox.windows_env();
    let pro_home = sandbox.pro_home();
    let pointer_path = pro_home.join(HOME_POINTER_FILE);

    assert!(has_real_user_data(legacy_home));
    assert!(!has_real_user_data(&pro_home));

    let resolved = resolve_default_home_dir_from(&env);
    assert_eq!(
        resolved,
        HomeResolution {
            path: legacy_home.to_path_buf(),
            source: HomeSource::LegacyAdopted,
        }
    );
    assert!(!pointer_path.try_exists()?);
    assert_eq!(read_home_pointer(&pro_home), None);

    let prepared = prepare_default_home_from(&env);
    assert_eq!(
        prepared,
        HomeResolution {
            path: legacy_home.to_path_buf(),
            source: HomeSource::LegacyAdopted,
        }
    );
    assert_pointer_points_to(&pro_home, legacy_home)?;
    assert_no_temp_or_copied_files_in_pro_home(&pro_home)?;
    assert!(!pro_home.join("userdata").try_exists()?);
    assert!(
        !pro_home
            .join("userdata")
            .join(MIGRATED_MARKER)
            .try_exists()?
    );
    verify_payload_intact_in_place(legacy_home, payload, marker)?;

    let expected_pinned = HomeResolution {
        path: legacy_home.to_path_buf(),
        source: HomeSource::HomePointer,
    };
    assert_eq!(resolve_default_home_dir_from(&env), expected_pinned);
    assert_eq!(prepare_default_home_from(&env), expected_pinned);
    Ok(())
}

#[test]
fn fresh_empty_shell_ebwebview_lock_and_empty_db_never_writes_pointer() -> TestResult {
    let clean = Sandbox::new("clean")?;
    let clean_env = clean.windows_env();
    let clean_pro = clean.pro_home();
    let expected_clean = HomeResolution {
        path: clean_pro.clone(),
        source: HomeSource::ProDefault,
    };
    fs::create_dir_all(clean.local_app_data().join("Co-op Code/EBWebView"))?;
    assert!(!has_real_user_data(&clean_pro));
    assert_eq!(resolve_default_home_dir_from(&clean_env), expected_clean);
    assert_eq!(prepare_default_home_from(&clean_env), expected_clean);
    assert!(!clean_pro.join(HOME_POINTER_FILE).try_exists()?);
    assert_eq!(read_home_pointer(&clean_pro), None);

    let sandbox = Sandbox::new("empty-shell")?;
    let env = sandbox.windows_env();
    let pro_home = sandbox.pro_home();
    seed_empty_shell(&pro_home)?;

    let mut candidates = Vec::new();
    for &dir_name in LEGACY_DIR_NAMES {
        candidates.push(sandbox.local_app_data().join(dir_name));
        candidates.push(sandbox.roaming_app_data().join(dir_name));
    }
    candidates.push(sandbox.profile().join(".t3"));
    candidates.push(sandbox.roaming_app_data().join("t3code-v2"));

    for candidate in &candidates {
        seed_empty_shell(candidate)?;
        assert!(!has_real_user_data(candidate));
    }
    let first_candidate = candidates
        .first()
        .ok_or("LEGACY_DIR_NAMES must not be empty")?;
    let pro_lock = SqliteOwnerLock::acquire(&pro_home.join("userdata"))?;
    let legacy_lock = SqliteOwnerLock::acquire(&first_candidate.join("userdata"))?;

    assert!(!has_real_user_data(&pro_home));
    assert_eq!(preferred_home(&pro_home, candidates.clone()), pro_home);
    let expected_pro = HomeResolution {
        path: pro_home.clone(),
        source: HomeSource::ProDefault,
    };
    assert_eq!(resolve_default_home_dir_from(&env), expected_pro);
    assert_eq!(prepare_default_home_from(&env), expected_pro);
    assert!(!pro_home.join(HOME_POINTER_FILE).try_exists()?);
    assert_eq!(read_home_pointer(&pro_home), None);

    drop((pro_lock, legacy_lock));
    Ok(())
}

#[test]
fn five_legacy_dirs_local_and_roaming_adopt_in_place() -> TestResult {
    assert_eq!(
        LEGACY_DIR_NAMES,
        &[
            "CoopCodeOffline",
            "Co-op Code",
            "Co-op Code (Beta)",
            "Co-op Code (Nightly)",
            "CoopCode"
        ]
    );

    let payloads = [
        ("cfg", RealPayload::Settings),
        ("v2db", RealPayload::StateV2Db),
        ("v1db", RealPayload::StateV1Db),
    ];

    for (idx, &dir_name) in LEGACY_DIR_NAMES.iter().enumerate() {
        for (scope, use_local) in [("local", true), ("roaming", false)] {
            for (kind, payload) in payloads {
                let sandbox = Sandbox::new(&format!("legacy-{idx}-{scope}-{kind}"))?;
                let base = if use_local {
                    sandbox.local_app_data()
                } else {
                    sandbox.roaming_app_data()
                };
                let legacy_home = base.join(dir_name);
                let marker = format!("legacy-{idx}-{scope}-{kind}");
                assert_inplace_adoption(&sandbox, &legacy_home, payload, &marker)?;
            }
        }
    }
    Ok(())
}

#[test]
fn dot_t3_and_t3code_v2_adopt_in_place() -> TestResult {
    let payloads = [
        ("cfg", RealPayload::Settings),
        ("v2db", RealPayload::StateV2Db),
        ("v1db", RealPayload::StateV1Db),
    ];

    for (kind, payload) in payloads {
        let dot_t3_box = Sandbox::new(&format!("dot-t3-{kind}"))?;
        let dot_t3 = dot_t3_box.profile().join(".t3");
        assert_inplace_adoption(&dot_t3_box, &dot_t3, payload, &format!("dot-t3-{kind}"))?;

        let v2_box = Sandbox::new(&format!("t3code-v2-{kind}"))?;
        let t3code_v2 = v2_box.roaming_app_data().join("t3code-v2");
        assert_inplace_adoption(&v2_box, &t3code_v2, payload, &format!("t3code-v2-{kind}"))?;
    }
    Ok(())
}

#[test]
fn empty_pro_shell_adopts_legacy_in_place_without_copying() -> TestResult {
    let sandbox = Sandbox::new("pro-shell-vs-legacy")?;
    let env = sandbox.windows_env();
    let pro_home = sandbox.pro_home();
    let first_name = *LEGACY_DIR_NAMES
        .first()
        .ok_or("LEGACY_DIR_NAMES must not be empty")?;
    let legacy_home = sandbox.local_app_data().join(first_name);

    seed_empty_shell(&pro_home)?;
    seed_real_payload(&legacy_home, RealPayload::Settings, "pro-shell-cfg")?;
    seed_real_payload(&legacy_home, RealPayload::StateV2Db, "pro-shell-db")?;

    assert!(!has_real_user_data(&pro_home));
    assert!(has_real_user_data(&legacy_home));
    assert_eq!(
        preferred_home(&pro_home, [legacy_home.clone()]),
        legacy_home
    );

    let expected_adopted = HomeResolution {
        path: legacy_home.clone(),
        source: HomeSource::LegacyAdopted,
    };
    assert_eq!(resolve_default_home_dir_from(&env), expected_adopted);
    assert!(!pro_home.join(HOME_POINTER_FILE).try_exists()?);

    assert_eq!(prepare_default_home_from(&env), expected_adopted);
    assert_pointer_points_to(&pro_home, &legacy_home)?;
    assert_eq!(fs::read(pro_home.join("userdata/settings.json"))?, b"{}");
    assert!(
        !pro_home
            .join("userdata")
            .join(MIGRATED_MARKER)
            .try_exists()?
    );
    assert!(!has_real_user_data(&pro_home));
    verify_payload_intact_in_place(&legacy_home, RealPayload::Settings, "pro-shell-cfg")?;
    verify_payload_intact_in_place(&legacy_home, RealPayload::StateV2Db, "pro-shell-db")?;

    let expected_pinned = HomeResolution {
        path: legacy_home,
        source: HomeSource::HomePointer,
    };
    assert_eq!(resolve_default_home_dir_from(&env), expected_pinned);
    assert_eq!(prepare_default_home_from(&env), expected_pinned);
    Ok(())
}

#[test]
fn write_home_pointer_atomic_preserves_valid_pin_replaces_invalid_and_respects_env() -> TestResult {
    let sandbox = Sandbox::new("atomic-pointer")?;
    let mut env = sandbox.windows_env();
    let pro_home = sandbox.pro_home();
    let target_a = sandbox.root.join("adopted-a");
    let target_b = sandbox.root.join("adopted-b");
    let override_dir = sandbox.root.join("explicit-env-home");
    fs::create_dir_all(&target_a)?;
    fs::create_dir_all(&target_b)?;
    fs::create_dir_all(&override_dir)?;

    write_home_pointer_atomic(&pro_home, &target_a)?;
    assert_pointer_points_to(&pro_home, &target_a)?;
    assert_no_temp_or_copied_files_in_pro_home(&pro_home)?;

    // Second write leaves an already valid pin intact and emits no leftover temp files.
    write_home_pointer_atomic(&pro_home, &target_b)?;
    assert_pointer_points_to(&pro_home, &target_a)?;
    assert_no_temp_or_copied_files_in_pro_home(&pro_home)?;

    // Malformed pointer content is ignored on read and atomically replaced on write.
    fs::write(pro_home.join(HOME_POINTER_FILE), b"{malformed-json")?;
    assert_eq!(read_home_pointer(&pro_home), None);
    write_home_pointer_atomic(&pro_home, &target_b)?;
    assert_pointer_points_to(&pro_home, &target_b)?;
    assert_no_temp_or_copied_files_in_pro_home(&pro_home)?;

    let richer_legacy = sandbox.roaming_app_data().join("t3code-v2");
    seed_real_payload(&richer_legacy, RealPayload::StateV2Db, "richer-unpinned")?;
    let expected_pinned = HomeResolution {
        path: target_b,
        source: HomeSource::HomePointer,
    };
    assert_eq!(resolve_default_home_dir_from(&env), expected_pinned);
    assert_eq!(prepare_default_home_from(&env), expected_pinned);

    env.coop_code_home = Some(override_dir.clone());
    let expected_env = HomeResolution {
        path: override_dir,
        source: HomeSource::EnvVar,
    };
    assert_eq!(resolve_default_home_dir_from(&env), expected_env);
    assert_eq!(prepare_default_home_from(&env), expected_env);
    Ok(())
}
