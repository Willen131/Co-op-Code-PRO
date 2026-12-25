//! @layer L4
//! @purpose Exercise desktop storage IPC with isolated files and simulated credential failures.
//! @invariants Never accesses a system credential store or a user profile.
//! @public-surface None

use super::*;
use crate::keyring_store::{
    CONNECTION_CATALOG_ACCOUNT, InMemoryKeyringBackend, KeyringBackend, KeyringError,
    OsCredentialPlatform,
};
use coop_primitives::SecretBytes;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn startup_targets_wait_for_their_own_renderer_subscription() -> TestResult {
    let host = LiveDesktopHostPort::default();
    let (tx, mut rx) = mpsc::channel(64);
    *host.outbound_tx.lock() = Some(tx);
    host.queue_startup_target("coop-code://thread/42")?;
    host.queue_startup_target("relative folder")?;
    host.invoke_host(WEB_LINK_READY_CHANNEL, &json!(false))?;
    assert!(rx.try_recv().is_err());
    host.invoke_host(DESKTOP_APP_ACTIVATION_READY_CHANNEL, &json!(true))?;
    let request = rx.try_recv()?;
    assert_eq!(request.channel, DESKTOP_APP_ACTIVATION_REQUEST_CHANNEL);
    assert_eq!(request.payload["workspaceRoot"], json!(std::path::absolute("relative folder")?));
    host.invoke_host(WEB_LINK_READY_CHANNEL, &json!(true))?;
    host.invoke_host(WEB_LINK_READY_CHANNEL, &json!(true))?;
    assert_eq!(rx.try_recv()?.payload, "coop-code://thread/42");
    assert!(rx.try_recv().is_err());
    Ok(())
}

#[test]
fn backend_path_requires_a_running_bootstrap_and_preserves_native_paths() -> TestResult {
    let host = LiveDesktopHostPort::default();
    let path = r"C:\workspace\coop-code\example";
    let convert = |id: &str| host.invoke_host(
        TO_LOCAL_BACKEND_PATH_CHANNEL,
        &json!({"backendId":id,"path":path}),
    );
    assert_eq!(convert("primary")?, Value::Null);
    host.runtime_state.write().bound_port = 12345;
    assert_eq!(convert("primary")?, path);
    assert_eq!(convert("wsl:missing")?, Value::Null);
    Ok(())
}

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> std::io::Result<Self> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.tmp");
        fs::create_dir_all(&root)?;
        let dir = root.join(format!("desktop-storage-{:032x}", rand::random::<u128>()));
        fs::create_dir(&dir)?;
        let sandbox = Self(dir);
        fs::create_dir(sandbox.0.join("userdata"))?;
        Ok(sandbox)
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
struct Backend {
    inner: InMemoryKeyringBackend,
    locked: AtomicBool,
    discard: AtomicBool,
}

impl Backend {
    fn check(&self) -> Result<(), KeyringError> {
        if self.locked.load(Ordering::Relaxed) {
            return Err(KeyringError::Backend {
                operation: "access",
                reason: "locked".into(),
            });
        }
        Ok(())
    }
}

impl KeyringBackend for Backend {
    fn get_secret(
        &self,
        service: &str,
        account: &str,
    ) -> Result<Option<SecretBytes>, KeyringError> {
        self.check()?;
        self.inner.get_secret(service, account)
    }

    fn set_secret(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), KeyringError> {
        self.check()?;
        if self.discard.load(Ordering::Relaxed) {
            return Ok(());
        }
        self.inner.set_secret(service, account, secret)
    }

    fn delete_secret(&self, service: &str, account: &str) -> Result<bool, KeyringError> {
        self.inner.delete_secret(service, account)
    }
}

fn host(home: &Sandbox, backend: &Arc<Backend>) -> LiveDesktopHostPort {
    LiveDesktopHostPort {
        home_dir: Some(home.0.clone()),
        keyring: Some(DesktopKeyringStore::with_backend(
            None,
            OsCredentialPlatform::WindowsCredentialManager,
            backend.clone(),
        )),
        ..LiveDesktopHostPort::default()
    }
}

#[test]
fn snapshot_shortcut_is_always_a_contract_object() -> TestResult {
    let home = Sandbox::new()?;
    let host = host(&home, &Arc::new(Backend::default()));
    let path = home.0.join("userdata/client-settings.json");
    for shortcut in [Value::Null, json!("shift+shift"), json!({"kind":"modifier-pair","modifier":"bad"})] {
        write_client_settings_atomic(&path, &json!({"snapShotShortcut":shortcut}))?;
        assert_eq!(host.build_snap_shot_state()["shortcut"], json!({"kind":"both-shift-keys"}));
    }
    for shortcut in [json!({"kind":"modifier-pair","modifier":"control"}),
        json!({"key":"k","metaKey":false,"ctrlKey":true,"altKey":false,"shiftKey":true,"modKey":false})] {
        write_client_settings_atomic(&path, &json!({"settings":{"snapShotShortcut":shortcut}}))?;
        assert_eq!(host.build_snap_shot_state()["shortcut"], shortcut);
    }
    Ok(())
}

#[test]
fn catalog_never_exposes_files_or_overwrites_legacy_ciphertext() -> TestResult {
    let home = Sandbox::new()?;
    let backend = Arc::new(Backend::default());
    let path = home.0.join("userdata/connection-catalog.json");
    for raw in [
        r#"{"version":1,"encryptedCatalog":"YmxvYg=="}"#,
        r#"{"credentials":["unprotected"]}"#,
        "corrupt",
    ] {
        let port = host(&home, &backend);
        fs::write(&path, raw)?;
        assert_eq!(port.read_connection_catalog(), Value::Null);
        backend.locked.store(true, Ordering::Relaxed);
        assert_eq!(port.read_connection_catalog(), Value::Null);
        assert_eq!(port.write_connection_catalog(&json!("session")), false);
        assert_eq!(fs::read(&path)?, raw.as_bytes());
        backend.locked.store(false, Ordering::Relaxed);
        assert_eq!(host(&home, &backend).read_connection_catalog(), Value::Null);
    }
    Ok(())
}

#[test]
fn catalog_rejected_write_is_session_only_until_recovery() -> TestResult {
    let home = Sandbox::new()?;
    let backend = Arc::new(Backend::default());
    let port = host(&home, &backend);
    assert_eq!(port.write_connection_catalog(&json!("old")), true);
    backend.locked.store(true, Ordering::Relaxed);
    assert_eq!(port.write_connection_catalog(&json!("new")), false);
    assert!(!home.0.join("userdata/connection-catalog.json").exists());
    assert_eq!(port.read_connection_catalog(), "new");
    backend.locked.store(false, Ordering::Relaxed);
    assert_eq!(port.read_connection_catalog(), "new");
    assert_eq!(host(&home, &backend).read_connection_catalog(), "old");
    assert_eq!(port.write_connection_catalog(&json!("saved")), true);
    assert_eq!(port.read_connection_catalog(), "saved");
    assert_eq!(host(&home, &backend).read_connection_catalog(), "saved");
    Ok(())
}

#[test]
fn catalog_requires_readback_and_rejects_non_strings() -> TestResult {
    let home = Sandbox::new()?;
    let backend = Arc::new(Backend::default());
    let port = host(&home, &backend);
    backend.discard.store(true, Ordering::Relaxed);
    assert_eq!(port.write_connection_catalog(&json!("session")), false);
    assert_eq!(port.read_connection_catalog(), "session");
    backend.discard.store(false, Ordering::Relaxed);
    assert_eq!(port.write_connection_catalog(&Value::Null), false);
    assert_eq!(port.write_connection_catalog(&json!({})), false);
    assert_eq!(port.read_connection_catalog(), "session");
    assert_eq!(port.write_connection_catalog(&json!("persisted")), true);
    backend.discard.store(true, Ordering::Relaxed);
    let store = port.keyring.clone().ok_or("missing test store")?;
    assert!(store.set_connection_catalog("pending").is_err());
    assert_eq!(port.read_connection_catalog(), "pending");
    assert!(store.delete(CONNECTION_CATALOG_ACCOUNT)?);
    assert_eq!(port.read_connection_catalog(), Value::Null);
    Ok(())
}

#[test]
fn settings_select_legacy_wrapper_before_validating_the_shape() -> TestResult {
    let home = Sandbox::new()?;
    let path = home.0.join("userdata/client-settings.json");
    let settings = json!({"language":"zh-CN"});
    for (raw, expected) in [
        (json!({"version":1,"settings":settings}), settings.clone()),
        (settings.clone(), settings),
        (json!({"language":"en","settings":null}), Value::Null),
        (json!({"settings":[]}), Value::Null),
        (json!(42), Value::Null),
    ] {
        fs::write(&path, raw.to_string())?;
        assert_eq!(read_client_settings_file(&path), expected);
    }
    Ok(())
}
#[test]
fn host_appearance_tracks_both_channels() -> Result<(), crate::ipc_router::IpcError> {
    let host = LiveDesktopHostPort::default();
    host.invoke_host(SET_THEME_CHANNEL, &json!("dark"))?;
    assert!(host.dark_theme.load(Ordering::Acquire));
    #[cfg(windows)]
    assert!(host.tab_dark("system") && !host.tab_dark("light"));
    host.invoke_desktop_os(SET_WINDOW_CONTROLS_APPEARANCE_CHANNEL, &json!({"symbolColor":"#18181b"}))?;
    assert!(!host.dark_theme.load(Ordering::Acquire));
    #[cfg(windows)]
    assert!(!host.tab_dark("system") && host.tab_dark("dark"));
    Ok(())
}
