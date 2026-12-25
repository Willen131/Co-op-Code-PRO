//! Multi-mirror HTTP Range `.part` downloader, offline bundle importer, and safe `.tar.zst` extractor.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use reqwest::header::{CONTENT_RANGE, RANGE};
use reqwest::{Client, Proxy, StatusCode};

use crate::archive::extract_tar_zst_safely_with_limit;
pub use crate::archive::extract_tar_zst_safely;
use crate::policy::{InstallPolicy, enforce_install_policy};
use crate::trash_cleanup::{
    atomic_swap_dir, remove_path_with_backoff, sweep_leftover_trash, write_file_atomic,
};
use crate::verify::{
    ManifestVerifier, VerifiedExtensionManifest, verify_archive_sha256_for_id,
    verify_entry_binary_integrity,
};
use crate::{ExtensionError, io_err};

const DEFAULT_TIMEOUT_SECS: u64 = 60;
const DEFAULT_MAX_EXTRACTED_BYTES: u64 = 4 * 1024 * 1024 * 1024;
pub const DEFAULT_RELEASE_BASE_URL: &str =
    "https://github.com/Willen131/Co-op-Code-PRO/releases/download/v0.2.0";
pub const DEFAULT_REMOTE_MANIFEST_URL: &str =
    "https://github.com/Willen131/Co-op-Code-PRO/releases/download/v0.2.0/manifest.json";
pub const DEFAULT_REMOTE_MANIFEST_SIG_URL: &str =
    "https://github.com/Willen131/Co-op-Code-PRO/releases/download/v0.2.0/manifest.json.sig";
pub const DEFAULT_WINDOWS_ARCHIVE_URL: &str =
    "https://github.com/Willen131/Co-op-Code-PRO/releases/download/v0.2.0/embedded-browser-win-x64.tar.zst";

pub fn default_remote_manifest_urls() -> (String, String) {
    let manifest_url = non_empty_env("COOP_EXTENSION_MANIFEST_URL")
        .unwrap_or_else(|| DEFAULT_REMOTE_MANIFEST_URL.to_owned());
    let sig_url = non_empty_env("COOP_EXTENSION_MANIFEST_SIG_URL")
        .unwrap_or_else(|| format!("{manifest_url}.sig"));
    (manifest_url, sig_url)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ProxyConfig {
    /// Respects `HTTPS_PROXY` / `HTTP_PROXY` (and lowercase variants) from environment.
    #[default]
    Env,
    /// Routes all HTTP/HTTPS mirror requests through the given proxy URL.
    Custom(String),
    /// Disables proxying explicitly.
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
    client: Client,
    last_downloaded_bytes: Arc<AtomicU64>,
}

impl ExtensionDownloader {
    pub fn new(config: DownloadConfig, verifier: ManifestVerifier) -> Result<Self, ExtensionError> {
        let client = build_http_client(&config)?;
        let _ = sweep_leftover_trash(&config.extensions_dir);
        Ok(Self {
            config,
            verifier,
            client,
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
        &self, cancel: &DownloadCancelToken, on_progress: impl Fn(DownloadProgress) + Send + Sync,
    ) -> Result<InstalledExtension, ExtensionError> {
        let (m_url, s_url) = default_remote_manifest_urls();
        self.fetch_and_install_from_urls(&m_url, &s_url, cancel, on_progress).await
    }

    pub async fn fetch_and_install_from_urls(
        &self, manifest_url: &str, sig_url: &str, cancel: &DownloadCancelToken,
        on_progress: impl Fn(DownloadProgress) + Send + Sync,
    ) -> Result<InstalledExtension, ExtensionError> {
        let m = self.fetch_small_https_bytes(manifest_url).await?;
        let s = self.fetch_small_https_bytes(sig_url).await?;
        self.download_and_install(&m, &s, cancel, on_progress).await
    }

    async fn fetch_small_https_bytes(&self, url: &str) -> Result<Vec<u8>, ExtensionError> {
        let err = |reason: String| ExtensionError::Download { id: "manifest".into(), reason };
        if !self.is_url_allowed(url) { return Err(err(format!("insecure HTTP blocked: {url}"))); }
        let resp = self.client.get(url).send().await.map_err(|e| err(format!("{url}: {e}")))?;
        if !resp.status().is_success() { return Err(err(format!("{url}: HTTP {}", resp.status()))); }
        resp.bytes().await.map(|b| b.to_vec()).map_err(|e| err(format!("{url}: {e}")))
    }

    /// Strictly verifies `manifest.json.sig` and install policy BEFORE any `.tar.zst` download starts.
    pub async fn download_and_install(
        &self, manifest_bytes: &[u8], sig_bytes: &[u8], cancel: &DownloadCancelToken,
        on_progress: impl Fn(DownloadProgress) + Send + Sync,
    ) -> Result<InstalledExtension, ExtensionError> {
        let policy = self.config.install_policy.clone().with_allow_local_force_reinstall(false);
        let verified = self.verifier.verify_and_parse_manifest_with_policy(
            manifest_bytes, sig_bytes, Some(&self.config.extensions_dir), &policy,
        )?;
        let part_path = self.download_verified_archive(&verified, cancel, &on_progress).await?;
        let installed = self.stage_and_commit_verified_archive_with_policy(
            &verified, &part_path, &policy,
        )?;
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
        let policy = self.config.install_policy.clone().with_allow_local_force_reinstall(false);
        enforce_install_policy(manifest, Some(&self.config.extensions_dir), &policy)?;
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
                    reason: format!("insecure HTTP mirror blocked: {url}"),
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
                    .try_download_from_mirror(verified, url, mirror_index, &part_path, cancel, on_progress)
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

    async fn try_download_from_mirror(
        &self,
        verified: &VerifiedExtensionManifest,
        url: &str,
        mirror_index: usize,
        part_path: &Path,
        cancel: &DownloadCancelToken,
        on_progress: &(impl Fn(DownloadProgress) + Send + Sync),
    ) -> Result<(), ExtensionError> {
        let manifest = verified.manifest();
        let mut existing_len = fs::metadata(part_path).map(|m| m.len()).unwrap_or(0);
        if existing_len > manifest.archive_size_bytes {
            let _ = fs::remove_file(part_path);
            existing_len = 0;
        }
        let mut request = self.client.get(url);
        if existing_len > 0 {
            request = request.header(RANGE, format!("bytes={existing_len}-"));
        }
        let mut response = request.send().await.map_err(|err| ExtensionError::Download {
            id: manifest.id.clone(),
            reason: format!("mirror `{url}` request failed: {err}"),
        })?;
        let status = response.status();
        let mut file = match status {
            StatusCode::RANGE_NOT_SATISFIABLE => {
                if existing_len == manifest.archive_size_bytes {
                    verify_archive_sha256_for_id(
                        &manifest.id,
                        part_path,
                        &manifest.archive_sha256,
                        manifest.archive_size_bytes,
                    )?;
                    return Ok(());
                }
                let _ = fs::remove_file(part_path);
                return Err(ExtensionError::Download {
                    id: manifest.id.clone(),
                    reason: format!("mirror `{url}` returned 416 with partial length {existing_len}"),
                });
            }
            StatusCode::PARTIAL_CONTENT => {
                let valid_range = response
                    .headers()
                    .get(CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v.starts_with(&format!("bytes {existing_len}-")));
                if !valid_range && existing_len > 0 {
                    existing_len = 0;
                    OpenOptions::new()
                        .create(true)
                        .write(true)
                        .truncate(true)
                        .open(part_path)
                        .map_err(|err| io_err(part_path, err))?
                } else {
                    OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(part_path)
                        .map_err(|err| io_err(part_path, err))?
                }
            }
            StatusCode::OK => {
                existing_len = 0;
                OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .open(part_path)
                    .map_err(|err| io_err(part_path, err))?
            }
            _ => {
                return Err(ExtensionError::Download {
                    id: manifest.id.clone(),
                    reason: format!("mirror `{url}` returned HTTP {status}"),
                });
            }
        };
        self.stream_response_to_file(
            manifest,
            url,
            mirror_index,
            existing_len,
            &mut response,
            &mut file,
            cancel,
            on_progress,
        )
        .await?;
        verify_archive_sha256_for_id(
            &manifest.id,
            part_path,
            &manifest.archive_sha256,
            manifest.archive_size_bytes,
        )?;
        Ok(())
    }
}

impl ExtensionDownloader {
    #[allow(clippy::too_many_arguments)]
    async fn stream_response_to_file(
        &self,
        manifest: &crate::verify::SignedExtensionManifest,
        url: &str,
        mirror_index: usize,
        initial_offset: u64,
        response: &mut reqwest::Response,
        file: &mut File,
        cancel: &DownloadCancelToken,
        on_progress: &(impl Fn(DownloadProgress) + Send + Sync),
    ) -> Result<(), ExtensionError> {
        let mut downloaded = initial_offset;
        self.last_downloaded_bytes
            .store(downloaded, Ordering::SeqCst);
        while let Some(chunk) = response.chunk().await.map_err(|err| ExtensionError::Download {
            id: manifest.id.clone(),
            reason: format!("stream read failed from `{url}`: {err}"),
        })? {
            if cancel.is_cancelled() {
                return Err(ExtensionError::Cancelled {
                    id: manifest.id.clone(),
                });
            }
            file.write_all(&chunk).map_err(|err| io_err("download.part", err))?;
            downloaded = downloaded.saturating_add(chunk.len() as u64);
            self.last_downloaded_bytes
                .store(downloaded, Ordering::SeqCst);
            on_progress(DownloadProgress {
                url: url.to_owned(),
                mirror_index,
                downloaded_bytes: downloaded,
                total_bytes: Some(manifest.archive_size_bytes),
            });
        }
        file.flush().map_err(|err| io_err("download.part", err))?;
        file.sync_all().map_err(|err| io_err("download.part", err))?;
        Ok(())
    }

    fn is_url_allowed(&self, url: &str) -> bool {
        if url.starts_with("https://") {
            return true;
        }
        if !url.starts_with("http://") {
            return false;
        }
        if self.config.allow_insecure_http {
            return true;
        }
        let rest = url.strip_prefix("http://").unwrap_or("");
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        let host = if let Some(after_bracket) = authority.strip_prefix('[') {
            after_bracket.split(']').next().unwrap_or("")
        } else {
            authority.split(':').next().unwrap_or("")
        };
        matches!(host, "127.0.0.1" | "localhost" | "::1")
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

        let staging_dir = versions_dir.join(format!("{}.staging", manifest.version));
        let final_dir = versions_dir.join(&manifest.version);
        if staging_dir.exists() {
            remove_path_with_backoff(&staging_dir)?;
        }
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
                reason: format!("entry_binary `{}` missing from archive", manifest.entry_binary),
            });
        }
        if let Err(err) = verify_entry_binary_integrity(&staging_dir, manifest) {
            let _ = remove_path_with_backoff(&staging_dir);
            return Err(err);
        }
        let manifest_out = staging_dir.join("manifest.json");
        let sig_out = staging_dir.join("manifest.json.sig");
        fs::write(&manifest_out, verified.raw_manifest()).map_err(|e| io_err(&manifest_out, e))?;
        fs::write(&sig_out, verified.raw_signature()).map_err(|e| io_err(&sig_out, e))?;

        atomic_swap_dir(&staging_dir, &final_dir, &manifest.id)?;
        write_file_atomic(&ext_root.join("manifest.json"), verified.raw_manifest(), &manifest.id)?;
        write_file_atomic(&ext_root.join("manifest.json.sig"), verified.raw_signature(), &manifest.id)?;
        Ok(InstalledExtension {
            id: manifest.id.clone(),
            version: manifest.version.clone(),
            entry_binary_path: final_dir.join(&manifest.entry_binary),
            version_dir: final_dir,
            archive_sha256: manifest.archive_sha256.to_ascii_lowercase(),
        })
    }
}

fn build_http_client(config: &DownloadConfig) -> Result<Client, ExtensionError> {
    let mut builder = Client::builder().timeout(config.timeout);
    match &config.proxy {
        ProxyConfig::Env => {
            if let Some(url) = non_empty_env("HTTPS_PROXY").or_else(|| non_empty_env("https_proxy"))
            {
                let proxy = Proxy::https(&url).map_err(|err| ExtensionError::Download {
                    id: "http-client".to_owned(),
                    reason: format!("invalid HTTPS_PROXY `{url}`: {err}"),
                })?;
                builder = builder.proxy(proxy);
            }
            if let Some(url) = non_empty_env("HTTP_PROXY").or_else(|| non_empty_env("http_proxy")) {
                let proxy = Proxy::http(&url).map_err(|err| ExtensionError::Download {
                    id: "http-client".to_owned(),
                    reason: format!("invalid HTTP_PROXY `{url}`: {err}"),
                })?;
                builder = builder.proxy(proxy);
            }
        }
        ProxyConfig::Custom(url) => {
            let proxy = Proxy::all(url).map_err(|err| ExtensionError::Download {
                id: "http-client".to_owned(),
                reason: format!("invalid custom proxy `{url}`: {err}"),
            })?;
            builder = builder.proxy(proxy);
        }
        ProxyConfig::None => {
            builder = builder.no_proxy();
        }
    }
    builder.build().map_err(|err| ExtensionError::Download {
        id: "http-client".to_owned(),
        reason: format!("failed to construct HTTP client: {err}"),
    })
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}
