//! Integration tests for in-place legacy directory adoption and startup idempotency.
//! Uses explicit `HomeEnvSnapshot` values inside unique `std::env::temp_dir()` sandboxes
//! cleaned up on `Drop`, and exercises only real reachable `coop-desktop` / `coop-sqlite` APIs.

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use coop_desktop::boot_paths::ResolvedBundlePaths;
use coop_desktop::legacy_home::prepare_startup_home;
use coop_desktop::legacy_leveldb::{
    LEGACY_LEVELDB_SENTINEL, LEGACY_LOCAL_STORAGE_ALLOWLIST, LEGACY_UI_FILE,
    extract_legacy_ui_local_storage, extract_legacy_ui_local_storage_from_dir, is_allowed_origin,
    is_allowlisted_key,
};
use coop_desktop::supervisor::{ServerOwnerLock, ServerRuntimeRecord, SupervisorError};
use coop_desktop::tray_window::{BootSnapshot, HostPlatform};
use coop_sqlite::owner_lock::{
    OwnerLockError, SqliteOwnerLock, is_state_dir_owned, probe_db_has_user_data,
};
use coop_sqlite::{
    BASELINE_108_MIGRATIONS, HOME_POINTER_FILE, HomeEnvSnapshot, HomeResolution, HomeSource,
    SqliteError, SqliteKernel, has_real_user_data, prepare_default_home_from, read_home_pointer,
    resolve_default_home_dir_from, write_home_pointer_atomic,
};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};

type TestResult = Result<(), Box<dyn Error>>;

struct Sandbox(PathBuf);

impl Sandbox {
    fn new(label: &str) -> io::Result<Self> {
        let root = std::env::temp_dir().canonicalize()?.join(format!(
            "coop-inplace-{label}-{:032x}", rand::random::<u128>()
        ));
        fs::create_dir(&root)?;
        Ok(Self(root))
    }

    fn windows_env(&self) -> HomeEnvSnapshot {
        HomeEnvSnapshot {
            is_windows: true,
            user_profile: Some(self.0.join("profile")),
            local_app_data: Some(self.0.join("local")),
            app_data: Some(self.0.join("roaming")),
            ..Default::default()
        }
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sorted_dir_names(dir: &Path) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    Ok(names)
}

fn seed_legacy_thread_db(home: &Path, thread_id: &str) -> TestResult {
    let userdata = home.join("userdata");
    fs::create_dir_all(&userdata)?;
    let conn = Connection::open(userdata.join("statev2.sqlite"))?;
    conn.execute_batch(
        "PRAGMA journal_mode=WAL;
         CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY);
         CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT PRIMARY KEY);",
    )?;
    conn.execute(
        "INSERT INTO orchestration_v2_projection_threads(thread_id) VALUES (?1)",
        [thread_id],
    )?;
    Ok(())
}

fn assert_pointer_only_in_pro_home(pro_home: &Path, expected_target: &Path) -> TestResult {
    assert_eq!(
        read_home_pointer(pro_home),
        Some(HomeResolution {
            path: expected_target.to_path_buf(),
            source: HomeSource::HomePointer,
        })
    );
    assert!(sorted_dir_names(pro_home)?.iter().all(|name| {
        name == HOME_POINTER_FILE || name == "home-pointer.lock"
    }));
    Ok(())
}

#[path = "fixtures/legacy_leveldb.rs"]
mod leveldb_fixture;
use leveldb_fixture::{build_log_batch, build_sstable, encode_ls_key, encode_ls_val};

fn verify_sentinel_idempotency_in_node(sb_root: &Path, init_js: &str) -> TestResult {
    let script_path = sb_root.join("boot-init.js");
    let runner_path = sb_root.join("verify-sentinel.cjs");
    fs::write(&script_path, init_js)?;
    fs::write(
        &runner_path,
        r#"const fs = require('fs');
const vm = require('vm');
const script = fs.readFileSync(process.argv[2], 'utf8');
const store = new Map([['chat_thread_sidebar_width', '420']]);
let setCalls = 0;
const ipc = { invoke: () => Promise.resolve(null), send() {}, invokeRaw: () => Promise.resolve(null) };
const sandbox = {
  window: { addEventListener() {}, dispatchEvent() {}, __COOP_IPC__: ipc },
  document: { readyState: 'loading', fullscreenElement: null, addEventListener() {} },
  navigator: {},
  Event: class Event { constructor(t) { this.type = t; } },
  CustomEvent: class CustomEvent { constructor(t, o) { this.type = t; this.detail = o && o.detail; } },
  localStorage: {
    getItem(k) { return store.has(k) ? store.get(k) : null; },
    setItem(k, v) { setCalls += 1; store.set(String(k), String(v)); },
    removeItem(k) { store.delete(String(k)); },
  },
  console,
};
vm.runInNewContext(script, sandbox);
const pass1 = Object.fromEntries(store.entries());
const pass1Sets = setCalls;
store.set('coop:theme', 'light');
store.delete('coop:sidebar:working-expanded');
setCalls = 0;
vm.runInNewContext(script, sandbox);
const pass2 = Object.fromEntries(store.entries());
const pass2Sets = setCalls;
process.stdout.write(JSON.stringify({ pass1, pass1Sets, pass2, pass2Sets }));
"#,
    )?;
    // Run the exact fixture through stdin so Node's module loader does not
    // resolve the Windows drive root as a module on hosted runners.
    let output = Command::new("node")
        .args(["--input-type=commonjs", "-"])
        .arg(&script_path)
        .stdin(fs::File::open(&runner_path)?)
        .output()?;
    assert!(
        output.status.success(),
        "node init-script check failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(report["pass1"][LEGACY_LEVELDB_SENTINEL], "1");
    assert_eq!(report["pass1"]["coop:theme"], "dark");
    assert_eq!(report["pass1"]["chat_thread_sidebar_width"], "420");
    assert_eq!(report["pass1"]["coop:sidebar:working-expanded"], "true");
    assert!(report["pass1"].get("coop:composer-drafts:v1").is_none());
    assert!(report["pass1Sets"].as_u64().is_some_and(|n| n >= 4));
    assert_eq!(report["pass2"][LEGACY_LEVELDB_SENTINEL], "1");
    assert_eq!(report["pass2"]["coop:theme"], "light");
    assert!(report["pass2"].get("coop:sidebar:working-expanded").is_none());
    assert_eq!(report["pass2Sets"], 0);
    Ok(())
}

#[test]
fn inplace_legacy_leveldb_allowlist_extraction_and_sentinel_idempotency() -> TestResult {
    let sb = Sandbox::new("leveldb")?;
    let env = sb.windows_env();
    let pro_home = sb.0.join("profile/.coop-code");
    let legacy_home = sb.0.join("roaming").join("CoopCodeOffline");
    seed_legacy_thread_db(&legacy_home, "t-inplace-leveldb")?;

    let ldb_dir = legacy_home.join("desktop-userdata/Local Storage/leveldb");
    fs::create_dir_all(&ldb_dir)?;
    let lock_path = ldb_dir.join("LOCK");
    let sst_path = ldb_dir.join("000005.ldb");
    let log_path = ldb_dir.join("000006.log");
    fs::write(&lock_path, b"electron-lock")?;

    let key = |name| encode_ls_key("coop-code://app", name, false);
    let ui_key = "coop:ui-state:v1";
    assert!(is_allowed_origin("coop-code://app"));
    assert!(!is_allowed_origin("http://127.0.0.1:4123"));
    assert!(is_allowlisted_key(ui_key) && LEGACY_LOCAL_STORAGE_ALLOWLIST.contains(&ui_key));
    assert!(!is_allowlisted_key("coop:composer-drafts:v1"));

    let sst = build_sstable(vec![
        (encode_ls_key("coop-code://app", "coop:theme", true), 1, 1, encode_ls_val("light", true)),
        (key("chat_thread_sidebar_width"), 2, 1, encode_ls_val("280", false)),
        (key("chat_thread_sidebar_open"), 3, 1, encode_ls_val("true", false)),
        (key("coop:last-used-project:v1"), 4, 1, encode_ls_val(r#""env:p1""#, false)),
        (key("coop:composer-drafts:v1"), 5, 1, encode_ls_val("excluded-draft", false)),
        (key("coop:client-settings:v1"), 6, 1, encode_ls_val("excluded-settings", false)),
        (key("coop:themes:v1"), 7, 1, encode_ls_val("excluded-themes", false)),
        (key("coop.fileExplorerOpen"), 8, 1, encode_ls_val("invalid-bool", false)),
        (key("coop.threadDetailsWidth"), 9, 1, encode_ls_val("300", false)),
    ]);
    fs::write(&sst_path, &sst)?;

    let raw_ui_state = json!({
        "projectOrder": ["env:F:\\repo", "env:/work", null, "https://rejected.example/"],
        "projectExpandedById": {"env:F:\\repo": false, "bad": 42},
        "sidebarProjectScopeKeys": ["env:/work"],
        "defaultAdvertisedEndpointKey": "excluded",
        "threadLastVisitedAtById": {"env:t1": "excluded"},
        "unexpected": "excluded"
    });
    let log = build_log_batch(
        10,
        &[
            (1, key("coop:theme"), encode_ls_val("dark", false)),
            (0, encode_ls_key("coop-code://app", "chat_thread_sidebar_open", true), Vec::new()),
            (1, key(ui_key), encode_ls_val(&raw_ui_state.to_string(), true)),
            (1, key("coop:sidebar:working-expanded"), encode_ls_val("true", false)),
            (1, encode_ls_key("http://127.0.0.1:4123", "coop:theme", false), encode_ls_val("light", false)),
            (1, encode_ls_key("https://evil.example", "coop:theme", false), encode_ls_val("light", false)),
            (1, key("coop.threadDetailsWidth"), encode_ls_val("-5", false)),
        ],
    );
    fs::write(&log_path, &log)?;
    let ldb_entries_before = sorted_dir_names(&ldb_dir)?;

    let first = prepare_default_home_from(&env);
    assert_eq!(first, HomeResolution { path: legacy_home.clone(), source: HomeSource::LegacyAdopted });
    assert_pointer_only_in_pro_home(&pro_home, &legacy_home)?;
    let pointer_bytes = fs::read(pro_home.join(HOME_POINTER_FILE))?;

    let expected_pinned = HomeResolution { path: legacy_home.clone(), source: HomeSource::HomePointer };
    assert_eq!(resolve_default_home_dir_from(&env), expected_pinned);
    assert_eq!(prepare_default_home_from(&env), expected_pinned);
    assert_eq!(prepare_startup_home(&env), legacy_home);
    assert_eq!(fs::read(pro_home.join(HOME_POINTER_FILE))?, pointer_bytes);

    let bundle_paths = ResolvedBundlePaths::resolve_from(
        &sb.0.join("bundle/debug/bin"),
        first.path.clone(),
        false,
        None,
        None,
        &env,
    );
    assert_eq!(bundle_paths.home_dir, legacy_home);
    assert!(!bundle_paths.explicit_home);
    assert_eq!(
        bundle_paths.webview_profile_dir,
        sb.0.join("local").join("Co-op Code").join("EBWebView")
    );

    let extracted_first: BTreeMap<String, String> = extract_legacy_ui_local_storage(&first.path);
    let extracted_second = extract_legacy_ui_local_storage(&first.path);
    let extracted_direct = extract_legacy_ui_local_storage_from_dir(&ldb_dir)?;
    assert_eq!(extracted_first, extracted_second);
    assert_eq!(extracted_first, extracted_direct);
    assert_eq!(extracted_first.len(), 5);
    assert_eq!(extracted_first.get("coop:theme").map(String::as_str), Some("dark"));
    assert_eq!(extracted_first.get("chat_thread_sidebar_width").map(String::as_str), Some("280"));
    assert_eq!(extracted_first.get("coop:last-used-project:v1").map(String::as_str), Some(r#""env:p1""#));
    assert_eq!(extracted_first.get("coop:sidebar:working-expanded").map(String::as_str), Some("true"));
    let sanitized_ui = extracted_first.get(ui_key).ok_or("missing sanitized ui state")?;
    assert_eq!(
        serde_json::from_str::<Value>(sanitized_ui)?,
        json!({
            "projectOrder": ["env:F:\\repo", "env:/work"],
            "projectExpandedById": {"env:F:\\repo": false},
            "sidebarProjectScopeKeys": ["env:/work"]
        })
    );
    assert!(!legacy_home.join("userdata").join(LEGACY_UI_FILE).try_exists()?);
    assert_eq!(fs::read(&sst_path)?, sst);
    assert_eq!(fs::read(&log_path)?, log);
    assert_eq!(fs::read(&lock_path)?, b"electron-lock");
    assert_eq!(sorted_dir_names(&ldb_dir)?, ldb_entries_before);

    let empty_boot = BootSnapshot::for_platform(HostPlatform::Win32);
    assert!(!empty_boot.render_init_script()?.contains(LEGACY_LEVELDB_SENTINEL));

    let mut boot = BootSnapshot::for_platform(HostPlatform::Win32);
    boot.legacy_local_storage = extracted_first;
    let init_js = boot.render_init_script()?;
    verify_sentinel_idempotency_in_node(&sb.0, &init_js)?;
    Ok(())
}

fn seed_legacy_migration_v1_db(home: &Path, event_id: &str) -> TestResult {
    let userdata = home.join("userdata");
    fs::create_dir_all(&userdata)?;
    let conn = Connection::open(userdata.join("statev2.sqlite"))?;
    conn.execute_batch(
        "PRAGMA journal_mode=WAL;
         PRAGMA wal_autocheckpoint=0;
         CREATE TABLE effect_sql_migrations(
             migration_id INTEGER PRIMARY KEY,
             name TEXT NOT NULL,
             created_at DATETIME NOT NULL DEFAULT current_timestamp
         );
         INSERT INTO effect_sql_migrations(migration_id, name)
         VALUES (1, 'OrchestrationEvents');
         CREATE TABLE orchestration_events (
             sequence INTEGER PRIMARY KEY AUTOINCREMENT,
             event_id TEXT NOT NULL UNIQUE,
             aggregate_kind TEXT NOT NULL,
             stream_id TEXT NOT NULL,
             stream_version INTEGER NOT NULL,
             event_type TEXT NOT NULL,
             occurred_at TEXT NOT NULL,
             command_id TEXT,
             causation_event_id TEXT,
             correlation_id TEXT,
             actor_kind TEXT NOT NULL,
             payload_json TEXT NOT NULL,
             metadata_json TEXT NOT NULL
         );",
    )?;
    conn.execute(
        "INSERT INTO orchestration_events(
             event_id, aggregate_kind, stream_id, stream_version,
             event_type, occurred_at, actor_kind, payload_json, metadata_json
         ) VALUES (?1, 'thread', 't-legacy', 0, 'thread.updated', '2026-01-01T00:00:00.000Z', 'server', '{}', '{}')",
        [event_id],
    )?;
    Ok(())
}

#[test]
fn inplace_adopted_provider_caches_and_pointer_remain_readonly() -> TestResult {
    let sb = Sandbox::new("provider-caches")?;
    let env = sb.windows_env();
    let pro_home = sb.0.join("profile/.coop-code");
    let legacy_home = sb.0.join("local").join("CoopCodeOffline");
    seed_legacy_migration_v1_db(&legacy_home, "evt-provider-cache-1")?;

    let migrated = legacy_home.join("userdata/provider-caches");
    let current = legacy_home.join("caches");
    fs::create_dir_all(&migrated)?;
    fs::create_dir(&current)?;
    fs::write(migrated.join("work.json"), br#"{"version":"old"}"#)?;
    fs::write(current.join("work.json"), br#"{"version":"new"}"#)?;
    let adopted = prepare_default_home_from(&env);
    assert_eq!(adopted, HomeResolution { path: legacy_home.clone(), source: HomeSource::LegacyAdopted });
    assert_pointer_only_in_pro_home(&pro_home, &legacy_home)?;
    let pointer_bytes = fs::read(pro_home.join(HOME_POINTER_FILE))?;

    let state_dir = adopted.path.join("userdata");
    let owner = SqliteOwnerLock::acquire(&state_dir)?;
    let kernel = SqliteKernel::open(&state_dir.join("statev2.sqlite"))?;
    assert!(extract_legacy_ui_local_storage(&adopted.path).is_empty());
    kernel.shutdown()?;
    drop(owner);

    // Existing valid pointer is never overwritten by subsequent pins or newly created pro data.
    write_home_pointer_atomic(&pro_home, &pro_home)?;
    assert_eq!(fs::read(pro_home.join(HOME_POINTER_FILE))?, pointer_bytes);
    seed_legacy_thread_db(&pro_home, "t-pro-after-pin")?;
    let expected_pinned = HomeResolution { path: legacy_home.clone(), source: HomeSource::HomePointer };
    assert_eq!(resolve_default_home_dir_from(&env), expected_pinned);
    assert_eq!(prepare_default_home_from(&env), expected_pinned);

    assert_eq!(fs::read(migrated.join("work.json"))?, br#"{"version":"old"}"#);
    assert_eq!(fs::read(current.join("work.json"))?, br#"{"version":"new"}"#);
    assert!(!pro_home.join("userdata/provider-caches").try_exists()?);
    Ok(())
}

#[test]
fn inplace_sqlite_kernel_prerust_backup_idempotency_and_owner_lock_exclusivity() -> TestResult {
    let sb = Sandbox::new("sqlite-owner")?;
    let env = sb.windows_env();
    let legacy_home = sb.0.join("local").join("CoopCodeOffline");
    seed_legacy_migration_v1_db(&legacy_home, "evt-legacy-1")?;
    assert!(has_real_user_data(&legacy_home));

    let adopted = prepare_default_home_from(&env);
    assert_eq!(adopted, HomeResolution { path: legacy_home.clone(), source: HomeSource::LegacyAdopted });
    let state_dir = adopted.path.join("userdata");
    let db_path = state_dir.join("statev2.sqlite");
    let owner_db_path = state_dir.join("server-owner.sqlite");

    assert!(!is_state_dir_owned(&state_dir));
    assert!(probe_db_has_user_data(&state_dir));

    let owner_lock = ServerOwnerLock::acquire(&state_dir)?;
    assert_eq!(owner_lock.owner_db_path(), owner_db_path.as_path());
    let runtime = ServerRuntimeRecord {
        pid: 4242,
        port: 3773,
        host: String::from("127.0.0.1"),
        started_at_ms: 1_700_000_000_000,
    };
    owner_lock.write_runtime_record(&runtime)?;
    assert!(is_state_dir_owned(&state_dir));
    assert!(matches!(
        ServerOwnerLock::acquire(&state_dir),
        Err(SupervisorError::AlreadyOwned { owner: Some(found) }) if found == runtime
    ));
    assert!(matches!(
        SqliteOwnerLock::acquire(&state_dir),
        Err(OwnerLockError::AlreadyOwned { lock_path, pid: Some(4242), port: Some(3773), .. })
            if lock_path == owner_db_path
    ));
    let contender = Connection::open(&owner_db_path)?;
    assert!(contender.execute_batch("PRAGMA busy_timeout=0; BEGIN EXCLUSIVE").is_err());
    drop(contender);
    assert!(probe_db_has_user_data(&state_dir));

    let kernel = SqliteKernel::open(&db_path)?;
    let receipt = kernel
        .backup_receipt()
        .ok_or("expected pre-rust backup receipt on existing legacy DB")?
        .clone();
    let backup_path = state_dir.join("statev2.sqlite.pre-rust.bak");
    let manifest_path = state_dir.join("statev2.sqlite.pre-rust.bak.manifest.json");
    assert_eq!(receipt.destination(), backup_path.as_path());
    assert!(backup_path.is_file());
    assert!(manifest_path.is_file());
    assert_eq!(receipt.original().ledger.len(), 1);
    assert_eq!(receipt.original().sequences.get("orchestration_events"), Some(&1));
    assert!(matches!(
        SqliteKernel::open(&db_path),
        Err(SqliteError::ServerOwnsDatabase { .. })
    ));

    let backup_bytes = fs::read(&backup_path)?;
    let manifest_bytes = fs::read(&manifest_path)?;
    let baseline_count = i64::try_from(BASELINE_108_MIGRATIONS.len())?;
    assert_eq!(
        kernel.read(|db| Ok(db.query_row(
            "SELECT count(*) FROM effect_sql_migrations",
            [],
            |r| r.get::<_, i64>(0),
        )?))?,
        baseline_count
    );
    kernel.submit_write(|tx| {
        tx.execute(
            "INSERT INTO orchestration_events(
                 event_id, aggregate_kind, stream_id, stream_version,
                 event_type, occurred_at, actor_kind, payload_json, metadata_json
             ) VALUES ('evt-rust-2', 'thread', 't-legacy', 1, 'thread.updated', '2026-01-02T00:00:00.000Z', 'server', '{}', '{}')",
            [],
        )?;
        Ok(())
    })?;
    kernel.shutdown()?;
    assert!(matches!(kernel.read(|_| Ok(())), Err(SqliteError::ShuttingDown)));

    let reopened = SqliteKernel::open(&db_path)?;
    assert_eq!(reopened.backup_receipt(), Some(&receipt));
    assert_eq!(fs::read(&backup_path)?, backup_bytes);
    assert_eq!(fs::read(&manifest_path)?, manifest_bytes);

    let snapshot_conn = Connection::open_with_flags(&backup_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    assert_eq!(
        snapshot_conn.query_row("SELECT count(*) FROM effect_sql_migrations", [], |r| r.get::<_, i64>(0))?,
        1
    );
    assert_eq!(
        snapshot_conn.query_row("SELECT event_id FROM orchestration_events", [], |r| r.get::<_, String>(0))?,
        "evt-legacy-1"
    );
    drop(snapshot_conn);
    assert_eq!(
        reopened.read(|db| Ok(db.query_row(
            "SELECT count(*) FROM orchestration_events",
            [],
            |r| r.get::<_, i64>(0),
        )?))?,
        2
    );
    reopened.shutdown()?;

    owner_lock.clear_runtime_record();
    drop(owner_lock);
    assert!(!is_state_dir_owned(&state_dir));
    let reacquired = SqliteOwnerLock::acquire(&state_dir)?;
    assert!(is_state_dir_owned(&state_dir));
    drop(reacquired);
    assert!(!is_state_dir_owned(&state_dir));
    Ok(())
}

#[cfg(windows)]
mod win_os_crypt_inplace_tests {
    use std::sync::Arc;

    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD as BASE64;
    use coop_desktop::keyring_store::{
        DesktopKeyringStore, InMemoryKeyringBackend, OsCredentialPlatform,
    };
    use coop_desktop::legacy_os_crypt::{
        OsCryptError, dpapi_protect, encrypt_v10, import_legacy_connection_catalog,
        read_legacy_partition_cookies, unwrap_local_state_key,
    };
    use sha2::{Digest as _, Sha256};

    use super::*;

    #[test]
    fn inplace_adopted_oscrypt_and_partitions_remain_unchanged() -> TestResult {
        let sb = Sandbox::new("oscrypt-partitions")?;
        let env = sb.windows_env();
        let pro_home = sb.0.join("profile/.coop-code");
        let legacy_home = sb.0.join("roaming").join("CoopCodeOffline");
        seed_legacy_thread_db(&legacy_home, "t-oscrypt")?;

        let key: [u8; 32] = [0x3a; 32];
        let nonce: [u8; 12] = [0x11; 12];
        let mut dpapi_blob = b"DPAPI".to_vec();
        dpapi_blob.extend_from_slice(&dpapi_protect(&key)?);

        let desktop_ud = legacy_home.join("desktop-userdata");
        fs::create_dir_all(&desktop_ud)?;
        let local_state_path = desktop_ud.join("Local State");
        fs::write(
            &local_state_path,
            json!({ "os_crypt": { "encrypted_key": BASE64.encode(&dpapi_blob) } }).to_string(),
        )?;

        let original_catalog = r#"{"version":1,"hosts":[{"id":"legacy-host"}]}"#;
        let updated_catalog = r#"{"version":1,"hosts":[{"id":"updated-host"}]}"#;
        let enc_catalog = BASE64.encode(encrypt_v10(&key, &nonce, original_catalog.as_bytes())?);
        let catalog_path = legacy_home.join("userdata/connection-catalog.json");
        fs::write(
            &catalog_path,
            json!({ "version": 1, "encryptedCatalog": enc_catalog }).to_string(),
        )?;

        let net_dir = desktop_ud.join("Partitions/coop-chat-browser/Network");
        fs::create_dir_all(&net_dir)?;
        let cookies_path = net_dir.join("Cookies");
        let host = ".chat.example.test";
        let mut prefixed = Sha256::digest(host.as_bytes()).to_vec();
        prefixed.extend_from_slice(b"session-token-value");
        let enc_cookie = encrypt_v10(&key, &nonce, &prefixed)?;
        {
            let conn = Connection::open(&cookies_path)?;
            conn.execute_batch(
                "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);
                 INSERT INTO meta VALUES ('version', '24');
                 CREATE TABLE cookies (
                     host_key TEXT, name TEXT, value TEXT, encrypted_value BLOB,
                     path TEXT, expires_utc INTEGER, is_secure INTEGER,
                     is_httponly INTEGER, samesite INTEGER
                 );",
            )?;
            conn.execute(
                "INSERT INTO cookies VALUES (?1, 'sid', '', ?2, '/', 200, 1, 1, 1)",
                rusqlite::params![host, enc_cookie],
            )?;
            conn.execute(
                "INSERT INTO cookies VALUES ('.plain.test', 'theme', 'dark', X'', '/', 0, 0, 0, 0)",
                [],
            )?;
        }

        let local_state_before = fs::read(&local_state_path)?;
        let catalog_before = fs::read(&catalog_path)?;
        let cookies_before = fs::read(&cookies_path)?;
        let net_entries_before = sorted_dir_names(&net_dir)?;

        let first = prepare_default_home_from(&env);
        assert_eq!(first, HomeResolution { path: legacy_home.clone(), source: HomeSource::LegacyAdopted });
        assert_pointer_only_in_pro_home(&pro_home, &legacy_home)?;
        let second = prepare_default_home_from(&env);
        assert_eq!(second, HomeResolution { path: legacy_home.clone(), source: HomeSource::HomePointer });

        assert_eq!(unwrap_local_state_key(&first.path.join("desktop-userdata/Local State"))?, key);
        let keyring = DesktopKeyringStore::with_backend(
            Some("inplace-oscrypt"),
            OsCredentialPlatform::WindowsCredentialManager,
            Arc::new(InMemoryKeyringBackend::default()),
        );
        assert!(import_legacy_connection_catalog(&first.path, &keyring)?);
        assert_eq!(keyring.get_connection_catalog()?.as_deref(), Some(original_catalog));
        assert!(!import_legacy_connection_catalog(&first.path, &keyring)?);
        keyring.set_connection_catalog(updated_catalog)?;
        assert!(!import_legacy_connection_catalog(&first.path, &keyring)?);
        assert_eq!(keyring.get_connection_catalog()?.as_deref(), Some(updated_catalog));

        let cookies_first = read_legacy_partition_cookies(&first.path, "coop-chat-browser")?;
        let cookies_second = read_legacy_partition_cookies(&first.path, "coop-chat-browser")?;
        assert_eq!(cookies_first, cookies_second);
        assert_eq!(cookies_first.len(), 2);
        assert_eq!(cookies_first[0].value, "session-token-value");
        assert_eq!(cookies_first[1].value, "dark");
        assert!(matches!(
            read_legacy_partition_cookies(&first.path, "../escape"),
            Err(OsCryptError::InvalidPartition(_))
        ));

        assert_eq!(fs::read(&local_state_path)?, local_state_before);
        assert_eq!(fs::read(&catalog_path)?, catalog_before);
        assert_eq!(fs::read(&cookies_path)?, cookies_before);
        assert_eq!(sorted_dir_names(&net_dir)?, net_entries_before);
        assert!(!pro_home.join("desktop-userdata").try_exists()?);
        Ok(())
    }
}

#[cfg(not(windows))]
mod non_windows_os_crypt_inplace_tests {
    use coop_desktop::legacy_os_crypt::{
        OsCryptError, read_legacy_partition_cookies, unwrap_local_state_key,
    };

    use super::*;

    #[test]
    fn non_windows_oscrypt_and_partitions_remain_unchanged() -> TestResult {
        let sb = Sandbox::new("oscrypt-nonwin")?;
        let env = sb.windows_env();
        let legacy_home = sb.0.join("roaming").join("CoopCodeOffline");
        seed_legacy_thread_db(&legacy_home, "t-oscrypt-nonwin")?;

        let desktop_ud = legacy_home.join("desktop-userdata");
        let net_dir = desktop_ud.join("Partitions/coop-chat-browser/Network");
        fs::create_dir_all(&net_dir)?;
        let local_state_path = desktop_ud.join("Local State");
        let cookies_path = net_dir.join("Cookies");
        let local_state_bytes = br#"{"os_crypt":{"encrypted_key":"RFBBUEl4eHh4"}}"#;
        let cookies_bytes = b"synthetic-cookies-placeholder";
        fs::write(&local_state_path, local_state_bytes)?;
        fs::write(&cookies_path, cookies_bytes)?;

        let adopted = prepare_default_home_from(&env);
        assert_eq!(adopted, HomeResolution { path: legacy_home.clone(), source: HomeSource::LegacyAdopted });
        assert!(matches!(
            unwrap_local_state_key(&adopted.path.join("desktop-userdata/Local State")),
            Err(OsCryptError::UnsupportedPlatform)
        ));
        assert!(matches!(
            read_legacy_partition_cookies(&adopted.path, "coop-chat-browser"),
            Err(OsCryptError::UnsupportedPlatform)
        ));
        assert_eq!(fs::read(&local_state_path)?, local_state_bytes);
        assert_eq!(fs::read(&cookies_path)?, cookies_bytes);
        Ok(())
    }
}
