//! Ed25519 manifest signature verification and streaming archive digest checks.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use coop_primitives::is_windows_reserved_device_name;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::policy::{InstallPolicy, enforce_install_policy};
pub use crate::policy::{CURRENT_HOST_VERSION, HOST_EXT_PROTOCOL_VERSION};
use crate::{ExtensionError, io_err};

pub const EMBEDDED_BROWSER_CEF_ID: &str = "embedded-browser-cef";

/// Official pinned Ed25519 release verifying key (`373bf4a2...aaa224c3`); overridable at compile
/// time via `COOP_EXTENSION_RELEASE_PUBKEY_HEX` (64 hex chars).
pub const DEFAULT_EXTENSION_RELEASE_PUBKEY: [u8; 32] = [
    0x37, 0x3b, 0xf4, 0xa2, 0x14, 0xc0, 0xb7, 0x6a, 0x18, 0xf7, 0x6b, 0xd0, 0x26, 0x8c, 0xab, 0x86,
    0xdb, 0x8d, 0x0a, 0xc0, 0x85, 0xda, 0x21, 0x92, 0x59, 0x61, 0xef, 0x6a, 0xaa, 0xa2, 0x24, 0xc3,
];

pub const COMPILED_EXTENSION_RELEASE_PUBKEY_HEX: Option<&str> =
    option_env!("COOP_EXTENSION_RELEASE_PUBKEY_HEX");

const STREAM_BUFFER_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedExtensionManifest {
    pub id: String,
    pub version: String,
    #[serde(rename = "protocolVersion", alias = "protocol_version")]
    pub protocol_version: u32,
    pub os: String,
    pub arch: String,
    pub archive_sha256: String,
    pub archive_size_bytes: u64,
    pub entry_binary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_binary_sha256: Option<String>,
    pub min_host_version: String,
    #[serde(alias = "downloadUrls")]
    pub download_urls: Vec<String>,
}

impl SignedExtensionManifest {
    pub fn validate(&self) -> Result<(), ExtensionError> {
        validate_identifier("id", &self.id)?;
        validate_identifier("version", &self.version)?;
        self.validate_protocol_version()?;
        parse_semver(&self.version).ok_or_else(|| ExtensionError::InvalidManifest {
            reason: format!("invalid version `{}`", self.version),
        })?;
        validate_identifier("os", &self.os)?;
        validate_identifier("arch", &self.arch)?;
        validate_relative_entry_path(&self.entry_binary)?;
        if hex_decode_32(&self.archive_sha256).is_none() {
            return Err(ExtensionError::InvalidManifest {
                reason: "archive_sha256 must be 64 hexadecimal characters".to_owned(),
            });
        }
        if let Some(ref entry_sha) = self.entry_binary_sha256
            && hex_decode_32(entry_sha).is_none()
        {
            return Err(ExtensionError::InvalidManifest {
                reason: "entry_binary_sha256 must be 64 hexadecimal characters".to_owned(),
            });
        }
        if self.archive_size_bytes == 0 {
            return Err(ExtensionError::InvalidManifest {
                reason: "archive_size_bytes must be greater than zero".to_owned(),
            });
        }
        parse_semver(&self.min_host_version).ok_or_else(|| ExtensionError::InvalidManifest {
            reason: format!("invalid min_host_version `{}`", self.min_host_version),
        })?;
        for url in &self.download_urls {
            if !(url.starts_with("https://") || url.starts_with("http://")) {
                return Err(ExtensionError::InvalidManifest {
                    reason: format!("unsupported download URL scheme: `{url}`"),
                });
            }
        }
        Ok(())
    }

    pub fn validate_protocol_version(&self) -> Result<(), ExtensionError> {
        if self.protocol_version != HOST_EXT_PROTOCOL_VERSION {
            return Err(ExtensionError::Incompatible {
                id: self.id.clone(),
                reason: format!(
                    "protocolVersion {} != host protocolVersion {HOST_EXT_PROTOCOL_VERSION}",
                    self.protocol_version
                ),
            });
        }
        Ok(())
    }

    pub fn validate_for_platform(&self, os: &str, arch: &str) -> Result<(), ExtensionError> {
        if self.os != os || self.arch != arch {
            return Err(ExtensionError::Incompatible {
                id: self.id.clone(),
                reason: format!("target {os}-{arch} (manifest is {}-{})", self.os, self.arch),
            });
        }
        Ok(())
    }

    pub fn validate_min_host_version(&self, host_version: &str) -> Result<(), ExtensionError> {
        let required =
            parse_semver(&self.min_host_version).ok_or_else(|| ExtensionError::InvalidManifest {
                reason: format!("invalid min_host_version `{}`", self.min_host_version),
            })?;
        let current = parse_semver(host_version).ok_or_else(|| ExtensionError::InvalidManifest {
            reason: format!("invalid host version `{host_version}`"),
        })?;
        if current < required {
            return Err(ExtensionError::Incompatible {
                id: self.id.clone(),
                reason: format!(
                    "host version {host_version} < required {}",
                    self.min_host_version
                ),
            });
        }
        Ok(())
    }
}

/// Proof-carrying wrapper: can only be constructed after Ed25519 signature verification passes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedExtensionManifest {
    manifest: SignedExtensionManifest,
    raw_manifest: Vec<u8>,
    raw_signature: Vec<u8>,
}

impl VerifiedExtensionManifest {
    pub fn manifest(&self) -> &SignedExtensionManifest {
        &self.manifest
    }

    pub fn raw_manifest(&self) -> &[u8] {
        &self.raw_manifest
    }

    pub fn raw_signature(&self) -> &[u8] {
        &self.raw_signature
    }
}

/// Ed25519 signature verifier for detached `manifest.json.sig` files.
#[derive(Clone, Debug)]
pub struct ManifestVerifier {
    public_key: VerifyingKey,
}

impl ManifestVerifier {
    pub fn default_release() -> Result<Self, ExtensionError> {
        if let Some(hex_key) = COMPILED_EXTENSION_RELEASE_PUBKEY_HEX {
            let bytes = hex_decode_32(hex_key.trim()).ok_or_else(|| {
                ExtensionError::InvalidManifest {
                    reason: "COOP_EXTENSION_RELEASE_PUBKEY_HEX must be 64 hex chars".to_owned(),
                }
            })?;
            return Self::with_trusted_public_key(bytes);
        }
        Self::with_trusted_public_key(DEFAULT_EXTENSION_RELEASE_PUBKEY)
    }

    pub fn with_trusted_public_key(public_key_bytes: [u8; 32]) -> Result<Self, ExtensionError> {
        let public_key = VerifyingKey::from_bytes(&public_key_bytes).map_err(|err| {
            ExtensionError::InvalidManifest {
                reason: format!("invalid trusted Ed25519 public key: {err}"),
            }
        })?;
        Ok(Self { public_key })
    }

    pub fn public_key_bytes(&self) -> [u8; 32] {
        self.public_key.to_bytes()
    }

    /// Strictly verifies raw 64-byte or base64-encoded Ed25519 detached signature bytes.
    pub fn verify_manifest_signature(
        &self,
        manifest_bytes: &[u8],
        sig_bytes: &[u8],
    ) -> Result<(), ExtensionError> {
        self.verify_manifest_signature_for_id(EMBEDDED_BROWSER_CEF_ID, manifest_bytes, sig_bytes)
    }

    pub fn verify_manifest_signature_for_id(
        &self,
        expected_id: &str,
        manifest_bytes: &[u8],
        sig_bytes: &[u8],
    ) -> Result<(), ExtensionError> {
        let signature = parse_signature_bytes(expected_id, sig_bytes)?;
        self.public_key
            .verify_strict(manifest_bytes, &signature)
            .map_err(|_| ExtensionError::InvalidSignature {
                id: expected_id.to_owned(),
            })
    }

    /// Verifies `manifest.json.sig` strictly BEFORE parsing or validating the manifest JSON.
    pub fn verify_and_parse_manifest(
        &self,
        manifest_bytes: &[u8],
        sig_bytes: &[u8],
    ) -> Result<VerifiedExtensionManifest, ExtensionError> {
        self.verify_and_parse_manifest_with_policy(
            manifest_bytes,
            sig_bytes,
            None,
            &InstallPolicy::default(),
        )
    }

    /// Verifies Ed25519 signature first, then enforces protocolVersion, minHostVersion, and anti-downgrade policy.
    pub fn verify_and_parse_manifest_with_policy(
        &self,
        manifest_bytes: &[u8],
        sig_bytes: &[u8],
        extensions_dir: Option<&Path>,
        policy: &InstallPolicy,
    ) -> Result<VerifiedExtensionManifest, ExtensionError> {
        self.verify_manifest_signature(manifest_bytes, sig_bytes)?;
        let manifest = parse_signed_manifest_bytes(manifest_bytes)?;
        manifest.validate()?;
        enforce_install_policy(&manifest, extensions_dir, policy)?;
        Ok(VerifiedExtensionManifest {
            manifest,
            raw_manifest: manifest_bytes.to_vec(),
            raw_signature: sig_bytes.to_vec(),
        })
    }
}

pub(crate) fn parse_signed_manifest_bytes(
    manifest_bytes: &[u8],
) -> Result<SignedExtensionManifest, ExtensionError> {
    match serde_json::from_slice::<SignedExtensionManifest>(manifest_bytes) {
        Ok(manifest) => Ok(manifest),
        Err(err) => {
            if let Ok(value) = serde_json::from_slice::<serde_json::Value>(manifest_bytes)
                && let Some(obj) = value.as_object()
                && !obj.contains_key("protocolVersion")
                && !obj.contains_key("protocol_version")
            {
                let id = obj
                    .get("id")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or(EMBEDDED_BROWSER_CEF_ID)
                    .to_owned();
                return Err(ExtensionError::Incompatible {
                    id,
                    reason: format!(
                        "missing required protocolVersion (expected {HOST_EXT_PROTOCOL_VERSION})"
                    ),
                });
            }
            Err(ExtensionError::InvalidManifest {
                reason: err.to_string(),
            })
        }
    }
}

/// Verifies `manifest.json.sig` against the compile-time pinned release public key.
pub fn verify_manifest_signature(
    manifest_bytes: &[u8],
    sig_bytes: &[u8],
) -> Result<(), ExtensionError> {
    ManifestVerifier::default_release()?.verify_manifest_signature(manifest_bytes, sig_bytes)
}

/// Streams `path` through SHA-256 and checks exact byte length and expected hex digest.
pub fn verify_archive_sha256(
    path: &Path,
    expected_hex: &str,
    expected_size: u64,
) -> Result<String, ExtensionError> {
    verify_archive_sha256_for_id(EMBEDDED_BROWSER_CEF_ID, path, expected_hex, expected_size)
}

pub(crate) fn compute_file_sha256(path: &Path) -> Result<([u8; 32], u64), ExtensionError> {
    let mut file = File::open(path).map_err(|err| io_err(path, err))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; STREAM_BUFFER_BYTES];
    let mut total_read = 0u64;
    loop {
        let read = file.read(&mut buf).map_err(|err| io_err(path, err))?;
        if read == 0 {
            break;
        }
        let chunk = buf.get(..read).ok_or_else(|| ExtensionError::InvalidState {
            reason: "buffer read length exceeded capacity".to_owned(),
        })?;
        hasher.update(chunk);
        total_read = total_read.checked_add(read as u64).ok_or_else(|| {
            ExtensionError::InvalidState {
                reason: "file byte count overflowed u64".to_owned(),
            }
        })?;
    }
    Ok((hasher.finalize().into(), total_read))
}

pub fn verify_archive_sha256_for_id(
    id: &str,
    path: &Path,
    expected_hex: &str,
    expected_size: u64,
) -> Result<String, ExtensionError> {
    let expected = hex_decode_32(expected_hex).ok_or_else(|| ExtensionError::InvalidManifest {
        reason: "expected archive_sha256 must be 64 hexadecimal characters".to_owned(),
    })?;
    let (digest, total_read) = compute_file_sha256(path)?;
    if total_read != expected_size {
        return Err(ExtensionError::SizeMismatch {
            id: id.to_owned(),
            expected: expected_size,
            actual: total_read,
        });
    }
    if !constant_time_eq(&digest, &expected) {
        return Err(ExtensionError::ChecksumMismatch { id: id.to_owned() });
    }
    Ok(hex_encode(&digest))
}

/// Verifies extracted `entry_binary` stays inside `version_dir`, is non-empty, and matches
/// `entry_binary_sha256` when present in the signed manifest.
pub fn verify_entry_binary_integrity(
    version_dir: &Path,
    manifest: &SignedExtensionManifest,
) -> Result<PathBuf, ExtensionError> {
    validate_relative_entry_path(&manifest.entry_binary)?;
    let bin = version_dir.join(&manifest.entry_binary);
    if !bin.is_file() {
        return Err(ExtensionError::InvalidState {
            reason: format!("entry_binary `{}` is missing", manifest.entry_binary),
        });
    }
    let canon_dir = version_dir.canonicalize().map_err(|err| io_err(version_dir, err))?;
    let canon_bin = bin.canonicalize().map_err(|err| io_err(&bin, err))?;
    if canon_bin != canon_dir.join(&manifest.entry_binary) {
        return Err(ExtensionError::UnsafePath {
            path: manifest.entry_binary.clone(),
            reason: "entry_binary resolves outside its version directory".to_owned(),
        });
    }
    let (digest, size) = compute_file_sha256(&canon_bin)?;
    if size == 0 {
        return Err(ExtensionError::InvalidState {
            reason: format!("entry_binary `{}` is empty", manifest.entry_binary),
        });
    }
    if let Some(ref expected_hex) = manifest.entry_binary_sha256 {
        let expected = hex_decode_32(expected_hex).ok_or_else(|| ExtensionError::InvalidManifest {
            reason: "entry_binary_sha256 must be 64 hexadecimal characters".to_owned(),
        })?;
        if !constant_time_eq(&digest, &expected) {
            return Err(ExtensionError::ChecksumMismatch {
                id: manifest.id.clone(),
            });
        }
    }
    Ok(bin)
}

fn parse_signature_bytes(expected_id: &str, sig_bytes: &[u8]) -> Result<Signature, ExtensionError> {
    let raw: [u8; 64] = if sig_bytes.len() == 64 {
        sig_bytes
            .try_into()
            .map_err(|_| ExtensionError::InvalidSignature {
                id: expected_id.to_owned(),
            })?
    } else {
        let trimmed = sig_bytes.trim_ascii();
        let decoded = STANDARD
            .decode(trimmed)
            .map_err(|_| ExtensionError::InvalidSignature {
                id: expected_id.to_owned(),
            })?;
        decoded
            .as_slice()
            .try_into()
            .map_err(|_| ExtensionError::InvalidSignature {
                id: expected_id.to_owned(),
            })?
    };
    Ok(Signature::from_bytes(&raw))
}

fn validate_identifier(field: &str, value: &str) -> Result<(), ExtensionError> {
    let valid = !value.is_empty()
        && !value.contains("..")
        && !value.contains('/')
        && !value.contains('\\')
        && !value.contains('\0')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+'));
    if !valid || is_windows_reserved_device_name(value) {
        return Err(ExtensionError::InvalidManifest {
            reason: format!("invalid {field} `{value}`"),
        });
    }
    Ok(())
}

fn validate_relative_entry_path(entry: &str) -> Result<(), ExtensionError> {
    if entry.is_empty() || entry.contains('\0') || entry.starts_with('/') || entry.starts_with('\\')
    {
        return Err(ExtensionError::UnsafePath {
            path: entry.to_owned(),
            reason: "entry_binary must be a non-empty relative path".to_owned(),
        });
    }
    if entry.contains(':') {
        return Err(ExtensionError::UnsafePath {
            path: entry.to_owned(),
            reason: "entry_binary must not contain drive prefixes".to_owned(),
        });
    }
    for segment in entry.split(['/', '\\']) {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(ExtensionError::UnsafePath {
                path: entry.to_owned(),
                reason: "entry_binary contains invalid path segment".to_owned(),
            });
        }
        if is_windows_reserved_device_name(segment) {
            return Err(ExtensionError::UnsafePath {
                path: entry.to_owned(),
                reason: format!("entry_binary uses reserved device name `{segment}`"),
            });
        }
    }
    Ok(())
}

pub(crate) fn parse_semver(version: &str) -> Option<(u64, u64, u64)> {
    let core = version.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

pub(crate) fn semver_sort_key(version: &str) -> Option<(u64, u64, u64, bool, String)> {
    let (major, minor, patch) = parse_semver(version)?;
    let prerelease = version
        .split('+')
        .next()
        .and_then(|before_build| before_build.split_once('-'))
        .map(|(_, pre)| pre.to_owned());
    let is_stable = prerelease.is_none();
    Some((major, minor, patch, is_stable, prerelease.unwrap_or_default()))
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const LUT: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(LUT[(b >> 4) as usize]));
        out.push(char::from(LUT[(b & 0x0f) as usize]));
    }
    out
}

pub fn hex_decode_32(hex: &str) -> Option<[u8; 32]> {
    let bytes = hex.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    let (pairs, _) = bytes.as_chunks::<2>();
    for (slot, pair) in out.iter_mut().zip(pairs) {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        *slot = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}
