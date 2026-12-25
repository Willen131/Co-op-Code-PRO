//! @layer L3
//! @purpose `/api/mobile/files` 256KiB..1MiB TOCTOU chunk streaming, symlink/hardlink rejection, and desktop mobile-access control
//! @invariants Caps concurrency at 6 reads, rejects symlinks/reparse points and `nlink != 1`, and checks `dev.ino.size.ctimeNs.mtimeNs` before and after every read
//! @public-surface MAX_CONCURRENT_SHARED_FILE_READS, MOBILE_FILE_READ_MAX_BYTES, MOBILE_FILE_DEFAULT_CHUNK_BYTES, MOBILE_FILES_BODY_CAP_BYTES, MobileFileRoot, MobileFilesConfig, MobileFileStat, MobileFileResponse, MobileFilesService, MobileAccessControlRequest, MobileAccessControlResponse, is_private_name, sniff_file_mime

use std::fs;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use axum::body::Bytes;
use coop_contracts::{
    MOBILE_FILE_CHUNK_MAX_BYTES, MOBILE_FILE_CHUNK_MIN_BYTES, MobileFileEntries, MobileFileEntry,
    MobileFileMode, MobileFileRequest, MobileLocatedFile,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

use crate::GatewayError;
pub use crate::mobile_files_fs::{is_private_name, sniff_file_mime};
use crate::mobile_files_fs::{
    is_reparse_or_symlink, open_regular_nofollow, verify_post_read_toctou,
};

pub const MAX_CONCURRENT_SHARED_FILE_READS: usize = 6;
pub const MOBILE_FILE_READ_MAX_BYTES: u64 = 16 * 1024 * 1024;
pub const MOBILE_FILE_DEFAULT_CHUNK_BYTES: u32 = 256 * 1024;
pub const MOBILE_FILES_BODY_CAP_BYTES: usize = 64 * 1024;
pub const MOBILE_FILE_LIST_MAX_SCAN: usize = 50_000;
pub const MOBILE_FILE_LIST_MAX_RETURN: usize = 10_000;

#[derive(Debug, Clone)]
pub struct MobileFileRoot {
    pub name: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct MobileFilesConfig {
    pub mode: MobileFileMode,
    pub roots: Vec<MobileFileRoot>,
    pub excluded_dirs: Vec<PathBuf>,
}

impl Default for MobileFilesConfig {
    fn default() -> Self {
        Self {
            mode: MobileFileMode::Project,
            roots: Vec::new(),
            excluded_dirs: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MobileFileStat {
    pub size: u64,
    pub revision: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MobileFileResponse {
    Json(serde_json::Value),
    Bytes {
        content_type: &'static str,
        bytes: Bytes,
        revision: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileAccessControlRequest {
    pub enabled: bool,
    #[serde(default)]
    pub file_mode: Option<MobileFileMode>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileAccessControlResponse {
    pub enabled: bool,
    pub origin: Option<String>,
    pub file_mode: MobileFileMode,
}





#[derive(Debug)]
struct CompiledMobileRoot {
    name: String,
    path: PathBuf,
    canonical: Option<PathBuf>,
}

#[derive(Debug)]
struct CompiledMobileConfig {
    mode: MobileFileMode,
    roots: Vec<CompiledMobileRoot>,
    excluded_dirs: Vec<PathBuf>,
}

impl CompiledMobileConfig {
    fn compile(cfg: MobileFilesConfig) -> Self {
        let roots = cfg
            .roots
            .into_iter()
            .map(|r| {
                let canonical = fs::canonicalize(&r.path).ok();
                CompiledMobileRoot {
                    name: r.name,
                    path: r.path,
                    canonical,
                }
            })
            .collect();
        let excluded_dirs = cfg
            .excluded_dirs
            .into_iter()
            .map(|d| fs::canonicalize(&d).unwrap_or(d))
            .collect();
        Self {
            mode: cfg.mode,
            roots,
            excluded_dirs,
        }
    }
}

pub struct MobileFilesService {
    pub(crate) control: tokio::sync::Mutex<Option<crate::http_desktop_handlers::MobileControl>>,
    connections: parking_lot::Mutex<std::collections::HashMap<String, std::sync::Weak<()>>>,
    config: parking_lot::RwLock<Arc<CompiledMobileConfig>>,
    read_semaphore: Arc<Semaphore>,
}

impl MobileFilesService {
    pub fn new(config: MobileFilesConfig) -> Self {
        Self {
            control: tokio::sync::Mutex::new(None),
            connections: Default::default(),
            config: parking_lot::RwLock::new(Arc::new(CompiledMobileConfig::compile(config))),
            read_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_SHARED_FILE_READS)),
        }
    }

    pub fn update_config(&self, config: MobileFilesConfig) {
        *self.config.write() = Arc::new(CompiledMobileConfig::compile(config));
    }

    pub fn mode(&self) -> MobileFileMode {
        self.config.read().mode
    }

    pub(crate) fn excluded_dirs(&self) -> Vec<PathBuf> {
        self.config.read().excluded_dirs.clone()
    }

    #[must_use = "hold the guard for the authenticated phone socket's lifetime"]
    pub fn track_mobile_session(&self, session_id: &str) -> Arc<()> {
        let mut connections = self.connections.lock();
        connections.retain(|_, guard| guard.strong_count() != 0);
        if let Some(guard) = connections.get(session_id).and_then(std::sync::Weak::upgrade) {
            return guard;
        }
        let guard = Arc::new(());
        connections.insert(session_id.to_owned(), Arc::downgrade(&guard));
        guard
    }

    pub(crate) fn mobile_connected(&self, session_id: &str) -> bool {
        self.connections.lock().get(session_id).is_some_and(|guard| guard.strong_count() != 0)
    }

    fn is_excluded(&self, candidate: &Path, excluded: &[PathBuf]) -> bool {
        excluded.iter().any(|dir| candidate.starts_with(dir))
    }

    fn config_snapshot(&self) -> Arc<CompiledMobileConfig> {
        Arc::clone(&self.config.read())
    }

    fn resolve_root(
        &self,
        cfg: &CompiledMobileConfig,
        root_name: Option<&str>,
    ) -> Result<(String, PathBuf), GatewayError> {
        let root = match root_name {
            Some(name) if !name.is_empty() => cfg.roots.iter().find(|r| r.name == name),
            _ => cfg.roots.first(),
        }
        .ok_or_else(|| GatewayError::NotFound {
            reason: String::from("shared file root not found"),
        })?;
        let root_meta = fs::symlink_metadata(&root.path).map_err(|_| GatewayError::NotFound {
            reason: String::from("shared root missing"),
        })?;
        if is_reparse_or_symlink(&root_meta) || !root_meta.is_dir() {
            return Err(GatewayError::NotFound {
                reason: String::from("shared root is not a real directory"),
            });
        }
        let canonical_root = match &root.canonical {
            Some(c) => c.clone(),
            None => fs::canonicalize(&root.path).map_err(|_| GatewayError::NotFound {
                reason: String::from("failed to canonicalize shared root"),
            })?,
        };
        Ok((root.name.clone(), canonical_root))
    }

    fn resolve_verified_path(
        &self,
        cfg: &CompiledMobileConfig,
        root_name: Option<&str>,
        rel_path: Option<&str>,
    ) -> Result<(PathBuf, PathBuf), GatewayError> {
        let (_, canonical_root) = self.resolve_root(cfg, root_name)?;
        let excluded = &cfg.excluded_dirs;
        let mut cursor = canonical_root.clone();
        if let Some(rel) = rel_path
            && !rel.is_empty()
        {
            if rel.contains('\0') || rel.contains('\\') || rel.starts_with('/') {
                return Err(GatewayError::BadRequest {
                    reason: String::from("invalid relative file path"),
                });
            }
            for segment in rel.split('/') {
                let normalized = segment.trim_end_matches(['.', ' ']);
                if normalized.is_empty()
                    || normalized == "."
                    || normalized == ".."
                    || normalized.contains('~')
                    || is_private_name(normalized)
                {
                    return Err(GatewayError::NotFound {
                        reason: String::from("blocked path segment"),
                    });
                }
                cursor.push(segment);
                let meta = fs::symlink_metadata(&cursor).map_err(|_| GatewayError::NotFound {
                    reason: String::from("path component not found"),
                })?;
                if is_reparse_or_symlink(&meta) {
                    return Err(GatewayError::NotFound {
                        reason: String::from("symlink or reparse point rejected"),
                    });
                }
            }
        }
        let canonical = fs::canonicalize(&cursor).map_err(|_| GatewayError::NotFound {
            reason: String::from("failed to canonicalize target path"),
        })?;
        if !canonical.starts_with(&canonical_root) || self.is_excluded(&canonical, excluded) {
            return Err(GatewayError::NotFound {
                reason: String::from("path escapes shared root or is excluded"),
            });
        }
        Ok((canonical_root, canonical))
    }

    fn handle_roots(&self) -> Result<MobileFileResponse, GatewayError> {
        let cfg = self.config.read();
        let entries = cfg
            .roots
            .iter()
            .map(|r| MobileFileEntry {
                name: r.name.clone(),
                directory: true,
            })
            .collect();
        let val = serde_json::to_value(MobileFileEntries { entries }).map_err(|e| {
            GatewayError::Internal {
                reason: e.to_string(),
            }
        })?;
        Ok(MobileFileResponse::Json(val))
    }

    fn handle_locate(&self, raw_path: &str) -> Result<MobileFileResponse, GatewayError> {
        let target = fs::canonicalize(Path::new(raw_path)).map_err(|_| GatewayError::NotFound {
            reason: String::from("locate target not found"),
        })?;
        let cfg = self.config_snapshot();
        if self.is_excluded(&target, &cfg.excluded_dirs) {
            return Err(GatewayError::NotFound {
                reason: String::from("locate target excluded"),
            });
        }
        let mut best: Option<(usize, String, PathBuf)> = None;
        for root in &cfg.roots {
            if let Some(canon_root) = root.canonical.as_ref()
                && target.starts_with(canon_root)
            {
                let len = canon_root.as_os_str().len();
                if best.as_ref().is_none_or(|(b_len, _, _)| len > *b_len) {
                    best = Some((len, root.name.clone(), canon_root.clone()));
                }
            }
        }
        let Some((_, root_name, canon_root)) = best else {
            return Err(GatewayError::NotFound {
                reason: String::from("path is outside all shared roots"),
            });
        };
        let rel = target
            .strip_prefix(&canon_root)
            .map_err(|_| GatewayError::NotFound {
                reason: String::from("failed to relativize located path"),
            })?;
        let mut parts = Vec::new();
        for comp in rel.components() {
            if let Component::Normal(seg) = comp {
                let s = seg.to_string_lossy();
                if is_private_name(&s) {
                    return Err(GatewayError::NotFound {
                        reason: String::from("located path contains private segment"),
                    });
                }
                parts.push(s.into_owned());
            }
        }
        let meta = fs::symlink_metadata(&target).map_err(|_| GatewayError::NotFound {
            reason: String::from("located target stat failed"),
        })?;
        if is_reparse_or_symlink(&meta) {
            return Err(GatewayError::NotFound {
                reason: String::from("symlink locate target rejected"),
            });
        }
        let located = MobileLocatedFile {
            root: root_name,
            path: parts.join("/"),
            directory: meta.is_dir(),
        };
        let val = serde_json::to_value(located).map_err(|e| GatewayError::Internal {
            reason: e.to_string(),
        })?;
        Ok(MobileFileResponse::Json(val))
    }

    fn handle_list(
        &self,
        root_name: Option<&str>,
        rel_path: Option<&str>,
    ) -> Result<MobileFileResponse, GatewayError> {
        let cfg = self.config_snapshot();
        let (_, dir_path) = self.resolve_verified_path(&cfg, root_name, rel_path)?;
        let read_dir = fs::read_dir(&dir_path).map_err(|_| GatewayError::NotFound {
            reason: String::from("directory not readable"),
        })?;
        let mut entries = Vec::new();
        for (scanned, item) in read_dir.enumerate() {
            if scanned >= MOBILE_FILE_LIST_MAX_SCAN || entries.len() >= MOBILE_FILE_LIST_MAX_RETURN {
                break;
            }
            let Ok(entry) = item else { continue };
            let file_name = entry.file_name();
            let name = file_name.to_string_lossy();
            if is_private_name(&name) {
                continue;
            }
            let entry_path = dir_path.join(&file_name);
            let Ok(meta) = fs::symlink_metadata(&entry_path) else { continue };
            if is_reparse_or_symlink(&meta) {
                continue;
            }
            let is_dir = meta.is_dir();
            if (!is_dir && !meta.is_file()) || self.is_excluded(&entry_path, &cfg.excluded_dirs) {
                continue;
            }
            entries.push(MobileFileEntry { name: name.into_owned(), directory: is_dir });
        }
        entries.sort_by(|a, b| b.directory.cmp(&a.directory).then_with(|| a.name.cmp(&b.name)));
        let val = serde_json::to_value(MobileFileEntries { entries }).map_err(|e| {
            GatewayError::Internal {
                reason: e.to_string(),
            }
        })?;
        Ok(MobileFileResponse::Json(val))
    }

    fn handle_stat(
        &self,
        root_name: Option<&str>,
        rel_path: Option<&str>,
    ) -> Result<MobileFileResponse, GatewayError> {
        let cfg = self.config_snapshot();
        let (_, file_path) = self.resolve_verified_path(&cfg, root_name, rel_path)?;
        let (_file, id) = open_regular_nofollow(&file_path)?;
        let stat = MobileFileStat {
            size: id.size,
            revision: id.revision(),
        };
        let val = serde_json::to_value(stat).map_err(|e| GatewayError::Internal {
            reason: e.to_string(),
        })?;
        Ok(MobileFileResponse::Json(val))
    }

    fn handle_read_sync(
        &self,
        root_name: Option<&str>,
        rel_path: Option<&str>,
    ) -> Result<MobileFileResponse, GatewayError> {
        let cfg = self.config_snapshot();
        let (canon_root, file_path) = self.resolve_verified_path(&cfg, root_name, rel_path)?;
        let (mut file, before_id) = open_regular_nofollow(&file_path)?;
        if before_id.size > MOBILE_FILE_READ_MAX_BYTES {
            return Err(GatewayError::PayloadTooLarge {
                max_bytes: usize::try_from(MOBILE_FILE_READ_MAX_BYTES).unwrap_or(usize::MAX),
            });
        }
        let mut buf = Vec::with_capacity(usize::try_from(before_id.size).unwrap_or(0));
        file.read_to_end(&mut buf).map_err(|_| GatewayError::NotFound {
            reason: String::from("failed to read shared file"),
        })?;
        verify_post_read_toctou(&canon_root, &file_path, &file, &before_id)?;
        let content_type = sniff_file_mime(&buf);
        Ok(MobileFileResponse::Bytes {
            content_type,
            bytes: Bytes::from(buf),
            revision: before_id.revision(),
        })
    }

    pub fn read_chunk_with_hook<F>(
        &self,
        root_name: Option<&str>,
        rel_path: Option<&str>,
        offset: u64,
        length: u32,
        expected_revision: &str,
        between_open_and_read: Option<F>,
    ) -> Result<MobileFileResponse, GatewayError>
    where
        F: FnOnce(&Path),
    {
        if !(MOBILE_FILE_CHUNK_MIN_BYTES..=MOBILE_FILE_CHUNK_MAX_BYTES).contains(&length) {
            return Err(GatewayError::BadRequest {
                reason: format!(
                    "chunk length must be within {MOBILE_FILE_CHUNK_MIN_BYTES}..={MOBILE_FILE_CHUNK_MAX_BYTES}"
                ),
            });
        }
        let cfg = self.config_snapshot();
        let (canon_root, file_path) = self.resolve_verified_path(&cfg, root_name, rel_path)?;
        let (mut file, before_id) = open_regular_nofollow(&file_path)?;
        if before_id.revision() != expected_revision || offset > before_id.size {
            return Err(GatewayError::NotFound {
                reason: String::from("file revision mismatch or offset out of range"),
            });
        }
        if let Some(hook) = between_open_and_read {
            hook(&file_path);
        }
        let remaining = before_id.size.saturating_sub(offset);
        let to_read = usize::try_from(remaining.min(u64::from(length))).unwrap_or(0);
        file.seek(SeekFrom::Start(offset))
            .map_err(|_| GatewayError::NotFound {
                reason: String::from("seek failed"),
            })?;
        let mut buf = vec![0u8; to_read];
        if to_read > 0 {
            file.read_exact(&mut buf).map_err(|_| GatewayError::NotFound {
                reason: String::from("chunk read failed (file shrank)"),
            })?;
        }
        verify_post_read_toctou(&canon_root, &file_path, &file, &before_id)?;
        Ok(MobileFileResponse::Bytes {
            content_type: "application/octet-stream",
            bytes: Bytes::from(buf),
            revision: before_id.revision(),
        })
    }
}

impl MobileFilesService {
    pub async fn handle_request(
        self: &Arc<Self>,
        req: MobileFileRequest,
    ) -> Result<MobileFileResponse, GatewayError> {
        req.validate().map_err(|e| GatewayError::BadRequest {
            reason: e.to_string(),
        })?;
        match req {
            MobileFileRequest::Roots { .. } => self.handle_roots(),
            MobileFileRequest::Locate { path } => {
                let svc = Arc::clone(self);
                tokio::task::spawn_blocking(move || svc.handle_locate(&path))
                    .await
                    .map_err(|e| GatewayError::Internal {
                        reason: format!("mobile file locate task failed: {e}"),
                    })?
            }
            MobileFileRequest::List { root, path } => {
                let svc = Arc::clone(self);
                tokio::task::spawn_blocking(move || {
                    svc.handle_list(root.as_deref(), path.as_deref())
                })
                .await
                .map_err(|e| GatewayError::Internal {
                    reason: format!("mobile file list task failed: {e}"),
                })?
            }
            MobileFileRequest::Stat { root, path } => {
                let svc = Arc::clone(self);
                tokio::task::spawn_blocking(move || {
                    svc.handle_stat(root.as_deref(), path.as_deref())
                })
                .await
                .map_err(|e| GatewayError::Internal {
                    reason: format!("mobile file stat task failed: {e}"),
                })?
            }
            MobileFileRequest::Read { root, path } => {
                let _permit = self
                    .read_semaphore
                    .clone()
                    .acquire_owned()
                    .await
                    .map_err(|_| GatewayError::ServiceUnavailable {
                        reason: String::from("shared file read limiter closed"),
                    })?;
                let svc = Arc::clone(self);
                tokio::task::spawn_blocking(move || {
                    svc.handle_read_sync(root.as_deref(), path.as_deref())
                })
                .await
                .map_err(|e| GatewayError::Internal {
                    reason: format!("mobile file read task failed: {e}"),
                })?
            }
            MobileFileRequest::Chunk {
                root,
                path,
                offset,
                length,
                revision,
            } => {
                let _permit = self
                    .read_semaphore
                    .clone()
                    .acquire_owned()
                    .await
                    .map_err(|_| GatewayError::ServiceUnavailable {
                        reason: String::from("shared file read limiter closed"),
                    })?;
                let svc = Arc::clone(self);
                tokio::task::spawn_blocking(move || {
                    svc.read_chunk_with_hook::<fn(&Path)>(
                        root.as_deref(),
                        path.as_deref(),
                        offset,
                        length,
                        &revision,
                        None,
                    )
                })
                .await
                .map_err(|e| GatewayError::Internal {
                    reason: format!("mobile file chunk task failed: {e}"),
                })?
            }
        }
    }
}
