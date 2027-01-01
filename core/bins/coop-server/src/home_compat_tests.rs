use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use coop_server_runtime::ServerSecretStore;
use coop_sqlite::{
    HOME_POINTER_FILE, HomeEnvSnapshot, HomeResolution, HomeSource, has_real_user_data,
    read_home_pointer,
};
use rusqlite::Connection;
use serde_json::json;

use crate::cli::secrets_dir_for;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const POPULATED_SETTINGS: &str = r#"{"providerInstances":{"codex":{"enabled":true}}}"#;

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(label: &str) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let seq = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "coop-server-home-compat-{label}-{}-{seq}",
                std::process::id()
            ));
            match fs::create_dir(&dir) {
                Ok(()) => {
                    #[cfg(unix)]
                    let dir = match fs::canonicalize(&dir) {
                        Ok(canon) => canon,
                        Err(err) => {
                            let _ = fs::remove_dir_all(&dir);
                            return Err(err);
                        }
                    };
                    return Ok(Self(dir));
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            }
        }
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn open_wal_history_db(home: &Path) -> Result<Connection, Box<dyn std::error::Error>> {
    let userdata = home.join("userdata");
    fs::create_dir_all(&userdata)?;
    let db = Connection::open(userdata.join("statev2.sqlite"))?;
    db.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
         CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT);
         INSERT INTO orchestration_v2_projection_threads VALUES ('t-1');",
    )?;
    Ok(db)
}

fn is_lower_hex(value: &str, expected_len: usize) -> bool {
    value.len() == expected_len
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn assert_resolve_parity(env: &HomeEnvSnapshot, expected_path: &Path, expected_source: HomeSource) {
    let desktop = coop_sqlite::resolve_default_home_dir_from(env);
    let server = super::resolve_default_home_dir_from(env);
    assert_eq!(
        desktop,
        HomeResolution {
            path: expected_path.to_path_buf(),
            source: expected_source,
        }
    );
    assert_eq!(server, desktop.path);
}

fn assert_prepare_parity(env: &HomeEnvSnapshot, expected_path: &Path, expected_source: HomeSource) {
    let desktop = coop_sqlite::prepare_default_home_from(env);
    let server = super::prepare_serve_home_from(env);
    assert_eq!(
        desktop,
        HomeResolution {
            path: expected_path.to_path_buf(),
            source: expected_source,
        }
    );
    assert_eq!(server, desktop.path);
}

#[test]
fn multi_snapshot_resolve_and_prepare_match_coop_sqlite() -> TestResult {
    let root = TempRoot::new("snapshots")?;
    let base = root.path();
    let pro = base.join(".coop-code");
    let explicit = base.join("explicit-home");
    let roaming = base.join("roaming");
    let local_legacy = base.join("Co-op Code");

    let clean_win = HomeEnvSnapshot {
        is_windows: true,
        user_profile: Some(base.to_path_buf()),
        local_app_data: Some(base.to_path_buf()),
        app_data: Some(roaming.clone()),
        ..Default::default()
    };
    assert_resolve_parity(&clean_win, &pro, HomeSource::ProDefault);
    assert_prepare_parity(&clean_win, &pro, HomeSource::ProDefault);
    assert!(!pro.join(HOME_POINTER_FILE).exists());

    let fallback_win = HomeEnvSnapshot {
        is_windows: true,
        local_app_data: Some(base.to_path_buf()),
        ..Default::default()
    };
    assert_resolve_parity(&fallback_win, &local_legacy, HomeSource::Fallback);
    assert_prepare_parity(&fallback_win, &local_legacy, HomeSource::Fallback);

    let _db = open_wal_history_db(&local_legacy)?;
    assert!(has_real_user_data(&local_legacy));
    let non_windows = HomeEnvSnapshot {
        is_windows: false,
        home: Some(base.to_path_buf()),
        local_app_data: Some(base.to_path_buf()),
        app_data: Some(roaming.clone()),
        ..Default::default()
    };
    assert_resolve_parity(&non_windows, &pro, HomeSource::ProDefault);
    assert_prepare_parity(&non_windows, &pro, HomeSource::ProDefault);
    assert!(!pro.join(HOME_POINTER_FILE).exists());

    let env_override = HomeEnvSnapshot {
        is_windows: true,
        coop_code_home: Some(explicit.clone()),
        user_profile: Some(base.to_path_buf()),
        local_app_data: Some(base.to_path_buf()),
        app_data: Some(roaming),
        ..Default::default()
    };
    assert_resolve_parity(&env_override, &explicit, HomeSource::EnvVar);
    assert_prepare_parity(&env_override, &explicit, HomeSource::EnvVar);
    assert!(!pro.join(HOME_POINTER_FILE).exists());
    Ok(())
}

#[test]
fn history_beats_settings_unless_home_is_pinned_or_overridden() -> TestResult {
    let root = TempRoot::new("precedence")?;
    let base = root.path();
    let pro = base.join(".coop-code");
    let first = base.join("CoopCodeOffline");
    let legacy = base.join("Co-op Code");
    let pinned = base.join("pinned-home");
    for home in [&pro, &first, &legacy] {
        fs::create_dir_all(home.join("userdata"))?;
    }
    fs::create_dir_all(&pinned)?;

    let mut env = HomeEnvSnapshot {
        is_windows: true,
        user_profile: Some(base.to_path_buf()),
        local_app_data: Some(base.to_path_buf()),
        ..Default::default()
    };

    fs::write(pro.join("userdata/settings.json"), "{}")?;
    fs::write(first.join("userdata/settings.json"), POPULATED_SETTINGS)?;
    assert!(!has_real_user_data(&pro));
    assert!(has_real_user_data(&first));
    assert_resolve_parity(&env, &first, HomeSource::LegacyAdopted);
    assert!(!pro.join(HOME_POINTER_FILE).exists());

    fs::write(pro.join("userdata/settings.json"), POPULATED_SETTINGS)?;
    let modified = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    for home in [&pro, &first] {
        fs::File::options()
            .write(true)
            .open(home.join("userdata/settings.json"))?
            .set_modified(modified)?;
    }
    assert!(has_real_user_data(&pro));
    assert_resolve_parity(&env, &pro, HomeSource::ProDefault);
    assert_prepare_parity(&env, &pro, HomeSource::ProDefault);
    assert!(!pro.join(HOME_POINTER_FILE).exists());

    let broken = first.join("userdata/statev2.sqlite");
    fs::write(&broken, b"bad database")?;
    let _db = open_wal_history_db(&legacy)?;
    assert!(has_real_user_data(&legacy));
    assert_resolve_parity(&env, &legacy, HomeSource::LegacyAdopted);
    assert_eq!(fs::read(&broken)?, b"bad database");

    fs::write(
        pro.join(HOME_POINTER_FILE),
        r#"{"homeDir":"relative-missing"}"#,
    )?;
    assert_eq!(read_home_pointer(&pro), None);
    assert_resolve_parity(&env, &legacy, HomeSource::LegacyAdopted);

    fs::write(
        pro.join(HOME_POINTER_FILE),
        json!({ "homeDir": pinned }).to_string(),
    )?;
    assert_eq!(
        read_home_pointer(&pro),
        Some(HomeResolution {
            path: pinned.clone(),
            source: HomeSource::HomePointer,
        })
    );
    assert_resolve_parity(&env, &pinned, HomeSource::HomePointer);
    assert_prepare_parity(&env, &pinned, HomeSource::HomePointer);

    fs::write(pro.join(HOME_POINTER_FILE), r#"{"mode":"isolated"}"#)?;
    assert_eq!(
        read_home_pointer(&pro),
        Some(HomeResolution {
            path: pro.clone(),
            source: HomeSource::HomePointer,
        })
    );
    assert_resolve_parity(&env, &pro, HomeSource::HomePointer);
    assert_prepare_parity(&env, &pro, HomeSource::HomePointer);

    env.coop_code_home = Some(first.clone());
    assert_resolve_parity(&env, &first, HomeSource::EnvVar);
    assert_prepare_parity(&env, &first, HomeSource::EnvVar);
    Ok(())
}

#[test]
fn prepare_pins_legacy_home_and_persists_server_metadata_in_place() -> TestResult {
    let root = TempRoot::new("prepare-in-place")?;
    let base = root.path();
    let pro = base.join(".coop-code");
    let legacy = base.join("Co-op Code");
    let _db = open_wal_history_db(&legacy)?;
    let env = HomeEnvSnapshot {
        is_windows: true,
        user_profile: Some(base.to_path_buf()),
        local_app_data: Some(base.to_path_buf()),
        ..Default::default()
    };

    assert_resolve_parity(&env, &legacy, HomeSource::LegacyAdopted);
    assert!(!pro.join(HOME_POINTER_FILE).exists());
    assert_eq!(read_home_pointer(&pro), None);

    let prepared = super::prepare_serve_home_from(&env);
    assert_eq!(prepared, legacy);
    assert!(pro.join(HOME_POINTER_FILE).is_file());
    assert_eq!(
        read_home_pointer(&pro),
        Some(HomeResolution {
            path: legacy.clone(),
            source: HomeSource::HomePointer,
        })
    );
    assert!(!pro.join("userdata").exists());

    fs::create_dir_all(pro.join("userdata"))?;
    fs::write(pro.join("userdata/settings.json"), POPULATED_SETTINGS)?;
    assert_resolve_parity(&env, &legacy, HomeSource::HomePointer);
    assert_prepare_parity(&env, &legacy, HomeSource::HomePointer);

    let desktop_root = TempRoot::new("desktop-prepare")?;
    let desktop_base = desktop_root.path();
    let desktop_pro = desktop_base.join(".coop-code");
    let desktop_legacy = desktop_base.join("Co-op Code");
    let _desktop_db = open_wal_history_db(&desktop_legacy)?;
    let desktop_env = HomeEnvSnapshot {
        is_windows: true,
        user_profile: Some(desktop_base.to_path_buf()),
        local_app_data: Some(desktop_base.to_path_buf()),
        ..Default::default()
    };
    assert_eq!(
        coop_sqlite::prepare_default_home_from(&desktop_env),
        HomeResolution {
            path: desktop_legacy.clone(),
            source: HomeSource::LegacyAdopted,
        }
    );
    assert_eq!(
        read_home_pointer(&desktop_pro),
        Some(HomeResolution {
            path: desktop_legacy.clone(),
            source: HomeSource::HomePointer,
        })
    );
    assert_eq!(super::prepare_serve_home_from(&desktop_env), desktop_legacy);

    let secrets = ServerSecretStore::new(secrets_dir_for(&prepared))?;
    let env_id_file = super::environment_id_path(&prepared);
    assert_eq!(
        env_id_file,
        prepared.join("userdata").join(super::ENVIRONMENT_ID_FILE)
    );
    let created_id = super::load_or_create_environment_id(&prepared, &secrets)?;
    assert!(
        created_id
            .strip_prefix("env-")
            .is_some_and(|hex| is_lower_hex(hex, 32))
    );
    assert_eq!(fs::read_to_string(&env_id_file)?.trim(), created_id);
    assert!(secrets.secret_path("coop.environment.id")?.is_file());
    assert!(!super::environment_id_path(&pro).exists());

    let reopened = ServerSecretStore::new(secrets_dir_for(&prepared))?;
    assert_eq!(
        super::load_or_create_environment_id(&prepared, &reopened)?,
        created_id
    );
    fs::remove_file(&env_id_file)?;
    assert_eq!(
        super::load_or_create_environment_id(&prepared, &reopened)?,
        created_id
    );
    fs::write(&env_id_file, "  env-legacy-in-place-id  \n")?;
    assert_eq!(
        super::load_or_create_environment_id(&prepared, &reopened)?,
        "env-legacy-in-place-id"
    );

    let scope_file = super::desktop_host_scope_path(&prepared);
    assert_eq!(
        scope_file,
        prepared
            .join("userdata")
            .join(super::DESKTOP_HOST_SCOPE_FILE)
    );
    let created_scope = super::ensure_desktop_host_scope(&prepared)?;
    assert!(is_lower_hex(&created_scope, 32));
    assert_eq!(fs::read_to_string(&scope_file)?.trim(), created_scope);
    assert!(!super::desktop_host_scope_path(&pro).exists());
    assert_eq!(super::ensure_desktop_host_scope(&prepared)?, created_scope);

    fs::write(&scope_file, "ABCDEF0123456789ABCDEF0123456789\n")?;
    assert_eq!(
        super::ensure_desktop_host_scope(&prepared)?,
        "abcdef0123456789abcdef0123456789"
    );
    fs::write(&scope_file, "invalid-scope\n")?;
    let regenerated = super::ensure_desktop_host_scope(&prepared)?;
    assert!(is_lower_hex(&regenerated, 32));
    assert_eq!(fs::read_to_string(&scope_file)?.trim(), regenerated);
    Ok(())
}
