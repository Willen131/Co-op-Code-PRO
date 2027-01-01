//! Multi-mirror HTTP Range `.part` downloader, offline bundle importer, and safe `.tar.zst` extractor.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use dns::{NetworkPolicy, build_http_client};
use reqwest::header::CONTENT_RANGE;
use reqwest::StatusCode;

pub use crate::archive::extract_tar_zst_safely;
use crate::archive::extract_tar_zst_safely_with_limit;
use crate::policy::{InstallPolicy, enforce_install_policy};
use crate::trash_cleanup::{
    atomic_swap_dir, remove_path_with_backoff, sweep_leftover_trash, write_file_atomic,
};
use crate::verify::{
    ManifestVerifier, VerifiedExtensionManifest, verify_archive_sha256_for_id,
    verify_entry_binary_integrity,
};
use crate::{ExtensionError, io_err};

#[path = "download_dns.rs"]
mod dns;
#[path = "download_http.rs"]
mod http;

const DEFAULT_TIMEOUT_SECS: u64 = 60;
const MAX_MANIFEST_BYTES: usize = 1024 * 1024;
const MAX_SIGNATURE_BYTES: usize = 16 * 1024;
const MAX_ARCHIVE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const DEFAULT_MAX_EXTRACTED_BYTES: u64 = 4 * 1024 * 1024 * 1024;
pub const DEFAULT_RELEASE_BASE_URL: &str =
    "https://github.com/Willen131/Co-op-Code-PRO/releases/download/v0.2.0";
pub const DEFAULT_REMOTE_MANIFEST_URL: &str =
    "https://github.com/Willen131/Co-op-Code-PRO/releases/download/v0.2.0/manifest.json";
pub const DEFAULT_REMOTE_MANIFEST_SIG_URL: &str =
    "https://github.com/Willen131/Co-op-Code-PRO/releases/download/v0.2.0/manifest.json.sig";
pub const DEFAULT_WINDOWS_ARCHIVE_URL: &str = "https://github.com/Willen131/Co-op-Code-PRO/releases/download/v0.2.0/embedded-browser-win-x64.tar.zst";

pub fn default_remote_manifest_urls() -> (String, String) {
    let manifest_url = non_empty_env("COOP_EXTENSION_MANIFEST_URL")
        .unwrap_or_else(|| DEFAULT_REMOTE_MANIFEST_URL.to_owned());
    let sig_url = non_empty_env("COOP_EXTENSION_MANIFEST_SIG_URL")
        .unwrap_or_else(|| format!("{manifest_url}.sig"));
    (manifest_url, sig_url)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ProxyConfig {
    /// Reads HTTP(S)_PROXY and falls back to an enabled local Windows proxy for HTTPS.
    #[default]
    Env,
    /// Trust this proxy to resolve HTTPS destinations and explicitly enabled HTTP mirrors.
    Custom(String),
    /// Direct connections only. Loopback HTTP mirrors also require allow_insecure_http.
    None,
}

#[derive(Clone, Debug)]
pub struct DownloadConfig {
    pub extensions_dir: PathBuf,
    pub proxy: ProxyConfig,
    pub timeout: Duration,
    pub max_retries_per_mirror: usize,
    pub allow_insecure_http: bool,
    pub max_extracted_bytes: u64,
    pub install_policy: InstallPolicy,
}

impl DownloadConfig {
    pub fn new(extensions_dir: impl Into<PathBuf>) -> Self {
        Self {
            extensions_dir: extensions_dir.into(),
            proxy: ProxyConfig::Env,
            timeout: Duration::from_secs(DEFAULT_TIMEOUT_SECS),
            max_retries_per_mirror: 2,
            allow_insecure_http: false,
            max_extracted_bytes: DEFAULT_MAX_EXTRACTED_BYTES,
            install_policy: InstallPolicy::default(),
        }
    }

    pub fn with_install_policy(mut self, policy: InstallPolicy) -> Self {
        self.install_policy = policy;
        self
    }

    pub fn with_allow_local_force_reinstall(mut self, allow: bool) -> Self {
        self.install_policy.allow_local_force_reinstall = allow;
        self
    }
}

#[derive(Clone, Debug, Default)]
pub struct DownloadCancelToken {
    cancelled: Arc<AtomicBool>,
}

impl DownloadCancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadProgress {
    pub url: String,
    pub mirror_index: usize,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledExtension {
    pub id: String,
    pub version: String,
    pub version_dir: PathBuf,
    pub entry_binary_path: PathBuf,
    pub archive_sha256: String,
}

pub struct ExtensionDownloader {
    config: DownloadConfig,
    verifier: ManifestVerifier,
    network: NetworkPolicy,
    last_downloaded_bytes: Arc<AtomicU64>,
}

impl ExtensionDownloader {
    pub fn new(config: DownloadConfig, verifier: ManifestVerifier) -> Result<Self, ExtensionError> {
        let network = build_http_client(&config)?;
        let _ = sweep_leftover_trash(&config.extensions_dir);
        Ok(Self {
            config,
            verifier,
            network,
            last_downloaded_bytes: Arc::new(AtomicU64::new(0)),
        })
    }

    pub fn verifier(&self) -> &ManifestVerifier {
        &self.verifier
    }

    pub fn install_policy(&self) -> &InstallPolicy {
        &self.config.install_policy
    }

    pub fn last_downloaded_bytes(&self) -> u64 {
        self.last_downloaded_bytes.load(Ordering::SeqCst)
    }
}

impl ExtensionDownloader {
    pub async fn fetch_and_install_default(
        &self,
        cancel: &DownloadCancelToken,
        on_progress: impl Fn(DownloadProgress) + Send + Sync,
    ) -> Result<InstalledExtension, ExtensionError> {
        let (m_url, s_url) = default_remote_manifest_urls();
        self.fetch_and_install_from_urls(&m_url, &s_url, cancel, on_progress)
            .await
    }

    pub async fn fetch_and_install_from_urls(
        &self,
        manifest_url: &str,
        sig_url: &str,
        cancel: &DownloadCancelToken,
        on_progress: impl Fn(DownloadProgress) + Send + Sync,
    ) -> Result<InstalledExtension, ExtensionError> {
        let m = self
            .fetch_small_https_bytes(manifest_url, MAX_MANIFEST_BYTES)
            .await?;
        let s = self
            .fetch_small_https_bytes(sig_url, MAX_SIGNATURE_BYTES)
            .await?;
        self.download_and_install(&m, &s, cancel, on_progress).await
    }

    async fn fetch_small_https_bytes(
        &self,
        url: &str,
        limit: usize,
    ) -> Result<Vec<u8>, ExtensionError> {
        let err = |reason: String| ExtensionError::Download {
            id: "manifest".into(),
            reason,
        };
        let mut resp = self.network.get(url, 0, "manifest").await?;
        if !resp.status().is_success() {
            return Err(err(format!("{url}: HTTP {}", resp.status())));
        }
        let too_large = || err(format!("metadata exceeds {limit} bytes"));
        if resp
            .content_length()
            .is_some_and(|size| size > limit as u64)
        {
            return Err(too_large());
        }
        let mut data = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| err(format!("{url}: {e}")))? {
            if chunk.len() > limit - data.len() {
                return Err(too_large());
            }
            data.extend_from_slice(&chunk);
        }
        Ok(data)
    }

    /// Strictly verifies `manifest.json.sig` and install policy BEFORE any `.tar.zst` download starts.
    pub async fn download_and_install(
        &self,
        manifest_bytes: &[u8],
        sig_bytes: &[u8],
        cancel: &DownloadCancelToken,
        on_progress: impl Fn(DownloadProgress) + Send + Sync,
    ) -> Result<InstalledExtension, ExtensionError> {
        let policy = self
            .config
            .install_policy
            .clone()
            .with_allow_local_force_reinstall(false);
        let verified = self.verifier.verify_and_parse_manifest_with_policy(
            manifest_bytes,
            sig_bytes,
            Some(&self.config.extensions_dir),
            &policy,
        )?;
        let part_path = self
            .download_verified_archive(&verified, cancel, &on_progress)
            .await?;
        let installed =
            self.stage_and_commit_verified_archive_with_policy(&verified, &part_path, &policy)?;
        let _ = fs::remove_file(&part_path);
        Ok(installed)
    }

    pub async fn download_verified_archive(
        &self,
        verified: &VerifiedExtensionManifest,
        cancel: &DownloadCancelToken,
        on_progress: &(impl Fn(DownloadProgress) + Send + Sync),
    ) -> Result<PathBuf, ExtensionError> {
        let manifest = verified.manifest();
        let policy = self
            .config
            .install_policy
            .clone()
            .with_allow_local_force_reinstall(false);
        enforce_install_policy(manifest, Some(&self.config.extensions_dir), &policy)?;
        if manifest.archive_size_bytes > MAX_ARCHIVE_BYTES {
            return Err(ExtensionError::InvalidManifest {
                reason: "archive exceeds 4 GiB".into(),
            });
        }
        if manifest.download_urls.is_empty() {
            return Err(ExtensionError::Download {
                id: manifest.id.clone(),
                reason: "manifest contains no download_urls".to_owned(),
            });
        }
        let cache_dir = self.config.extensions_dir.join(&manifest.id).join("cache");
        fs::create_dir_all(&cache_dir).map_err(|err| io_err(&cache_dir, err))?;
        let part_path = cache_dir.join(format!("{}.tar.zst.part", manifest.version));

        let mut last_error = None;
        for (mirror_index, url) in manifest.download_urls.iter().enumerate() {
            if !self.is_url_allowed(url) {
                last_error = Some(ExtensionError::Download {
                    id: manifest.id.clone(),
                    reason: "mirror blocked by extension network policy".into(),
                });
                continue;
            }
            let attempts = self.config.max_retries_per_mirror.saturating_add(1);
            for _ in 0..attempts {
                if cancel.is_cancelled() {
                    return Err(ExtensionError::Cancelled {
                        id: manifest.id.clone(),
                    });
                }
                match self
                    .try_download_from_mirror(
                        verified,
                        url,
                        mirror_index,
                        &part_path,
                        cancel,
                        on_progress,
                    )
                    .await
                {
                    Ok(()) => return Ok(part_path),
                    Err(err @ ExtensionError::Cancelled { .. }) => return Err(err),
                    Err(err @ ExtensionError::ChecksumMismatch { .. })
                    | Err(err @ ExtensionError::SizeMismatch { .. }) => {
                        let _ = fs::remove_file(&part_path);
                        last_error = Some(err);
                        break;
                    }
                    Err(err) => {
                        last_error = Some(err);
                    }
                }
            }
        }
        Err(last_error.unwrap_or_else(|| ExtensionError::Download {
            id: manifest.id.clone(),
            reason: "all download mirrors failed".to_owned(),
        }))
    }

    fn is_url_allowed(&self, url: &str) -> bool {
        reqwest::Url::parse(url).is_ok_and(|url| self.network.permits(&url))
    }

    /// Offline bundle import: strictly verifies `manifest.json.sig` BEFORE touching `archive_path`.
    pub fn import_offline_bundle(
        &self,
        manifest_bytes: &[u8],
        sig_bytes: &[u8],
        archive_path: &Path,
    ) -> Result<InstalledExtension, ExtensionError> {
        self.import_offline_bundle_with_policy(
            manifest_bytes,
            sig_bytes,
            archive_path,
            &self.config.install_policy,
        )
    }

    /// Offline bundle import with an explicit `InstallPolicy` (e.g. `allow_local_force_reinstall`).
    pub fn import_offline_bundle_with_policy(
        &self,
        manifest_bytes: &[u8],
        sig_bytes: &[u8],
        archive_path: &Path,
        policy: &InstallPolicy,
    ) -> Result<InstalledExtension, ExtensionError> {
        let verified = self.verifier.verify_and_parse_manifest_with_policy(
            manifest_bytes,
            sig_bytes,
            Some(&self.config.extensions_dir),
            policy,
        )?;
        let manifest = verified.manifest();
        verify_archive_sha256_for_id(
            &manifest.id,
            archive_path,
            &manifest.archive_sha256,
            manifest.archive_size_bytes,
        )?;
        self.stage_and_commit_verified_archive_with_policy(&verified, archive_path, policy)
    }

    /// Imports an offline directory containing `manifest.json`, `manifest.json.sig`, and a `.tar.zst` archive.
    pub fn import_offline_bundle_dir(
        &self,
        bundle_dir: &Path,
        archive_filename: &str,
    ) -> Result<InstalledExtension, ExtensionError> {
        self.import_offline_bundle_dir_with_policy(
            bundle_dir,
            archive_filename,
            &self.config.install_policy,
        )
    }

    pub fn import_offline_bundle_dir_with_policy(
        &self,
        bundle_dir: &Path,
        archive_filename: &str,
        policy: &InstallPolicy,
    ) -> Result<InstalledExtension, ExtensionError> {
        let archive_path = crate::archive::bundle_archive_path(bundle_dir, archive_filename)?;
        let manifest_path = bundle_dir.join("manifest.json");
        let sig_path = bundle_dir.join("manifest.json.sig");
        let manifest_bytes = fs::read(&manifest_path).map_err(|err| io_err(&manifest_path, err))?;
        let sig_bytes = fs::read(&sig_path).map_err(|err| io_err(&sig_path, err))?;
        self.import_offline_bundle_with_policy(&manifest_bytes, &sig_bytes, &archive_path, policy)
    }
}

impl ExtensionDownloader {
    pub fn stage_and_commit_verified_archive(
        &self,
        verified: &VerifiedExtensionManifest,
        archive_path: &Path,
    ) -> Result<InstalledExtension, ExtensionError> {
        self.stage_and_commit_verified_archive_with_policy(
            verified,
            archive_path,
            &self.config.install_policy,
        )
    }

    pub fn stage_and_commit_verified_archive_with_policy(
        &self,
        verified: &VerifiedExtensionManifest,
        archive_path: &Path,
        policy: &InstallPolicy,
    ) -> Result<InstalledExtension, ExtensionError> {
        let manifest = verified.manifest();
        enforce_install_policy(manifest, Some(&self.config.extensions_dir), policy)?;
        let ext_root = self.config.extensions_dir.join(&manifest.id);
        let versions_dir = ext_root.join("versions");
        fs::create_dir_all(&versions_dir).map_err(|err| io_err(&versions_dir, err))?;
        let _ = sweep_leftover_trash(&self.config.extensions_dir);
        let _ = sweep_leftover_trash(&versions_dir);

        let staging_dir = versions_dir.join(format!(
            "{}.{}.staging",
            manifest.version,
            crate::trash_cleanup::generate_trash_uuid_hex()
        ));
        let final_dir = versions_dir.join(&manifest.version);
        fs::create_dir(&staging_dir).map_err(|err| io_err(&staging_dir, err))?;
        extract_tar_zst_safely_with_limit(
            &manifest.id,
            archive_path,
            &staging_dir,
            self.config.max_extracted_bytes,
        )?;
        if !staging_dir.join(&manifest.entry_binary).is_file() {
            let _ = remove_path_with_backoff(&staging_dir);
            return Err(ExtensionError::ArchiveExtraction {
                id: manifest.id.clone(),
                reason: format!(
                    "entry_binary `{}` missing from archive",
                    manifest.entry_binary
                ),
            });
        }
        if let Err(err) = verify_entry_binary_integrity(&staging_dir, manifest) {
            let _ = remove_path_with_backoff(&staging_dir);
            return Err(err);
        }
        let manifest_out = staging_dir.join("manifest.json");
        let sig_out = staging_dir.join("manifest.json.sig");
        for (path, data) in [
            (&manifest_out, verified.raw_manifest()),
            (&sig_out, verified.raw_signature()),
        ] {
            if let Err(err) = fs::File::create_new(path).and_then(|mut f| f.write_all(data)) {
                let _ = remove_path_with_backoff(&staging_dir);
                return Err(io_err(path, err));
            }
        }

        if let Err(err) = atomic_swap_dir(&staging_dir, &final_dir, &manifest.id) {
            let _ = remove_path_with_backoff(&staging_dir);
            return Err(err);
        }
        write_file_atomic(
            &ext_root.join("manifest.json"),
            verified.raw_manifest(),
            &manifest.id,
        )?;
        write_file_atomic(
            &ext_root.join("manifest.json.sig"),
            verified.raw_signature(),
            &manifest.id,
        )?;
        Ok(InstalledExtension {
            id: manifest.id.clone(),
            version: manifest.version.clone(),
            entry_binary_path: final_dir.join(&manifest.entry_binary),
            version_dir: final_dir,
            archive_sha256: manifest.archive_sha256.to_ascii_lowercase(),
        })
    }
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::dns::{allowed_redirect, allowed_url};
    use super::*;
    use reqwest::Url;

    #[test]
    fn redirects_recheck_scheme_origin_and_userinfo() -> Result<(), Box<dyn std::error::Error>> {
        let source = Url::parse(DEFAULT_WINDOWS_ARCHIVE_URL)?;
        assert!(allowed_redirect(
            &source,
            &Url::parse("https://release-assets.githubusercontent.com/file")?,
            false
        ));
        for raw in [
            "http://example.org/file",
            "http://127.0.0.1/file",
            "https://[::1]/file",
            "https://user:pw@example.org/file",
            "file:///tmp/file",
            "https://10.0.0.1/file",
            "https://[::ffff:127.0.0.1]/file",
            "https://metadata.google.internal/file",
            "https://localhost./file",
        ] {
            assert!(!allowed_redirect(&source, &Url::parse(raw)?, true));
        }
        assert!(!allowed_url(
            &Url::parse("http://127.0.0.1:80@example.org/")?,
            false
        ));
        Ok(())
    }
}
