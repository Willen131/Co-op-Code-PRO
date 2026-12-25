//! @layer L4
//! @purpose Native OS credential store (Win Credential Manager / macOS Keychain / Linux Secret Service) with desktop app-id mapping
//! @invariants Zero plaintext fallback on unknown Linux desktops; validated account keys; zero unwrap/expect
//! @public-surface KEYRING_SERVICE_NAME, CONNECTION_CATALOG_ACCOUNT, LinuxSecretBackend, OsCredentialPlatform, KeyringError, KeyringBackend, OsKeyringBackend, InMemoryKeyringBackend, DesktopKeyringStore, resolve_linux_secret_backend, service_name_for_app_id

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;

use coop_primitives::SecretBytes;
use parking_lot::Mutex;
use rand::RngCore as _;

pub const KEYRING_SERVICE_NAME: &str = "coop-code";
pub const CONNECTION_CATALOG_ACCOUNT: &str = "connection-catalog";
pub const MAX_ACCOUNT_NAME_LEN: usize = 128;

const LIBSECRET_DESKTOPS: &[&str] = &[
    "Deepin",
    "GNOME",
    "Pantheon",
    "UKUI",
    "Unity",
    "X-Cinnamon",
    "XFCE",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxSecretBackend {
    KWallet,
    GnomeLibsecret,
}

impl LinuxSecretBackend {
    pub const fn as_flag(self) -> &'static str {
        match self {
            Self::KWallet => "kwallet",
            Self::GnomeLibsecret => "gnome-libsecret",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OsCredentialPlatform {
    WindowsCredentialManager,
    MacOsKeychain,
    LinuxSecretService(LinuxSecretBackend),
}

impl OsCredentialPlatform {
    pub const fn label(self) -> &'static str {
        match self {
            Self::WindowsCredentialManager => "win32-credential-manager",
            Self::MacOsKeychain => "macos-keychain",
            Self::LinuxSecretService(LinuxSecretBackend::KWallet) => "linux-kwallet",
            Self::LinuxSecretService(LinuxSecretBackend::GnomeLibsecret) => "linux-gnome-libsecret",
        }
    }
}

/// Maps `XDG_CURRENT_DESKTOP` (case-sensitive colon list) to Linux secret storage backend.
/// Unknown or LXQt desktops force `GnomeLibsecret` to prevent plaintext fallback.
pub fn resolve_linux_secret_backend(xdg_current_desktop: Option<&str>) -> LinuxSecretBackend {
    let Some(raw) = xdg_current_desktop else {
        return LinuxSecretBackend::GnomeLibsecret;
    };
    let tokens: Vec<&str> = raw
        .split(':')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if tokens.contains(&"KDE") {
        return LinuxSecretBackend::KWallet;
    }
    if tokens.iter().any(|t| LIBSECRET_DESKTOPS.contains(t)) {
        return LinuxSecretBackend::GnomeLibsecret;
    }
    LinuxSecretBackend::GnomeLibsecret
}

pub fn detect_platform_backend(xdg_current_desktop: Option<&str>) -> OsCredentialPlatform {
    #[cfg(target_os = "windows")]
    {
        let _ = xdg_current_desktop;
        OsCredentialPlatform::WindowsCredentialManager
    }
    #[cfg(target_os = "macos")]
    {
        let _ = xdg_current_desktop;
        OsCredentialPlatform::MacOsKeychain
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        OsCredentialPlatform::LinuxSecretService(resolve_linux_secret_backend(xdg_current_desktop))
    }
}

pub fn service_name_for_app_id(app_id: Option<&str>) -> String {
    let Some(raw) = app_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return KEYRING_SERVICE_NAME.to_owned();
    };
    let sanitized: String = raw
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
                ch.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = sanitized.trim_matches('-');
    if trimmed.is_empty() || trimmed == KEYRING_SERVICE_NAME {
        KEYRING_SERVICE_NAME.to_owned()
    } else if trimmed.starts_with(KEYRING_SERVICE_NAME) {
        trimmed.to_owned()
    } else {
        format!("{KEYRING_SERVICE_NAME}.{trimmed}")
    }
}

#[derive(Debug, thiserror::Error)]
pub enum KeyringError {
    #[error("invalid keyring account `{account}`: {reason}")]
    InvalidAccount { account: String, reason: String },
    #[error("keyring backend failure during {operation}: {reason}")]
    Backend { operation: &'static str, reason: String },
    #[error("keyring secret is not valid UTF-8 for account `{account}`")]
    InvalidUtf8 { account: String },
}

pub fn validate_account_name(account: &str) -> Result<(), KeyringError> {
    if account.is_empty() || account.len() > MAX_ACCOUNT_NAME_LEN {
        return Err(KeyringError::InvalidAccount {
            account: account.to_owned(),
            reason: format!("length must be 1..={MAX_ACCOUNT_NAME_LEN}"),
        });
    }
    if account == "." || account == ".." {
        return Err(KeyringError::InvalidAccount {
            account: account.to_owned(),
            reason: String::from("dot segments are disallowed"),
        });
    }
    if !account
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':'))
    {
        return Err(KeyringError::InvalidAccount {
            account: account.to_owned(),
            reason: String::from("contains disallowed characters"),
        });
    }
    Ok(())
}

pub trait KeyringBackend: Send + Sync {
    fn get_secret(&self, service: &str, account: &str) -> Result<Option<SecretBytes>, KeyringError>;
    fn set_secret(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), KeyringError>;
    fn delete_secret(&self, service: &str, account: &str) -> Result<bool, KeyringError>;
}

/// Production backend delegating to the `keyring` crate (Win32 Credential Manager,
/// macOS Keychain, Linux Secret Service / KWallet).
#[derive(Debug, Default, Clone, Copy)]
pub struct OsKeyringBackend;

impl KeyringBackend for OsKeyringBackend {
    fn get_secret(&self, service: &str, account: &str) -> Result<Option<SecretBytes>, KeyringError> {
        let entry = keyring::Entry::new(service, account).map_err(|err| KeyringError::Backend {
            operation: "open",
            reason: err.to_string(),
        })?;
        match entry.get_secret() {
            Ok(bytes) => Ok(Some(SecretBytes::from(bytes))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(KeyringError::Backend {
                operation: "get_secret",
                reason: err.to_string(),
            }),
        }
    }

    fn set_secret(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), KeyringError> {
        let entry = keyring::Entry::new(service, account).map_err(|err| KeyringError::Backend {
            operation: "open",
            reason: err.to_string(),
        })?;
        entry.set_secret(secret).map_err(|err| KeyringError::Backend {
            operation: "set_secret",
            reason: err.to_string(),
        })
    }

    fn delete_secret(&self, service: &str, account: &str) -> Result<bool, KeyringError> {
        let entry = keyring::Entry::new(service, account).map_err(|err| KeyringError::Backend {
            operation: "open",
            reason: err.to_string(),
        })?;
        match entry.delete_credential() {
            Ok(()) => Ok(true),
            Err(keyring::Error::NoEntry) => Ok(false),
            Err(err) => Err(KeyringError::Backend {
                operation: "delete_credential",
                reason: err.to_string(),
            }),
        }
    }
}

/// Deterministic in-memory backend for unit tests and isolated sandboxes.
#[derive(Debug, Default)]
pub struct InMemoryKeyringBackend {
    entries: Mutex<BTreeMap<(String, String), Vec<u8>>>,
}

impl KeyringBackend for InMemoryKeyringBackend {
    fn get_secret(&self, service: &str, account: &str) -> Result<Option<SecretBytes>, KeyringError> {
        let guard = self.entries.lock();
        Ok(guard
            .get(&(service.to_owned(), account.to_owned()))
            .cloned()
            .map(SecretBytes::from))
    }

    fn set_secret(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), KeyringError> {
        self.entries
            .lock()
            .insert((service.to_owned(), account.to_owned()), secret.to_vec());
        Ok(())
    }

    fn delete_secret(&self, service: &str, account: &str) -> Result<bool, KeyringError> {
        Ok(self
            .entries
            .lock()
            .remove(&(service.to_owned(), account.to_owned()))
            .is_some())
    }
}

struct SessionCatalog(String);

impl Drop for SessionCatalog {
    fn drop(&mut self) {
        let mut bytes = std::mem::take(&mut self.0).into_bytes();
        crate::legacy_os_crypt::zeroize_bytes(&mut bytes);
    }
}

#[derive(Clone)]
pub struct DesktopKeyringStore {
    service_name: String,
    platform: OsCredentialPlatform,
    backend: Arc<dyn KeyringBackend>,
    pending_catalog: Arc<Mutex<Option<SessionCatalog>>>,
}

impl DesktopKeyringStore {
    pub fn open_native(app_id: Option<&str>) -> Self {
        let xdg = std::env::var("XDG_CURRENT_DESKTOP").ok();
        Self {
            service_name: service_name_for_app_id(app_id),
            platform: detect_platform_backend(xdg.as_deref()),
            backend: Arc::new(OsKeyringBackend),
            pending_catalog: Arc::default(),
        }
    }

    pub fn with_backend(
        app_id: Option<&str>,
        platform: OsCredentialPlatform,
        backend: Arc<dyn KeyringBackend>,
    ) -> Self {
        Self {
            service_name: service_name_for_app_id(app_id),
            platform,
            backend,
            pending_catalog: Arc::default(),
        }
    }

    pub fn service_name(&self) -> &str {
        &self.service_name
    }

    pub const fn platform(&self) -> OsCredentialPlatform {
        self.platform
    }

    pub fn get_bytes(&self, account: &str) -> Result<Option<SecretBytes>, KeyringError> {
        validate_account_name(account)?;
        self.backend.get_secret(&self.service_name, account)
    }

    pub fn set_bytes(&self, account: &str, value: &[u8]) -> Result<(), KeyringError> {
        validate_account_name(account)?;
        self.backend.set_secret(&self.service_name, account, value)
    }

    pub fn get_string(&self, account: &str) -> Result<Option<String>, KeyringError> {
        let Some(bytes) = self.get_bytes(account)? else {
            return Ok(None);
        };
        let text = std::str::from_utf8(bytes.expose_secret()).map_err(|_| KeyringError::InvalidUtf8 {
            account: account.to_owned(),
        })?;
        Ok(Some(text.to_owned()))
    }

    pub fn set_string(&self, account: &str, value: &str) -> Result<(), KeyringError> {
        self.set_bytes(account, value.as_bytes())
    }

    pub fn delete(&self, account: &str) -> Result<bool, KeyringError> {
        validate_account_name(account)?;
        if account == CONNECTION_CATALOG_ACCOUNT {
            let mut pending = self.pending_catalog.lock();
            let deleted = self.backend.delete_secret(&self.service_name, account)?;
            return Ok(pending.take().is_some() || deleted);
        }
        self.backend.delete_secret(&self.service_name, account)
    }

    pub fn get_connection_catalog(&self) -> Result<Option<String>, KeyringError> {
        let pending = self.pending_catalog.lock();
        if let Some(catalog) = pending.as_ref() {
            return Ok(Some(catalog.0.clone()));
        }
        self.get_string(CONNECTION_CATALOG_ACCOUNT)
    }

    pub fn set_connection_catalog(&self, catalog_json: &str) -> Result<(), KeyringError> {
        // A backend can acknowledge a write that a fresh entry cannot read back.
        let mut pending = self.pending_catalog.lock();
        let result = self.persist_catalog(catalog_json);
        *pending = result.is_err().then(|| SessionCatalog(catalog_json.to_owned()));
        result
    }

    fn persist_catalog(&self, catalog_json: &str) -> Result<(), KeyringError> {
        self.set_string(CONNECTION_CATALOG_ACCOUNT, catalog_json)?;
        let stored = self.get_bytes(CONNECTION_CATALOG_ACCOUNT)?;
        if stored.is_some_and(|bytes| bytes.expose_secret() == catalog_json.as_bytes()) {
            return Ok(());
        }
        Err(KeyringError::Backend {
            operation: "verify catalog",
            reason: "catalog was not persisted".into(),
        })
    }

    pub fn get_or_create_random_hex(
        &self,
        account: &str,
        num_bytes: usize,
    ) -> Result<String, KeyringError> {
        validate_account_name(account)?;
        if let Some(existing) = self.get_string(account)?
            && !existing.is_empty()
        {
            return Ok(existing);
        }
        let mut raw = vec![0u8; num_bytes.max(16)];
        rand::thread_rng().fill_bytes(&mut raw);
        let mut hex = String::with_capacity(raw.len() * 2);
        for byte in raw {
            let _ = write!(&mut hex, "{byte:02x}");
        }
        self.set_string(account, &hex)?;
        Ok(hex)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_desktop_mapping_forces_libsecret_over_plaintext() {
        assert_eq!(resolve_linux_secret_backend(Some("KDE")), LinuxSecretBackend::KWallet);
        assert_eq!(
            resolve_linux_secret_backend(Some("ubuntu:GNOME")),
            LinuxSecretBackend::GnomeLibsecret
        );
        assert_eq!(
            resolve_linux_secret_backend(Some("LXQt")),
            LinuxSecretBackend::GnomeLibsecret
        );
        assert_eq!(
            resolve_linux_secret_backend(Some("hyprland")),
            LinuxSecretBackend::GnomeLibsecret
        );
        assert_eq!(resolve_linux_secret_backend(None), LinuxSecretBackend::GnomeLibsecret);
    }

    #[test]
    fn app_id_maps_cleanly_to_service_name() {
        assert_eq!(service_name_for_app_id(None), KEYRING_SERVICE_NAME);
        assert_eq!(service_name_for_app_id(Some("coop-code")), "coop-code");
        assert_eq!(service_name_for_app_id(Some("com.coop.Dev")), "coop-code.com.coop.dev");
        assert_eq!(service_name_for_app_id(Some("coop-code-canary")), "coop-code-canary");
    }

    #[test]
    fn store_roundtrip_and_account_validation() -> Result<(), KeyringError> {
        let backend = Arc::new(InMemoryKeyringBackend::default());
        let store = DesktopKeyringStore::with_backend(
            Some("dev"),
            OsCredentialPlatform::WindowsCredentialManager,
            backend,
        );
        assert_eq!(store.service_name(), "coop-code.dev");
        assert!(store.get_connection_catalog()?.is_none());
        store.set_connection_catalog(r#"{"hosts":[]}"#)?;
        assert_eq!(store.get_connection_catalog()?.as_deref(), Some(r#"{"hosts":[]}"#));
        let token_a = store.get_or_create_random_hex("host-token", 32)?;
        let token_b = store.get_or_create_random_hex("host-token", 32)?;
        assert_eq!(token_a.len(), 64);
        assert_eq!(token_a, token_b);
        assert!(store.delete("host-token")?);
        assert!(!store.delete("host-token")?);
        assert!(store.set_string("../escape", "bad").is_err());
        Ok(())
    }
}
