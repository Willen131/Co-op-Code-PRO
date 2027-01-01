//! Integration tests for Track 4: smart home takeover, Win32 DPAPI/AES-256-GCM, LevelDB extraction & atomic settings.
//! All tests run exclusively in isolated temp directories and never touch live user data.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use coop_desktop::host_port::{read_client_settings_file, write_client_settings_atomic};
use coop_desktop::legacy_home::{
    HOME_POINTER_FILE, HomeEnvSnapshot, HomeSource, load_desktop_window_bounds,
    resolve_default_home_dir_from,
};
use coop_desktop::legacy_leveldb::{
    LEGACY_LEVELDB_SENTINEL, LEGACY_LOCAL_STORAGE_ALLOWLIST,
    extract_legacy_ui_local_storage_from_dir,
};
use coop_desktop::tray_window::{BootSnapshot, HostPlatform, WindowBounds};
use rusqlite::Connection;
use serde_json::json;

#[path = "fixtures/legacy_leveldb.rs"]
mod leveldb_fixture;
use leveldb_fixture::{build_log_batch, build_sstable, encode_ls_key, encode_ls_val};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

struct Sandbox(PathBuf);

impl Sandbox {
    fn new(label: &str) -> Result<Self, std::io::Error> {
        let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().canonicalize()?.join(format!("coop-t4-{label}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn create_state_db(home: &Path, with_project_row: bool, with_v2_thread: bool) -> Result<(), rusqlite::Error> {
    let ud = home.join("userdata");
    let _ = fs::create_dir_all(&ud);
    let conn = Connection::open(ud.join("statev2.sqlite"))?;
    conn.execute_batch(
        "CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY);
         CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT PRIMARY KEY);",
    )?;
    if with_project_row {
        conn.execute("INSERT INTO projection_projects VALUES ('p1')", [])?;
    }
    if with_v2_thread {
        conn.execute("INSERT INTO orchestration_v2_projection_threads VALUES ('t1')", [])?;
    }
    Ok(())
}

#[test]
fn smart_home_resolution_matrix() -> Result<(), Box<dyn std::error::Error>> {
    let sb = Sandbox::new("home")?;
    let profile = sb.path().join("userprofile");
    let pro = profile.join(".coop-code");
    let local = sb.path().join("localappdata");
    let roaming = sb.path().join("appdata");
    let env_home = sb.path().join("explicit-env");
    let legacy_local = local.join("CoopCodeOffline");
    let legacy_roaming = roaming.join("CoopCodeOffline");
    let legacy_spaced = local.join("Co-op Code");
    for d in [&pro, &legacy_local, &legacy_roaming, &legacy_spaced] {
        fs::create_dir_all(d)?;
    }

    let base_env = HomeEnvSnapshot {
        is_windows: true,
        coop_code_home: None,
        user_profile: Some(profile.clone()),
        home: None,
        local_app_data: Some(local.clone()),
        app_data: Some(roaming.clone()),
    };

    // Neither populated -> pro default
    let r = resolve_default_home_dir_from(&base_env);
    assert_eq!((r.path, r.source), (pro.clone(), HomeSource::ProDefault));

    // Empty pro DB + legacy roaming populated -> adopts roaming legacy
    create_state_db(&pro, false, false)?;
    create_state_db(&legacy_roaming, false, true)?;
    let r = resolve_default_home_dir_from(&base_env);
    assert_eq!((r.path, r.source), (legacy_roaming.clone(), HomeSource::LegacyAdopted));

    // Settings alone must not hide history in another directory.
    fs::create_dir_all(legacy_local.join("userdata"))?;
    fs::write(legacy_local.join("userdata/settings.json"), "{}")?;
    let r = resolve_default_home_dir_from(&base_env);
    assert_eq!((r.path, r.source), (legacy_roaming.clone(), HomeSource::LegacyAdopted));

    fs::create_dir_all(pro.join("userdata"))?;
    fs::write(pro.join("userdata/settings.json"), "{}")?;
    let r = resolve_default_home_dir_from(&base_env);
    assert_eq!((r.path, r.source), (legacy_roaming.clone(), HomeSource::LegacyAdopted));

    // Pointer override wins over populated pro
    let custom = sb.path().join("pointed");
    fs::create_dir(&custom)?;
    fs::write(pro.join(HOME_POINTER_FILE), json!({ "homeDir": custom }).to_string())?;
    let r = resolve_default_home_dir_from(&base_env);
    assert_eq!((r.path, r.source), (custom, HomeSource::HomePointer));

    // Isolated mode pointer pins back to pro
    fs::write(pro.join(HOME_POINTER_FILE), r#"{"mode":"isolated"}"#)?;
    let r = resolve_default_home_dir_from(&base_env);
    assert_eq!((r.path, r.source), (pro.clone(), HomeSource::HomePointer));

    // Explicit env var always wins
    let mut with_env = base_env;
    with_env.coop_code_home = Some(env_home.clone());
    let r = resolve_default_home_dir_from(&with_env);
    assert_eq!((r.path, r.source), (env_home, HomeSource::EnvVar));
    Ok(())
}

#[test]
fn desktop_window_bounds_and_atomic_client_settings() -> Result<(), Box<dyn std::error::Error>> {
    let sb = Sandbox::new("bounds")?;
    let ud = sb.path().join("userdata");
    fs::create_dir_all(&ud)?;
    fs::write(
        ud.join("desktop-settings.json"),
        r#"{"mainWindowBounds":{"x":100,"y":60,"width":1440,"height":900,"isMaximized":true}}"#,
    )?;
    assert_eq!(
        load_desktop_window_bounds(sb.path()),
        Some(WindowBounds { x: 100, y: 60, width: 1440, height: 900, is_maximized: true })
    );
    fs::write(
        ud.join("desktop-settings.json"),
        r#"{"mainWindowBounds":{"x":-32000,"y":-32000,"width":160,"height":28}}"#,
    )?;
    assert_eq!(load_desktop_window_bounds(sb.path()), None);

    let settings_path = ud.join("client-settings.json");
    let first = json!({ "language": "zh-CN", "closeToTray": true });
    write_client_settings_atomic(&settings_path, &first)?;
    assert_eq!(read_client_settings_file(&settings_path), first);
    let second = json!({ "language": "en-US", "closeToTray": false });
    write_client_settings_atomic(&settings_path, &second)?;
    assert_eq!(read_client_settings_file(&settings_path), second);
    let entries: Vec<_> = fs::read_dir(&ud)?.collect::<Result<_, _>>()?;
    assert!(!entries.iter().any(|e| e.file_name().to_string_lossy().ends_with(".tmp")));
    Ok(())
}

#[test]
fn leveldb_allowlist_extraction_and_init_script_validity() -> Result<(), Box<dyn std::error::Error>> {
    let sb = Sandbox::new("ldb")?;
    use coop_desktop::legacy_leveldb::{
        LEGACY_UI_FILE, extract_legacy_ui_local_storage,
    };
    let source = sb.path().join("source");
    let ldb_dir = source.join("desktop-userdata/Local Storage/leveldb");
    fs::create_dir_all(&ldb_dir)?;
    fs::write(ldb_dir.join("LOCK"), b"locked")?;
    let key = |name| encode_ls_key("coop-code://app", name, false);
    let ui = "coop:ui-state:v1";
    assert!(LEGACY_LOCAL_STORAGE_ALLOWLIST.contains(&ui));
    let sst = build_sstable(vec![
        (encode_ls_key("coop-code://app", "coop:theme", true), 1, 1, encode_ls_val("light", true)),
        (key("chat_thread_sidebar_width"), 2, 1, encode_ls_val("280", false)),
        (key("chat_thread_sidebar_open"), 3, 1, encode_ls_val("true", false)),
        (key("coop:last-used-project:v1"), 4, 1, encode_ls_val(r#""env:p1""#, false)),
        (key("coop:composer-drafts:v1"), 5, 1, encode_ls_val("excluded", false)),
        (key("coop:client-settings:v1"), 6, 1, encode_ls_val("excluded", false)),
        (key("coop:themes:v1"), 7, 1, encode_ls_val("excluded", false)),
        (key("coop.fileExplorerOpen"), 8, 1, encode_ls_val("invalid", false)),
        (key("coop.threadDetailsWidth"), 9, 1, encode_ls_val("300", false)),
    ]);
    fs::write(ldb_dir.join("000005.ldb"), sst)?;
    let state = serde_json::json!({
        "projectOrder": ["env:F:\\项目", "env:/repo", null, "https://invalid.example/"],
        "projectExpandedById": {"env:F:\\项目": false, "unknown": 3},
        "sidebarProjectScopeKeys": ["env:/repo"],
        "defaultAdvertisedEndpointKey": "excluded",
        "threadLastVisitedAtById": {"env:t1": "excluded"},
        "unexpected": "excluded"
    });
    let log = build_log_batch(10, &[
        (1, key("coop:theme"), encode_ls_val("dark", false)),
        (0, encode_ls_key("coop-code://app", "chat_thread_sidebar_open", true), Vec::new()),
        (1, key(ui), encode_ls_val(&state.to_string(), true)),
        (1, key("coop:sidebar:working-expanded"), encode_ls_val("true", false)),
        (1, encode_ls_key("http://127.0.0.1:4123", "coop:theme", false), encode_ls_val("light", false)),
        (1, encode_ls_key("https://invalid.example", "coop:theme", false), encode_ls_val("light", false)),
        (1, key("coop.threadDetailsWidth"), encode_ls_val("-5", false)),
    ]);
    fs::write(ldb_dir.join("000006.log"), log)?;

    let extracted = extract_legacy_ui_local_storage_from_dir(&ldb_dir)?;
    assert!(ldb_dir.join("LOCK").is_file());
    assert_eq!(extracted.len(), 5);
    assert_eq!(extracted["coop:theme"], "dark");
    assert_eq!(extracted["chat_thread_sidebar_width"], "280");
    assert_eq!(extracted["coop:last-used-project:v1"], r#""env:p1""#);
    assert_eq!(extracted["coop:sidebar:working-expanded"], "true");
    assert_eq!(serde_json::from_str::<serde_json::Value>(&extracted[ui])?, serde_json::json!({
        "projectOrder": ["env:F:\\项目", "env:/repo"],
        "projectExpandedById": {"env:F:\\项目": false},
        "sidebarProjectScopeKeys": ["env:/repo"]
    }));

    assert_eq!(extract_legacy_ui_local_storage(&source), extracted);
    assert!(!source.join("userdata").try_exists()?);

    // Profiles migrated by earlier releases can still contain the sanitized cache.
    let target = sb.path().join("previously-migrated");
    fs::create_dir_all(target.join("userdata"))?;
    let cache = target.join("userdata").join(LEGACY_UI_FILE);
    fs::write(&cache, serde_json::to_vec(&extracted)?)?;
    assert_eq!(extract_legacy_ui_local_storage(&target), extracted);
    fs::write(cache, r#"{"coop:theme":"dark","coop:composer-drafts:v1":"excluded"}"#)?;
    assert_eq!(extract_legacy_ui_local_storage(&target).len(), 1);

    let mut boot = BootSnapshot::for_platform(HostPlatform::Win32);
    boot.legacy_local_storage = extracted;
    boot.legacy_local_storage.insert("coop:theme".into(), "dark-</script>-\"ok\"".into());
    let js = boot.render_init_script()?;
    assert!(js.contains(LEGACY_LEVELDB_SENTINEL));
    assert!(js.contains("<\\/script>"));
    assert!(!js.contains("excluded"));

    let js_path = sb.path().join("init.js");
    fs::write(&js_path, &js)?;
    let output = std::process::Command::new("node")
        .args(["--check", "-"])
        .stdin(fs::File::open(&js_path)?)
        .output()?;
    assert!(output.status.success(), "node --check failed: {}", String::from_utf8_lossy(&output.stderr));
    Ok(())
}

#[cfg(windows)]
mod win_os_crypt_tests {
    use std::sync::Arc;

    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD as BASE64;
    use coop_desktop::keyring_store::{
        DesktopKeyringStore, InMemoryKeyringBackend, OsCredentialPlatform,
    };
    use coop_desktop::legacy_os_crypt::{
        OsCryptError, decrypt_v10, dpapi_protect, encrypt_v10, import_legacy_connection_catalog,
        read_legacy_partition_cookies, strip_chromium_v24_domain_hash, unwrap_local_state_key,
    };
    use sha2::{Digest as _, Sha256};

    use super::*;

    #[test]
    fn dpapi_bcrypt_v10_domain_hash_catalog_and_cookies() -> Result<(), Box<dyn std::error::Error>> {
        let sb = Sandbox::new("oscrypt")?;
        let key: [u8; 32] = [0x42; 32];
        let nonce: [u8; 12] = [0x07; 12];

        // 1. DPAPI Local State round-trip + app-bound v20 rejection
        let mut dpapi_blob = b"DPAPI".to_vec();
        dpapi_blob.extend_from_slice(&dpapi_protect(&key)?);
        let du = sb.path().join("desktop-userdata");
        fs::create_dir_all(&du)?;
        let local_state = du.join("Local State");
        fs::write(&local_state, json!({ "os_crypt": { "encrypted_key": BASE64.encode(&dpapi_blob) } }).to_string())?;
        assert_eq!(unwrap_local_state_key(&local_state)?, key);

        let v20_state = du.join("Local State.v20");
        fs::write(&v20_state, r#"{"os_crypt":{"app_bound_encrypted_key":"AAAA"}}"#)?;
        assert!(matches!(unwrap_local_state_key(&v20_state), Err(OsCryptError::UnsupportedAppBoundV20)));

        // 2. AES-256-GCM v10 round-trip (normal, empty, tampered)
        let msg = b"synthetic-non-secret-payload";
        let mut enc = encrypt_v10(&key, &nonce, msg)?;
        assert_eq!(decrypt_v10(&key, &enc)?, msg);
        let enc_empty = encrypt_v10(&key, &nonce, b"")?;
        assert_eq!(decrypt_v10(&key, &enc_empty)?, b"");
        if let Some(last) = enc.last_mut() { *last ^= 0xff; }
        assert!(decrypt_v10(&key, &enc).is_err());

        // 3. Chromium v24 domain hash stripping
        let host = ".example.test";
        let mut prefixed = Sha256::digest(host.as_bytes()).to_vec();
        prefixed.extend_from_slice(b"cookie-val");
        assert_eq!(strip_chromium_v24_domain_hash(host, &prefixed), b"cookie-val");
        assert_eq!(strip_chromium_v24_domain_hash("other.test", &prefixed), prefixed.as_slice());

        // 4. Legacy connection catalog import leaves source intact & skips if populated
        let ud = sb.path().join("userdata");
        fs::create_dir_all(&ud)?;
        let cat_json = r#"{"version":1,"hosts":[]}"#;
        let enc_cat = BASE64.encode(encrypt_v10(&key, &nonce, cat_json.as_bytes())?);
        let cat_path = ud.join("connection-catalog.json");
        fs::write(&cat_path, json!({ "version": 1, "encryptedCatalog": enc_cat }).to_string())?;
        let keyring = DesktopKeyringStore::with_backend(
            Some("test"),
            OsCredentialPlatform::WindowsCredentialManager,
            Arc::new(InMemoryKeyringBackend::default()),
        );
        assert!(import_legacy_connection_catalog(sb.path(), &keyring)?);
        assert_eq!(keyring.get_connection_catalog()?.as_deref(), Some(cat_json));
        assert!(cat_path.is_file());
        assert!(!import_legacy_connection_catalog(sb.path(), &keyring)?);

        // 5. Partition cookie read (v24 domain hash + plain fallback + path traversal rejection)
        let net_dir = du.join("Partitions").join("coop-chat-browser").join("Network");
        fs::create_dir_all(&net_dir)?;
        let conn = Connection::open(net_dir.join("Cookies"))?;
        conn.execute_batch(
            "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);
             INSERT INTO meta VALUES ('version', '24');
             CREATE TABLE cookies (host_key TEXT, name TEXT, value TEXT, encrypted_value BLOB, path TEXT, expires_utc INTEGER, is_secure INTEGER, is_httponly INTEGER, samesite INTEGER);",
        )?;
        let enc_cookie = encrypt_v10(&key, &nonce, &prefixed)?;
        conn.execute(
            "INSERT INTO cookies VALUES (?1,'sid','',?2,'/',100,1,1,1)",
            rusqlite::params![host, enc_cookie],
        )?;
        conn.execute(
            "INSERT INTO cookies VALUES ('.plain.test','theme','dark',X'','/',0,0,0,0)",
            [],
        )?;
        drop(conn);
        let cookies = read_legacy_partition_cookies(sb.path(), "coop-chat-browser")?;
        assert_eq!(cookies.len(), 2);
        assert_eq!(cookies[0].value, "cookie-val");
        assert!(format!("{:?}", cookies[0]).contains("<redacted>"));
        assert!(!format!("{:?}", cookies[0]).contains("cookie-val"));
        assert_eq!(cookies[1].value, "dark");
        assert!(matches!(read_legacy_partition_cookies(sb.path(), "../evil"), Err(OsCryptError::InvalidPartition(_))));
        Ok(())
    }
}
