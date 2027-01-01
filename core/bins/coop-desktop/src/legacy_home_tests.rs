use std::io;
use std::sync::atomic::{AtomicU64, Ordering};

use super::*;
use crate::boot_paths::ResolvedBundlePaths;
use coop_sqlite::read_home_pointer;
use rusqlite::Connection;
use serde_json::json;

type TestResult = Result<(), Box<dyn std::error::Error>>;

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> io::Result<Self> {
        #[cfg(windows)]
        let base = std::env::temp_dir();
        #[cfg(not(windows))]
        let base = {
            let raw = std::env::temp_dir();
            match fs::canonicalize(&raw) {
                Ok(canonical) => canonical,
                Err(_) => raw,
            }
        };
        let seq = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let nonce = rand::random::<u64>();
        let path = base.join(format!(
            "{prefix}-{}-{seq}-{nonce:016x}",
            std::process::id()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn windows_env(profile: &Path, local: &Path) -> HomeEnvSnapshot {
    HomeEnvSnapshot {
        is_windows: true,
        user_profile: Some(profile.to_path_buf()),
        local_app_data: Some(local.to_path_buf()),
        ..Default::default()
    }
}

fn seed_threads(home: &Path, count: usize) -> TestResult {
    let userdata = home.join("userdata");
    fs::create_dir_all(&userdata)?;
    let db = Connection::open(userdata.join("state.sqlite"))?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS projection_threads(thread_id TEXT PRIMARY KEY);")?;
    for idx in 0..count {
        db.execute(
            "INSERT OR REPLACE INTO projection_threads(thread_id) VALUES (?1)",
            [format!("thread-{idx}")],
        )?;
    }
    Ok(())
}

#[test]
fn history_beats_settings_unless_home_is_pinned() -> TestResult {
    let temp = TempDir::new("coop-legacy-rank")?;
    let profile = temp.path().join("profile");
    let local = temp.path().join("local");
    let pro = profile.join(".coop-code");
    let first = local.join("CoopCodeOffline");
    let legacy = local.join("Co-op Code");
    let pinned = temp.path().join("pinned-home");
    let mut env = windows_env(&profile, &local);
    let resolve = |snapshot: &HomeEnvSnapshot| resolve_default_home_dir_from(snapshot).path;

    for home in [&pro, &first, &legacy] {
        fs::create_dir_all(home.join("userdata"))?;
    }
    fs::create_dir_all(&pinned)?;

    fs::write(first.join("userdata/settings.json"), "{}")?;
    assert_eq!(resolve(&env), pro);
    fs::write(pro.join("userdata/settings.json"), "{}")?;
    assert_eq!(resolve(&env), pro);

    let db = Connection::open(legacy.join("userdata/state.sqlite"))?;
    db.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
         CREATE TABLE projection_threads(thread_id TEXT);
         INSERT INTO projection_threads VALUES ('t')",
    )?;
    assert_eq!(resolve(&env), legacy);

    fs::write(
        pro.join(HOME_POINTER_FILE),
        json!({ "homeDir": pinned }).to_string(),
    )?;
    assert_eq!(resolve(&env), pinned);
    fs::write(pro.join(HOME_POINTER_FILE), r#"{"mode":"isolated"}"#)?;
    assert_eq!(resolve(&env), pro);

    env.coop_code_home = Some(first.clone());
    assert_eq!(resolve(&env), first);
    drop(db);
    Ok(())
}

#[test]
fn prepare_startup_home_adopts_legacy_in_place_and_hits_pointer() -> TestResult {
    let temp = TempDir::new("coop-legacy-adopt")?;
    let profile = temp.path().join("profile");
    let local = temp.path().join("local");
    let pro = profile.join(".coop-code");
    let legacy = local.join("Co-op Code");
    let rival = local.join("CoopCodeOffline");
    let env = windows_env(&profile, &local);

    seed_threads(&legacy, 1)?;
    fs::write(legacy.join("userdata/settings.json"), r#"{"theme":"dark"}"#)?;

    assert_eq!(
        resolve_default_home_dir_from(&env),
        HomeResolution {
            path: legacy.clone(),
            source: HomeSource::LegacyAdopted
        }
    );
    assert!(!pro.join(HOME_POINTER_FILE).try_exists()?);

    let adopted = prepare_startup_home(&env);
    assert_eq!(adopted, legacy);
    assert!(pro.join(HOME_POINTER_FILE).is_file());
    assert_eq!(
        read_home_pointer(&pro),
        Some(HomeResolution {
            path: legacy.clone(),
            source: HomeSource::HomePointer
        })
    );
    assert!(!pro.join("userdata").try_exists()?);
    assert_eq!(
        fs::read_to_string(legacy.join("userdata/settings.json"))?,
        r#"{"theme":"dark"}"#
    );

    seed_threads(&rival, 5)?;
    assert_eq!(
        resolve_default_home_dir_from(&env),
        HomeResolution {
            path: legacy.clone(),
            source: HomeSource::HomePointer
        }
    );
    assert_eq!(prepare_startup_home(&env), legacy);
    assert_eq!(
        read_home_pointer(&pro),
        Some(HomeResolution {
            path: legacy,
            source: HomeSource::HomePointer
        })
    );
    Ok(())
}

#[test]
fn prepare_startup_home_hits_existing_and_isolated_pointers() -> TestResult {
    let temp = TempDir::new("coop-legacy-pointer")?;
    let profile = temp.path().join("profile");
    let local = temp.path().join("local");
    let pro = profile.join(".coop-code");
    let legacy = local.join("Co-op Code");
    let pinned = temp.path().join("custom-pinned");
    let mut env = windows_env(&profile, &local);

    fs::create_dir_all(&pro)?;
    fs::create_dir_all(&pinned)?;
    seed_threads(&legacy, 3)?;

    fs::write(
        pro.join(HOME_POINTER_FILE),
        json!({ "homeDir": pinned }).to_string(),
    )?;
    assert_eq!(
        resolve_default_home_dir_from(&env),
        HomeResolution {
            path: pinned.clone(),
            source: HomeSource::HomePointer
        }
    );
    assert_eq!(prepare_startup_home(&env), pinned);

    fs::write(pro.join(HOME_POINTER_FILE), r#"{"mode":"isolated"}"#)?;
    assert_eq!(
        resolve_default_home_dir_from(&env),
        HomeResolution {
            path: pro.clone(),
            source: HomeSource::HomePointer
        }
    );
    assert_eq!(prepare_startup_home(&env), pro);

    let override_dir = temp.path().join("env-override");
    env.coop_code_home = Some(override_dir.clone());
    assert_eq!(prepare_startup_home(&env), override_dir);
    assert_eq!(
        read_home_pointer(&pro),
        Some(HomeResolution {
            path: pro,
            source: HomeSource::HomePointer
        })
    );
    Ok(())
}

#[test]
fn resolved_bundle_paths_uses_shared_webview_by_default_and_isolates_explicit_cli() -> TestResult {
    let temp = TempDir::new("coop-bundle-paths")?;
    let exe_dir = temp.path().join("install/debug/bin");
    let profile = temp.path().join("profile");
    let local = temp.path().join("local");
    let legacy = local.join("CoopCodeOffline");
    fs::create_dir_all(&exe_dir)?;
    seed_threads(&legacy, 2)?;
    let env = windows_env(&profile, &local);

    let adopted_home = prepare_startup_home(&env);
    assert_eq!(adopted_home, legacy);
    let default_paths =
        ResolvedBundlePaths::resolve_from(&exe_dir, adopted_home.clone(), false, None, None, &env);
    assert_eq!(default_paths.exe_dir, exe_dir);
    assert_eq!(default_paths.home_dir, adopted_home);
    assert!(!default_paths.explicit_home);
    assert_eq!(
        default_paths.webview_profile_dir,
        local.join("Co-op Code").join("EBWebView")
    );

    let pinned = prepare_startup_home(&env);
    let next = ResolvedBundlePaths::resolve_from(&exe_dir, pinned, false, None, None, &env);
    assert_eq!(next.home_dir, legacy);
    assert!(!next.explicit_home);
    assert_eq!(next.webview_profile_dir, default_paths.webview_profile_dir);

    let clean_profile = temp.path().join("clean-profile");
    let clean_local = temp.path().join("clean-local");
    fs::create_dir_all(&clean_profile)?;
    fs::create_dir_all(&clean_local)?;
    let clean_env = windows_env(&clean_profile, &clean_local);
    let pro_home = prepare_startup_home(&clean_env);
    assert_eq!(pro_home, clean_profile.join(".coop-code"));
    let pro_paths = ResolvedBundlePaths::resolve_from(
        &exe_dir,
        pro_home.clone(),
        false,
        None,
        None,
        &clean_env,
    );
    assert_eq!(pro_paths.home_dir, pro_home);
    assert!(!pro_paths.explicit_home);
    assert_eq!(
        pro_paths.webview_profile_dir,
        clean_local.join("Co-op Code").join("EBWebView")
    );

    let cli_home = temp.path().join("cli-sandbox");
    let server_bin = temp.path().join("custom-server.exe");
    let assets_dir = temp.path().join("custom-web");
    let cli_paths = ResolvedBundlePaths::resolve_from(
        &exe_dir,
        cli_home.clone(),
        true,
        Some(server_bin.clone()),
        Some(assets_dir.clone()),
        &env,
    );
    assert_eq!(cli_paths.home_dir, cli_home);
    assert!(cli_paths.explicit_home);
    assert_eq!(cli_paths.webview_profile_dir, cli_home.join("EBWebView"));
    assert_eq!(cli_paths.server_bin, Some(server_bin));
    assert_eq!(cli_paths.assets_dir, Some(assets_dir));

    let env_home = temp.path().join("env-sandbox");
    let mut env_override = env;
    env_override.coop_code_home = Some(env_home.clone());
    let selected = prepare_startup_home(&env_override);
    assert_eq!(selected, env_home);
    let env_paths =
        ResolvedBundlePaths::resolve_from(&exe_dir, selected, false, None, None, &env_override);
    assert_eq!(env_paths.home_dir, env_home);
    assert!(!env_paths.explicit_home);
    assert_eq!(env_paths.webview_profile_dir, env_home.join("EBWebView"));
    Ok(())
}

#[test]
fn load_desktop_window_bounds_reads_valid_config_and_rejects_invalid() -> TestResult {
    let temp = TempDir::new("coop-window-bounds")?;
    let home = temp.path();
    assert_eq!(load_desktop_window_bounds(home), None);

    let userdata = home.join("userdata");
    fs::create_dir_all(&userdata)?;
    let settings = userdata.join(DESKTOP_SETTINGS_FILE);

    fs::write(
        &settings,
        json!({
            "mainWindowBounds": {
                "x": 160,
                "y": 90,
                "width": 1440,
                "height": 900,
                "isMaximized": true
            }
        })
        .to_string(),
    )?;
    assert_eq!(
        load_desktop_window_bounds(home),
        Some(WindowBounds {
            x: 160,
            y: 90,
            width: 1440,
            height: 900,
            is_maximized: true
        })
    );

    fs::write(
        &settings,
        json!({ "mainWindowBounds": { "x": 40, "y": 50, "width": 1280, "height": 800 } })
            .to_string(),
    )?;
    assert_eq!(
        load_desktop_window_bounds(home),
        Some(WindowBounds {
            x: 40,
            y: 50,
            width: 1280,
            height: 800,
            is_maximized: false
        })
    );

    fs::write(
        &settings,
        json!({ "mainWindowBounds": { "x": -32000, "y": -32000, "width": 1440, "height": 900 } })
            .to_string(),
    )?;
    assert_eq!(load_desktop_window_bounds(home), None);

    fs::write(
        &settings,
        json!({ "mainWindowBounds": { "x": 100, "y": 100, "width": 120, "height": 100 } })
            .to_string(),
    )?;
    assert_eq!(load_desktop_window_bounds(home), None);

    fs::write(&settings, "{not-json")?;
    assert_eq!(load_desktop_window_bounds(home), None);
    Ok(())
}

#[cfg(windows)]
mod native_catalog {
    use super::*;
    use crate::host_port::{HostPortContext, LiveDesktopHostPort};
    use crate::ipc_router::DesktopHostPort;
    use crate::keyring_store::{CONNECTION_CATALOG_ACCOUNT, DesktopKeyringStore};
    use crate::legacy_os_crypt::{dpapi_protect, encrypt_v10, import_legacy_connection_catalog};
    use crate::native_host::DesktopWindowActions;
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use coop_contracts::generated::ipc_channels::{
        GET_CONNECTION_CATALOG_CHANNEL, SET_CONNECTION_CATALOG_CHANNEL,
    };
    use serde_json::Value;
    use std::process::{Command, id};
    use std::sync::Arc;

    const ORIGINAL: &str = r#"{"version":1,"hosts":[{"id":"synthetic-legacy"}]}"#;
    const UPDATED: &str = r#"{"version":1,"hosts":[{"id":"synthetic-updated"}]}"#;
    const CHILD: &str = "COOP_TEST_NATIVE_CATALOG_CHILD";

    struct Sandbox {
        home: PathBuf,
        store: DesktopKeyringStore,
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = self.store.delete(CONNECTION_CATALOG_ACCOUNT);
            let _ = fs::remove_dir_all(&self.home);
        }
    }

    fn host(home: &Path, keyring: DesktopKeyringStore) -> LiveDesktopHostPort {
        LiveDesktopHostPort::default().with_context(HostPortContext {
            home_dir: home.to_owned(),
            keyring,
            runtime_state: Default::default(),
            active_hwnd: Default::default(),
            outbound_tx: tokio::sync::mpsc::channel(64).0,
            window_actions: Arc::new(DesktopWindowActions::default()),
        })
    }

    #[test]
    #[ignore = "uses Windows DPAPI and a temporary Windows Credential Manager entry"]
    fn migrate_and_reopen_catalog() -> TestResult {
        let child = std::env::var(CHILD).ok();
        let (phase, run) = match child.as_deref() {
            Some(value) => {
                let (phase, run) = value.split_once(':').ok_or("invalid child phase")?;
                (phase, run.parse::<u128>()?)
            }
            None => ("parent", rand::random::<u128>()),
        };
        let app = format!("coop-code.rc-cred-{run:032x}");
        let home = std::env::temp_dir().join(&app);
        let store = DesktopKeyringStore::open_native(Some(&app));
        assert_eq!(store.service_name(), app);
        eprintln!("phase={phase} pid={} service={app}", id());
        match phase {
            "import" => {
                assert!(import_legacy_connection_catalog(&home, &store)?);
                return Ok(());
            }
            "update" => {
                let port = host(&home, store);
                assert!(
                    port.invoke_host(GET_CONNECTION_CATALOG_CHANNEL, &Value::Null)? == ORIGINAL
                );
                eprintln!("{GET_CONNECTION_CATALOG_CHANNEL} migrated=ok");
                assert_eq!(
                    port.invoke_host(SET_CONNECTION_CATALOG_CHANNEL, &json!(UPDATED))?,
                    Value::Bool(true)
                );
                eprintln!("{SET_CONNECTION_CATALOG_CHANNEL} updated=ok");
                return Ok(());
            }
            "parent" if child.is_none() => {}
            _ => return Err("invalid child phase".into()),
        }

        assert!(store.get_connection_catalog()?.is_none());
        fs::create_dir(&home)?;
        let sandbox = Sandbox {
            home: home.clone(),
            store,
        };
        let state = home.join("desktop-userdata/Local State");
        let catalog = home.join("userdata/connection-catalog.json");
        fs::create_dir(home.join("desktop-userdata"))?;
        fs::create_dir(home.join("userdata"))?;
        let key = rand::random::<[u8; 32]>();
        let mut wrapped = b"DPAPI".to_vec();
        wrapped.extend(dpapi_protect(&key)?);
        let encrypted = encrypt_v10(&key, &rand::random(), ORIGINAL.as_bytes())?;
        let local = json!({"os_crypt":{"encrypted_key": STANDARD.encode(wrapped)}}).to_string();
        let legacy =
            json!({"version":1,"encryptedCatalog": STANDARD.encode(encrypted)}).to_string();
        fs::write(&state, &local)?;
        fs::write(&catalog, &legacy)?;

        for phase in ["import", "update"] {
            let status = Command::new(std::env::current_exe()?)
                .args(["--ignored", "--exact", "--nocapture"])
                .arg(std::thread::current().name().ok_or("unnamed test")?)
                .env(CHILD, format!("{phase}:{run}"))
                .status()?;
            assert!(status.success(), "{phase} failed: {status}");
        }
        let reopened = DesktopKeyringStore::open_native(Some(&app));
        assert!(!import_legacy_connection_catalog(&home, &reopened)?);
        let port = host(&home, reopened);
        assert!(port.invoke_host(GET_CONNECTION_CATALOG_CHANNEL, &Value::Null)? == UPDATED);
        assert!(fs::read_to_string(state)? == local);
        assert!(fs::read_to_string(catalog)? == legacy);
        eprintln!(
            "{GET_CONNECTION_CATALOG_CHANNEL} updated=ok reimport=skipped originals=unchanged"
        );
        drop(sandbox);
        assert!(!home.try_exists()?);
        let fresh = DesktopKeyringStore::open_native(Some(&app));
        assert!(fresh.get_connection_catalog()?.is_none());
        eprintln!("credential=absent fixture=removed");
        Ok(())
    }
}
