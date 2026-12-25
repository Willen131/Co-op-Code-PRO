use super::*;
use rusqlite::Connection;

#[test]
fn history_beats_settings_unless_home_is_pinned() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../.tmp")
        .join(format!("legacy_home-{}", std::process::id()));
    let pro = root.join(".coop-code");
    let first = root.join("CoopCodeOffline");
    let legacy = root.join("Co-op Code");
    let mut env = HomeEnvSnapshot {
        is_windows: true,
        user_profile: Some(root.clone()),
        local_app_data: Some(root.clone()),
        ..Default::default()
    };
    let resolve = |env: &HomeEnvSnapshot| resolve_default_home_dir_from(env).path;
    for home in [&pro, &first, &legacy] {
        fs::create_dir_all(home.join("userdata"))?;
    }
    fs::write(first.join("userdata/settings.json"), "{}")?;
    assert_eq!(resolve(&env), first);
    fs::write(pro.join("userdata/settings.json"), "{}")?;
    assert_eq!(resolve(&env), pro);
    let db = Connection::open(legacy.join("userdata/state.sqlite"))?;
    db.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
         CREATE TABLE projection_threads(thread_id TEXT);
         INSERT INTO projection_threads VALUES ('t')",
    )?;
    assert_eq!(resolve(&env), legacy);
    fs::write(pro.join(HOME_POINTER_FILE), r#"{"homeDir":"pinned"}"#)?;
    assert_eq!(resolve(&env), PathBuf::from("pinned"));
    fs::write(pro.join(HOME_POINTER_FILE), r#"{"mode":"isolated"}"#)?;
    assert_eq!(resolve(&env), pro);
    env.coop_code_home = Some(first.clone());
    assert_eq!(resolve(&env), first);
    drop(db);
    fs::remove_dir_all(root)?;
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
    use serde_json::{Value, json};
    use std::process::{Command, id};
    use std::sync::Arc;

    const ORIGINAL: &str = r#"{"version":1,"hosts":[{"id":"synthetic-legacy"}]}"#;
    const UPDATED: &str = r#"{"version":1,"hosts":[{"id":"synthetic-updated"}]}"#;
    const CHILD: &str = "COOP_TEST_NATIVE_CATALOG_CHILD";
    type TestResult = Result<(), Box<dyn std::error::Error>>;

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
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.tmp/rc-cred");
        let home = root.join(&app);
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

        fs::create_dir_all(root)?;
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
