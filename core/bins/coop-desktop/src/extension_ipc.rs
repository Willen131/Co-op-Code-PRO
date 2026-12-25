//! Online GitHub Release fetch and offline `.tar.zst` bundle import helpers for `DesktopIpcRouter`.

use std::path::Path;

use coop_extension_mgr::{
    DownloadCancelToken, DownloadConfig, ExtensionDownloader, InstallPolicy, ManifestVerifier,
    default_remote_manifest_urls,
};
use serde_json::Value;

use super::{IpcError, PREVIEW_GET_CONFIG_CHANNEL};

const DEFAULT_ARCHIVE_FILENAME: &str = if cfg!(windows) {
    "embedded-browser-win-x64.tar.zst"
} else {
    "embedded-browser-cef-linux-x86_64.tar.zst"
};

fn ext_ipc_err(error: impl ToString) -> IpcError {
    IpcError::Extension {
        channel: PREVIEW_GET_CONFIG_CHANNEL.into(),
        message: error.to_string(),
    }
}

pub(super) fn download_sidecar_blocking(
    extensions_dir: &Path,
    payload: &Value,
    cancel: DownloadCancelToken,
) -> Result<(), IpcError> {
    let (default_m, default_s) = default_remote_manifest_urls();
    let custom_m = payload.get("manifestUrl").and_then(Value::as_str);
    let manifest_url = custom_m.unwrap_or(&default_m).to_owned();
    let sig_url = match payload.get("sigUrl").and_then(Value::as_str) {
        Some(explicit) => explicit.to_owned(),
        None if custom_m.is_some() => format!("{manifest_url}.sig"),
        None => default_s,
    };
    let dir = extensions_dir.to_path_buf();
    let handle = std::thread::Builder::new()
        .name("coop-ext-download".into())
        .spawn(move || -> Result<(), String> {
            let verifier = ManifestVerifier::default_release().map_err(|e| e.to_string())?;
            let cfg = DownloadConfig::new(&dir);
            let downloader = ExtensionDownloader::new(cfg, verifier).map_err(|e| e.to_string())?;
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?;
            let res = rt.block_on(downloader.fetch_and_install_from_urls(
                &manifest_url,
                &sig_url,
                &cancel,
                |_| {},
            ));
            rt.shutdown_background();
            res.map(|_| ()).map_err(|e| e.to_string())
        })
        .map_err(ext_ipc_err)?;
    handle
        .join()
        .map_err(|_| ext_ipc_err("extension download worker panicked"))?
        .map_err(ext_ipc_err)
}

pub(super) fn pick_offline_bundle_path() -> Option<String> {
    crate::win32_dialogs::pick_files(
        0,
        Some("Select Co-op Code Offline Browser Engine Bundle"),
        &[("Zstandard Archive (*.tar.zst)", "*.tar.zst"), ("All Files (*.*)", "*.*")],
        false,
    )
    .into_iter()
    .next()
}

pub(super) fn import_offline_bundle_blocking(
    extensions_dir: &Path,
    payload: &Value,
) -> Result<bool, IpcError> {
    let picked;
    let archive_opt = match payload.get("archivePath").and_then(Value::as_str) {
        Some(path) if !path.trim().is_empty() => Some(path),
        _ if payload.get("bundleDir").and_then(Value::as_str).is_some() => None,
        _ => {
            picked = pick_offline_bundle_path();
            picked.as_deref()
        }
    };
    let (bundle_dir, archive_name) = if let Some(archive) = archive_opt {
        let path = Path::new(archive);
        let dir = path
            .parent()
            .ok_or_else(|| ext_ipc_err("archivePath has no parent"))?;
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| ext_ipc_err("invalid archivePath filename"))?;
        (dir.to_path_buf(), name.to_owned())
    } else if let Some(dir) = payload.get("bundleDir").and_then(Value::as_str) {
        let name = payload
            .get("archiveFilename")
            .and_then(Value::as_str)
            .unwrap_or(DEFAULT_ARCHIVE_FILENAME);
        (Path::new(dir).to_path_buf(), name.to_owned())
    } else {
        return Ok(false);
    };
    let force = payload.get("force").and_then(Value::as_bool).unwrap_or(false);
    let verifier = ManifestVerifier::default_release().map_err(ext_ipc_err)?;
    let policy = InstallPolicy::default().with_allow_local_force_reinstall(force);
    let cfg = DownloadConfig::new(extensions_dir).with_install_policy(policy.clone());
    let downloader = ExtensionDownloader::new(cfg, verifier).map_err(ext_ipc_err)?;
    downloader
        .import_offline_bundle_dir_with_policy(&bundle_dir, &archive_name, &policy)
        .map(|_| true)
        .map_err(ext_ipc_err)
}

pub(super) fn retry_preflight() -> Result<Value, IpcError> {
    use coop_preview_engine::preflight::{ProbeOptions, probe};
    let error = |message: String| IpcError::Host {
        channel: PREVIEW_GET_CONFIG_CHANNEL.into(),
        message,
    };
    let report = std::thread::Builder::new()
        .spawn(|| {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
            let report = rt.block_on(probe(ProbeOptions::default(), None, None));
            rt.shutdown_background();
            Ok::<_, std::io::Error>(report)
        })
        .map_err(|e| error(e.to_string()))?
        .join()
        .map_err(|_| error("preflight worker failed".into()))?
        .map_err(|e| error(e.to_string()))?;
    if report.timed_out {
        return Err(error("preflight timed out".into()));
    }
    Ok(Value::Array(
        report
            .diagnostics
            .iter()
            .map(|d| serde_json::json!({"scenario": format!("{:?}", d.scenario), "blocking": d.blocking}))
            .collect(),
    ))
}

struct ManagedHostEngineBackend {
    kind: coop_extension_mgr::BrowserEngineKind,
    snapshot: parking_lot::Mutex<coop_extension_mgr::EngineSnapshot>,
}

impl ManagedHostEngineBackend {
    fn new(kind: coop_extension_mgr::BrowserEngineKind) -> Self {
        Self { kind, snapshot: parking_lot::Mutex::default() }
    }
}

impl coop_extension_mgr::BrowserEngineBackend for ManagedHostEngineBackend {
    fn kind(&self) -> coop_extension_mgr::BrowserEngineKind { self.kind }
    fn snapshot(&self) -> Result<coop_extension_mgr::EngineSnapshot, coop_extension_mgr::ExtensionError> {
        Ok(self.snapshot.lock().clone())
    }
    fn drain(&self) -> Result<(), coop_extension_mgr::ExtensionError> { Ok(()) }
    fn start(&self) -> Result<(), coop_extension_mgr::ExtensionError> { Ok(()) }
    fn restore(&self, snap: &coop_extension_mgr::EngineSnapshot) -> Result<(), coop_extension_mgr::ExtensionError> {
        *self.snapshot.lock() = snap.clone();
        Ok(())
    }
    fn stop(&self) -> Result<(), coop_extension_mgr::ExtensionError> { Ok(()) }
}

pub fn build_host_hot_swap_controller(
    extensions_dir: std::path::PathBuf,
) -> std::sync::Arc<coop_extension_mgr::HotSwapController> {
    let sys = std::sync::Arc::new(ManagedHostEngineBackend::new(coop_extension_mgr::BrowserEngineKind::SystemWebView));
    let cef = std::sync::Arc::new(ManagedHostEngineBackend::new(coop_extension_mgr::BrowserEngineKind::CefSidecar));
    std::sync::Arc::new(coop_extension_mgr::HotSwapController::new(extensions_dir, sys, cef))
}
