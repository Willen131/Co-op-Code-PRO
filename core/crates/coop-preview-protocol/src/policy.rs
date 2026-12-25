//! @layer L3
//! @purpose Extension install policy: protocol version, minHostVersion, and anti-downgrade replay gate.
//! @invariants Rejects protocol mismatch, old host, and version downgrade unless explicitly forced locally.
//! @public-surface HOST_EXT_PROTOCOL_VERSION, CURRENT_HOST_VERSION, InstallPolicy, enforce_install_policy, read_installed_manifest_record, validate_installed_extension_manifest, validate_installed_extension_manifest_with_verifier

use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::verify::{
    ManifestVerifier, SignedExtensionManifest, parse_semver, parse_signed_manifest_bytes,
    verify_entry_binary_integrity,
};
use crate::{ExtensionError, io_err};

pub const HOST_EXT_PROTOCOL_VERSION: u32 = 1;
pub const CURRENT_HOST_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Policy governing protocol compatibility, minimum host version, and downgrade protection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallPolicy {
    pub host_version: String,
    pub allow_local_force_reinstall: bool,
}

impl Default for InstallPolicy {
    fn default() -> Self {
        Self {
            host_version: CURRENT_HOST_VERSION.to_owned(),
            allow_local_force_reinstall: false,
        }
    }
}

impl InstallPolicy {
    pub fn with_host_version(mut self, host_version: impl Into<String>) -> Self {
        self.host_version = host_version.into();
        self
    }

    pub fn with_allow_local_force_reinstall(mut self, allow: bool) -> Self {
        self.allow_local_force_reinstall = allow;
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct InstalledManifestRecord {
    pub version: String,
    #[serde(default)]
    pub archive_sha256: Option<String>,
}

/// Enforces protocolVersion, minHostVersion, and anti-downgrade replay checks against `policy`.
pub fn enforce_install_policy(
    manifest: &SignedExtensionManifest,
    extensions_dir: Option<&Path>,
    policy: &InstallPolicy,
) -> Result<(), ExtensionError> {
    manifest.validate_protocol_version()?;
    manifest.validate_min_host_version(&policy.host_version)?;
    let Some(dir) = extensions_dir else {
        return Ok(());
    };
    let Some(installed) = read_installed_manifest_record(dir, &manifest.id)? else {
        return Ok(());
    };
    check_anti_downgrade(manifest, &installed, policy)
}

fn check_anti_downgrade(
    manifest: &SignedExtensionManifest,
    installed: &InstalledManifestRecord,
    policy: &InstallPolicy,
) -> Result<(), ExtensionError> {
    let candidate_ver =
        parse_semver(&manifest.version).ok_or_else(|| ExtensionError::InvalidManifest {
            reason: format!("invalid candidate version `{}`", manifest.version),
        })?;
    let installed_ver =
        parse_semver(&installed.version).ok_or_else(|| ExtensionError::InvalidManifest {
            reason: format!("invalid installed version `{}`", installed.version),
        })?;
    match candidate_ver.cmp(&installed_ver) {
        Ordering::Greater => Ok(()),
        Ordering::Less => {
            if policy.allow_local_force_reinstall {
                Ok(())
            } else {
                Err(ExtensionError::DowngradeRejected {
                    id: manifest.id.clone(),
                    installed: installed.version.clone(),
                    candidate: manifest.version.clone(),
                })
            }
        }
        Ordering::Equal => {
            let same_digest = installed
                .archive_sha256
                .as_deref()
                .is_some_and(|hex| hex.eq_ignore_ascii_case(&manifest.archive_sha256));
            if policy.allow_local_force_reinstall || same_digest {
                Ok(())
            } else {
                Err(ExtensionError::DowngradeRejected {
                    id: manifest.id.clone(),
                    installed: installed.version.clone(),
                    candidate: manifest.version.clone(),
                })
            }
        }
    }
}

/// Reads the currently installed manifest record from `<extensions_dir>/<id>/manifest.json`,
/// falling back to the highest semver under `<extensions_dir>/<id>/versions/*/manifest.json`.
pub fn read_installed_manifest_record(
    extensions_dir: &Path,
    extension_id: &str,
) -> Result<Option<InstalledManifestRecord>, ExtensionError> {
    let Some(path) = find_active_manifest_path(extensions_dir, extension_id)? else {
        return Ok(None);
    };
    let bytes = fs::read(&path).map_err(|err| io_err(&path, err))?;
    let record: InstalledManifestRecord =
        serde_json::from_slice(&bytes).map_err(|err| ExtensionError::InvalidManifest {
            reason: format!("corrupt installed manifest at `{}`: {err}", path.display()),
        })?;
    Ok(Some(record))
}

/// Validates an installed extension's on-disk manifest and detached `manifest.json.sig` Ed25519
/// signature before hot-swapping to it, using the pinned release key.
/// Returns `Ok(())` when no on-disk manifest exists (e.g. in-memory mock backends).
pub fn validate_installed_extension_manifest(
    extensions_dir: &Path,
    extension_id: &str,
    policy: &InstallPolicy,
) -> Result<(), ExtensionError> {
    let verifier = ManifestVerifier::default_release()?;
    validate_installed_extension_manifest_with_verifier(
        extensions_dir,
        extension_id,
        policy,
        &verifier,
    )
}

/// Validates an installed extension's on-disk `manifest.json` + sibling `manifest.json.sig`
/// using an explicit `ManifestVerifier`.
pub fn validate_installed_extension_manifest_with_verifier(
    extensions_dir: &Path,
    extension_id: &str,
    policy: &InstallPolicy,
    verifier: &ManifestVerifier,
) -> Result<(), ExtensionError> {
    let Some(path) = find_active_manifest_path(extensions_dir, extension_id)? else {
        return Ok(());
    };
    let bytes = fs::read(&path).map_err(|err| io_err(&path, err))?;
    let sig_path = path.with_file_name("manifest.json.sig");
    let sig_bytes = fs::read(&sig_path).map_err(|_| ExtensionError::InvalidSignature {
        id: extension_id.to_owned(),
    })?;
    verifier.verify_manifest_signature_for_id(extension_id, &bytes, &sig_bytes)?;
    let manifest = parse_signed_manifest_bytes(&bytes)?;
    if manifest.id != extension_id {
        return Err(ExtensionError::InvalidManifest {
            reason: format!("manifest id `{}` does not match `{extension_id}`", manifest.id),
        });
    }
    manifest.validate()?;
    manifest.validate_min_host_version(&policy.host_version)?;
    if manifest.entry_binary_sha256.is_some() {
        let ext_root = extensions_dir.join(extension_id);
        let version_dir = if path == ext_root.join("manifest.json") {
            ext_root.join("versions").join(&manifest.version)
        } else {
            path.parent().map(Path::to_path_buf).unwrap_or_else(|| ext_root.join("versions").join(&manifest.version))
        };
        if version_dir.is_dir() {
            verify_entry_binary_integrity(&version_dir, &manifest)?;
        }
    }
    Ok(())
}

fn find_active_manifest_path(
    extensions_dir: &Path,
    extension_id: &str,
) -> Result<Option<PathBuf>, ExtensionError> {
    if extensions_dir.as_os_str().is_empty() {
        return Ok(None);
    }
    let ext_root = extensions_dir.join(extension_id);
    let top_level = ext_root.join("manifest.json");
    if top_level.is_file() {
        return Ok(Some(top_level));
    }
    let versions_dir = ext_root.join("versions");
    if !versions_dir.is_dir() {
        return Ok(None);
    }
    let mut best: Option<((u64, u64, u64), PathBuf)> = None;
    let entries = fs::read_dir(&versions_dir).map_err(|err| io_err(&versions_dir, err))?;
    for entry_res in entries {
        let entry = entry_res.map_err(|err| io_err(&versions_dir, err))?;
        let candidate = entry.path().join("manifest.json");
        if !candidate.is_file() {
            continue;
        }
        let Ok(bytes) = fs::read(&candidate) else {
            continue;
        };
        let Ok(rec) = serde_json::from_slice::<InstalledManifestRecord>(&bytes) else {
            continue;
        };
        let Some(ver) = parse_semver(&rec.version) else {
            continue;
        };
        if best.as_ref().is_none_or(|(cur, _)| ver > *cur) {
            best = Some((ver, candidate));
        }
    }
    Ok(best.map(|(_, p)| p))
}
