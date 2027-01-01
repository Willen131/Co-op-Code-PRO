//! Shared signed extension discovery and CDP transport
//! No windowing or download dependencies; shared by gateway and desktop

/// The browser receives only fixed operations, never a script supplied by a client.
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreviewPickElementInput {
    pub thread_id: String,
    pub tab_id: String,
}

pub mod cdp_transport;
pub mod picker;
pub mod policy;
pub mod verify;
pub use cdp_transport::{CefControl, CefIo};
use std::path::{Path, PathBuf};
use verify::{EMBEDDED_BROWSER_CEF_ID, ManifestVerifier};
/// Errors raised by the extension manager.
#[derive(Debug, thiserror::Error)]
pub enum ExtensionError {
    #[error("extension `{id}` manifest signature is invalid")]
    InvalidSignature { id: String },
    #[error("extension `{id}` archive digest does not match the manifest")]
    ChecksumMismatch { id: String },
    #[error("extension `{id}` archive size mismatch: expected {expected} bytes, got {actual}")]
    SizeMismatch {
        id: String,
        expected: u64,
        actual: u64,
    },
    #[error("extension `{id}` could not be downloaded: {reason}")]
    Download { id: String, reason: String },
    #[error("extension manifest is invalid: {reason}")]
    InvalidManifest { reason: String },
    #[error("extension `{id}` is not compatible with {reason}")]
    Incompatible { id: String, reason: String },
    #[error(
        "extension `{id}` downgrade rejected: installed `{installed}`, candidate `{candidate}`"
    )]
    DowngradeRejected {
        id: String,
        installed: String,
        candidate: String,
    },
    #[error("extension `{id}` archive extraction failed: {reason}")]
    ArchiveExtraction { id: String, reason: String },
    #[error("unsafe archive path rejected: {path} ({reason})")]
    UnsafePath { path: String, reason: String },
    #[error("extension `{id}` operation was cancelled")]
    Cancelled { id: String },
    #[error("extension manager I/O error at `{path}`: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("engine swap blocked by unsaved form state in tabs: {dirty_tab_ids:?}")]
    RequiresUserConfirmation { dirty_tab_ids: Vec<String> },
    #[error("extension sidecar error: {reason}")]
    Sidecar { reason: String },
    #[error("browser engine hot-swap failed: {reason}")]
    HotSwap { reason: String },
    #[error("extension `{id}` uninstall left residue on disk: {paths:?}")]
    UninstallResidue { id: String, paths: Vec<PathBuf> },
    #[error("invalid extension manager state: {reason}")]
    InvalidState { reason: String },
}

pub(crate) fn io_err(path: impl Into<PathBuf>, source: std::io::Error) -> ExtensionError {
    ExtensionError::Io {
        path: path.into(),
        source,
    }
}

pub fn installed_binary(extensions_dir: &Path) -> Option<PathBuf> {
    let verifier = ManifestVerifier::default_release().ok()?;
    installed_binary_with_verifier(extensions_dir, &verifier)
}

/// Discovers the highest valid semver installed CEF sidecar binary, verifying detached Ed25519
/// manifest signature and extracted `entry_binary` path/SHA-256 integrity before returning it.
pub fn installed_binary_with_verifier(
    extensions_dir: &Path,
    verifier: &ManifestVerifier,
) -> Option<PathBuf> {
    let versions_root = extensions_dir
        .join(EMBEDDED_BROWSER_CEF_ID)
        .join("versions");
    let entries = std::fs::read_dir(&versions_root).ok()?;
    entries
        .flatten()
        .filter_map(|entry| {
            if !entry.file_type().ok()?.is_dir() {
                return None;
            }
            let dir = entry.path();
            let manifest = std::fs::read(dir.join("manifest.json")).ok()?;
            let sig = std::fs::read(dir.join("manifest.json.sig")).ok()?;
            let verified = verifier.verify_and_parse_manifest(&manifest, &sig).ok()?;
            let m = verified.manifest();
            if m.id != EMBEDDED_BROWSER_CEF_ID || entry.file_name() != m.version.as_str() {
                return None;
            }
            let semver = verify::semver_sort_key(&m.version)?;
            let bin = verify::verify_entry_binary_integrity(&dir, m).ok()?;
            Some((semver, bin))
        })
        .max_by(|(a, _), (b, _)| a.cmp(b))
        .map(|(_, bin)| bin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use policy::{InstallPolicy, validate_installed_extension_manifest_with_verifier};
    use sha2::{Digest, Sha256};
    use verify::{HOST_EXT_PROTOCOL_VERSION, SignedExtensionManifest, hex_encode};

    fn make_temp_dir(tag: &str) -> Result<PathBuf, ExtensionError> {
        let unique = format!(
            "coop-preview-proto-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        );
        let dir = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&dir).map_err(|err| io_err(&dir, err))?;
        Ok(dir)
    }

    fn write_signed_version(
        ext_dir: &Path,
        key: &SigningKey,
        version: &str,
        bin_bytes: &[u8],
        include_entry_sha: bool,
    ) -> Result<PathBuf, ExtensionError> {
        let ver_dir = ext_dir.join(EMBEDDED_BROWSER_CEF_ID).join("versions").join(version);
        let bin_dir = ver_dir.join("bin");
        std::fs::create_dir_all(&bin_dir).map_err(|err| io_err(&bin_dir, err))?;
        let bin_path = bin_dir.join("sidecar.exe");
        std::fs::write(&bin_path, bin_bytes).map_err(|err| io_err(&bin_path, err))?;
        let digest = hex_encode(&Sha256::digest(bin_bytes));
        let manifest = SignedExtensionManifest {
            id: EMBEDDED_BROWSER_CEF_ID.to_owned(),
            version: version.to_owned(),
            protocol_version: HOST_EXT_PROTOCOL_VERSION,
            os: "windows".to_owned(),
            arch: "x86_64".to_owned(),
            archive_sha256: hex_encode(&Sha256::digest(b"archive")),
            archive_size_bytes: 7,
            entry_binary: "bin/sidecar.exe".to_owned(),
            entry_binary_sha256: include_entry_sha.then_some(digest),
            min_host_version: "0.2.0".to_owned(),
            download_urls: Vec::new(),
        };
        let raw = serde_json::to_vec(&manifest).map_err(|e| ExtensionError::InvalidManifest {
            reason: e.to_string(),
        })?;
        let sig = key.sign(&raw).to_bytes();
        std::fs::write(ver_dir.join("manifest.json"), &raw).map_err(|e| io_err(&ver_dir, e))?;
        std::fs::write(ver_dir.join("manifest.json.sig"), sig).map_err(|e| io_err(&ver_dir, e))?;
        Ok(bin_path)
    }

    #[test]
    fn installed_binary_prefers_highest_semver_and_checks_entry_sha256() -> Result<(), ExtensionError> {
        let dir = make_temp_dir("semver")?;
        let key = SigningKey::from_bytes(&[0x42u8; 32]);
        let verifier = ManifestVerifier::with_trusted_public_key(key.verifying_key().to_bytes())?;
        let bin_hi = write_signed_version(&dir, &key, "0.2.10", b"v0.2.10-bin", true)?;
        let bin_lo = write_signed_version(&dir, &key, "0.2.2", b"v0.2.2-bin", true)?;
        assert_eq!(installed_binary_with_verifier(&dir, &verifier), Some(bin_hi.clone()));
        // Tampering the higher version's binary must fail SHA-256 check and fall back to intact 0.2.2.
        std::fs::write(&bin_hi, b"tampered-binary").map_err(|e| io_err(&bin_hi, e))?;
        assert_eq!(installed_binary_with_verifier(&dir, &verifier), Some(bin_lo));
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn validate_installed_manifest_enforces_sig_and_binary_digest() -> Result<(), ExtensionError> {
        let dir = make_temp_dir("sig")?;
        let key = SigningKey::from_bytes(&[0x55u8; 32]);
        let verifier = ManifestVerifier::with_trusted_public_key(key.verifying_key().to_bytes())?;
        let bin = write_signed_version(&dir, &key, "0.2.0", b"ok-bin", true)?;
        let policy = InstallPolicy::default().with_host_version("0.2.0");
        validate_installed_extension_manifest_with_verifier(&dir, EMBEDDED_BROWSER_CEF_ID, &policy, &verifier)?;
        // Tampering entry binary fails checksum validation.
        std::fs::write(&bin, b"corrupt").map_err(|e| io_err(&bin, e))?;
        assert!(matches!(
            validate_installed_extension_manifest_with_verifier(&dir, EMBEDDED_BROWSER_CEF_ID, &policy, &verifier),
            Err(ExtensionError::ChecksumMismatch { .. })
        ));
        // Deleting manifest.json.sig fails signature verification.
        let sig_path = dir.join(EMBEDDED_BROWSER_CEF_ID).join("versions/0.2.0/manifest.json.sig");
        std::fs::remove_file(&sig_path).map_err(|e| io_err(&sig_path, e))?;
        assert!(matches!(
            validate_installed_extension_manifest_with_verifier(&dir, EMBEDDED_BROWSER_CEF_ID, &policy, &verifier),
            Err(ExtensionError::InvalidSignature { .. })
        ));
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}
