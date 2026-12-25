//! @layer L3
//! @purpose Desktop extension manager: signed manifest verification, resumable mirror download and hot-swap
//! @invariants Desktop-only: linked by `coop-desktop` alone and never by a `coop-server*` crate
//! @public-surface ExtensionError, verify, downloader, hotswap

pub mod archive;
pub mod downloader;
pub mod hotswap;
pub use coop_preview_protocol::{
    ExtensionError, installed_binary, installed_binary_with_verifier, policy, verify,
};
pub mod trash_cleanup;


use std::path::PathBuf;

pub use downloader::{
    DEFAULT_RELEASE_BASE_URL, DEFAULT_REMOTE_MANIFEST_SIG_URL, DEFAULT_REMOTE_MANIFEST_URL,
    DEFAULT_WINDOWS_ARCHIVE_URL, DownloadCancelToken, DownloadConfig, DownloadProgress,
    ExtensionDownloader, InstalledExtension, ProxyConfig, default_remote_manifest_urls,
    extract_tar_zst_safely,
};
pub use hotswap::{
    BrowserEngineBackend, BrowserEngineKind, CookieSnapshot, EngineSnapshot, HotSwapController,
    HotSwapOutcome, SidecarProcessHandle, SwapPhase, TabSnapshot, UninstallReport,
};
pub use policy::{
    CURRENT_HOST_VERSION, HOST_EXT_PROTOCOL_VERSION, InstallPolicy, InstalledManifestRecord,
    enforce_install_policy, read_installed_manifest_record, validate_installed_extension_manifest,
    validate_installed_extension_manifest_with_verifier,
};
pub use trash_cleanup::{
    TRASH_BACKOFF_MS, TRASH_PREFIX, atomic_swap_dir, atomic_trash_and_remove_dir,
    remove_path_with_backoff, sweep_leftover_trash,
};
pub use verify::{
    DEFAULT_EXTENSION_RELEASE_PUBKEY, EMBEDDED_BROWSER_CEF_ID, ManifestVerifier,
    SignedExtensionManifest, VerifiedExtensionManifest, verify_archive_sha256,
    verify_entry_binary_integrity, verify_manifest_signature,
};

pub(crate) fn io_err(path: impl Into<PathBuf>, source: std::io::Error) -> ExtensionError {
    ExtensionError::Io { path: path.into(), source }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_signature_error_names_the_extension() {
        let error = ExtensionError::InvalidSignature { id: "embedded-browser-cef".to_owned() };
        assert_eq!(error.to_string(), "extension `embedded-browser-cef` manifest signature is invalid");
        assert!(format!("{error:?}").contains("InvalidSignature"));
    }

    #[test]
    fn default_release_urls_target_official_github_v020_release() {
        assert_eq!(
            DEFAULT_REMOTE_MANIFEST_URL,
            "https://github.com/Willen131/Co-op-Code-PRO/releases/download/v0.2.0/manifest.json"
        );
        assert_eq!(
            DEFAULT_REMOTE_MANIFEST_SIG_URL,
            "https://github.com/Willen131/Co-op-Code-PRO/releases/download/v0.2.0/manifest.json.sig"
        );
        assert_eq!(
            DEFAULT_WINDOWS_ARCHIVE_URL,
            "https://github.com/Willen131/Co-op-Code-PRO/releases/download/v0.2.0/embedded-browser-win-x64.tar.zst"
        );
    }
}
