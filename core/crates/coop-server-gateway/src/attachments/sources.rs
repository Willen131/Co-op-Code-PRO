//! Resolve authenticated resources again on each HTTP open. A grant never stores a file handle.
use super::*;
use crate::mobile_files_fs::file_identity_from_open_file;
use crate::static_assets::infer_mime_type;
use rusqlite::OptionalExtension;
use sha2::{Digest, Sha256};
use std::io::{Read, Seek};

pub(super) enum Source {
    Workspace {
        thread: String,
        path: String,
        media: bool,
        download: bool,
    },
    Draft {
        cwd: String,
        path: String,
    },
    Favicon {
        cwd: String,
    },
    Tool {
        thread: String,
        item: String,
        index: usize,
    },
}

pub(super) enum Content {
    File(fs::File),
    Image(Vec<u8>),
}

pub(super) struct Asset {
    pub content: Content,
    pub size: u64,
    pub revision: String,
    pub name: String,
    pub mime: &'static str,
    pub source_path: Option<String>,
}

pub(super) enum FileAccess {
    Local,
    Managed,
}

impl Asset {
    pub fn file(
        file: fs::File,
        path: &Path,
        mime: &'static str,
        access: FileAccess,
    ) -> Result<Self, GatewayError> {
        let meta = file.metadata().map_err(storage_error)?;
        let identity = file_identity_from_open_file(path, &file, &meta)?;
        if !meta.is_file() || (matches!(access, FileAccess::Managed) && identity.nlink != 1) {
            return Err(missing());
        }
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(invalid)?;
        let mut hash = Sha256::new();
        hash.update(path.as_os_str().as_encoded_bytes());
        hash.update([0]);
        hash.update(identity.revision());
        Ok(Self {
            content: Content::File(file),
            size: identity.size,
            revision: format!("{:x}", hash.finalize()),
            name: name.to_owned(),
            mime,
            source_path: None,
        })
    }
}

pub(super) fn failure(tag: &str, resource: &Value) -> GatewayError {
    GatewayError::RpcFailure {
        error: json!({"_tag":tag,"resource":resource}),
    }
}

pub(super) fn preview_mime(path: &Path) -> Option<&'static str> {
    // Keep these literal extensions aligned with hostPreviewMimeTypeFromExtension.
    let mime = match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "zip" => return Some("application/zip"),
        "jar" => return Some("application/java-archive"),
        "tar" => return Some("application/x-tar"),
        "gz" | "tgz" => return Some("application/gzip"),
        "sqlite" | "sqlite3" | "db" => return Some("application/vnd.sqlite3"),
        "docx" => {
            return Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document");
        }
        "xlsx" => return Some("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
        "pptx" => {
            return Some(
                "application/vnd.openxmlformats-officedocument.presentationml.presentation",
            );
        }
        "odt" => return Some("application/vnd.oasis.opendocument.text"),
        "ods" => return Some("application/vnd.oasis.opendocument.spreadsheet"),
        "odp" => return Some("application/vnd.oasis.opendocument.presentation"),
        "rtf" => return Some("application/rtf"),
        "epub" => return Some("application/epub+zip"),
        "ipynb" => return Some("application/x-ipynb+json"),
        "bmp" => "image/bmp",
        "heic" => "image/heic",
        "heif" => "image/heif",
        "tiff" | "tif" => "image/tiff",
        "icns" => "image/icns",
        "oga" | "opus" => "audio/ogg",
        "aac" => "audio/aac",
        "aiff" => "audio/aiff",
        "weba" | "webm-audio" => "audio/webm",
        "avi" => "video/x-msvideo",
        "m4v" => "video/mp4",
        "mkv" => "video/x-matroska",
        "ogv" => "video/ogg",
        _ => infer_mime_type(path.file_name()?.to_str()?),
    };
    (mime.starts_with("image/")
        || mime.starts_with("font/")
        || mime.starts_with("video/")
        || mime.starts_with("audio/")
        || mime == "application/pdf"
        || mime.starts_with("text/html"))
    .then_some(mime)
}

// Metadata can recognize extensionless files. Never sniff executable content.
fn signature_mime(file: &mut fs::File) -> Result<Option<&'static str>, GatewayError> {
    let mut header = [0; 16];
    let n = file.read(&mut header).map_err(storage_error)?;
    file.rewind().map_err(storage_error)?;
    let bytes = &header[..n];
    Ok(if bytes.starts_with(b"%PDF-") {
        Some("application/pdf")
    } else if bytes.starts_with(b"PK\x03\x04") {
        Some("application/zip")
    } else if bytes.starts_with(b"SQLite format 3\0") {
        Some("application/vnd.sqlite3")
    } else {
        let mime = crate::mobile_files_fs::sniff_file_mime(bytes);
        mime.starts_with("image/").then_some(mime)
    })
}

fn favicon_path(path: &str) -> bool {
    matches!(
        preview_mime(Path::new(path)),
        Some(
            "image/avif"
                | "image/gif"
                | "image/icns"
                | "image/x-icon"
                | "image/jpeg"
                | "image/png"
                | "image/svg+xml"
                | "image/webp"
        )
    )
}

impl Source {
    pub fn parse(resource: &Value) -> Result<Self, GatewayError> {
        let field = |key: &str| {
            resource[key]
                .as_str()
                .filter(|s| valid_text(s, 1024))
                .map(String::from)
                .ok_or_else(invalid)
        };
        match resource["_tag"].as_str() {
            Some("workspace-file" | "media-file") => {
                let media = resource["_tag"] == "media-file";
                if resource
                    .get("hostOnly")
                    .is_some_and(|v| !media || v != true)
                    || resource
                        .get("disposition")
                        .is_some_and(|v| !media || v != "attachment")
                {
                    return Err(invalid());
                }
                Ok(Self::Workspace {
                    thread: field("threadId")?,
                    path: field("path")?,
                    media,
                    download: resource["disposition"] == "attachment",
                })
            }
            Some("draft-workspace-file") => Ok(Self::Draft {
                cwd: field("cwd")?,
                path: field("path")?,
            }),
            Some("project-favicon") => {
                if resource.get("path").is_some() && !favicon_path(&field("path")?) {
                    return Err(invalid());
                }
                Ok(Self::Favicon { cwd: field("cwd")? })
            }
            Some("tool-output-image") => Ok(Self::Tool {
                thread: field("threadId")?,
                item: field("itemId")?,
                index: resource["index"]
                    .as_u64()
                    .filter(|n| *n < 8)
                    .ok_or_else(invalid)? as usize,
            }),
            _ => Err(invalid()),
        }
    }

    pub fn open(
        &self,
        db: &SqliteKernel,
        resource: &Value,
        files: Option<&crate::MobileFilesService>,
    ) -> Result<Asset, GatewayError> {
        let favicon = matches!(self, Self::Favicon { .. });
        let not_found = || {
            failure(
                if favicon {
                    "AssetProjectFaviconNotFoundError"
                } else {
                    "AssetWorkspaceAssetNotFoundError"
                },
                resource,
            )
        };
        let bad_path = || failure("AssetWorkspacePathValidationError", resource);
        let (cwd, path) = match self {
            Self::Tool {
                thread,
                item,
                index,
            } => {
                if let Some(files) = files {
                    mobile::thread_cwd(db, files, thread, None).ok_or_else(not_found)?;
                }
                return images::tool_image(db, thread, item, *index).ok_or_else(not_found);
            }
            Self::Workspace { thread, path, .. } if files.is_some() => {
                let root = files
                    .and_then(|files| mobile::thread_cwd(db, files, thread, None))
                    .ok_or_else(not_found)?;
                (root, path.clone())
            }
            Self::Workspace { thread, path, .. } => {
                let root = db.read(|conn| Ok(conn.query_row(
                    "SELECT COALESCE(NULLIF(json_extract(t.payload_json,'$.worktreePath'),''),p.workspace_root)
                     FROM orchestration_v2_projection_threads t
                     JOIN projection_projects p ON t.project_id=p.project_id
                     WHERE t.thread_id=?1 AND t.deleted_at IS NULL AND p.deleted_at IS NULL",
                    [thread], |row| row.get::<_, String>(0),
                ).optional()?)).map_err(storage_error)?
                    .ok_or_else(|| failure("AssetWorkspaceContextNotFoundError", resource))?;
                (root, path.clone())
            }
            Self::Draft { cwd, path } => (cwd.clone(), path.clone()),
            Self::Favicon { cwd } => {
                // Never use the client's cache hint as a path.
                let icon = db
                    .read(|conn| {
                        Ok(conn.query_row(
                    "SELECT favicon_path FROM projection_projects WHERE workspace_root=?1
                     AND deleted_at IS NULL AND favicon_path IS NOT NULL LIMIT 1",
                    [cwd], |row| row.get::<_, String>(0),
                ).optional()?)
                    })
                    .map_err(storage_error)?
                    .filter(|s| valid_text(s, 1024) && favicon_path(s))
                    .ok_or_else(not_found)?;
                (cwd.clone(), icon)
            }
        };
        let confined = favicon || matches!(self, Self::Workspace { media: false, .. });
        if files.is_some()
            && (!Path::new(&cwd).is_absolute()
                || [&cwd, &path].iter().any(|s| {
                    Path::new(s)
                        .components()
                        .any(|c| c == std::path::Component::ParentDir)
                }))
        {
            return Err(not_found());
        }
        let root = crate::workspace_files::expand(&cwd).map_err(|_| bad_path())?;
        let target = crate::workspace_files::expand(&path).map_err(|_| bad_path())?;
        if !root.is_absolute()
            || (confined
                && (target
                    .components()
                    .any(|part| part == std::path::Component::ParentDir)
                    || (target.is_absolute() && !target.starts_with(&root))))
        {
            return Err(bad_path());
        }
        let (mut file, actual) = if let Some(files) = files {
            if matches!(self, Self::Draft { .. } | Self::Favicon { .. }) {
                files
                    .verify_asset_directory(&root)
                    .map_err(|_| not_found())?;
            }
            files
                .open_asset(&root.join(&target))
                .map_err(|_| not_found())?
        } else {
            crate::workspace_files::open_local_asset(db, &cwd, &path).map_err(|err| match err {
                GatewayError::NotFound { .. } if !favicon => GatewayError::RpcFailure {
                    error: json!({
                        "_tag":"AssetWorkspaceAssetNotFoundError",
                        "resource":resource,
                        "checkedPath":root.join(&target)
                    }),
                },
                GatewayError::NotFound { .. } => not_found(),
                GatewayError::BadRequest { .. } | GatewayError::Forbidden { .. } => bad_path(),
                other => other,
            })?
        };
        if (confined && !crate::workspace_roots::path_within(&actual, &root))
            || preview_mime(&actual) != preview_mime(&target)
        {
            return Err(bad_path());
        }
        let mime = match preview_mime(&actual) {
            Some(mime) => Some(mime),
            None if matches!(self, Self::Workspace { download: true, .. }) => {
                Some("application/octet-stream")
            }
            None if actual.extension().is_none() => signature_mime(&mut file)?,
            None => None,
        }
        .filter(|s| {
            !confined
                || s.starts_with("image/")
                || s.starts_with("text/html")
                || *s == "application/pdf"
        })
        .ok_or_else(|| failure("AssetPreviewTypeValidationError", resource))?;
        let access = if favicon || files.is_some() {
            FileAccess::Managed
        } else {
            FileAccess::Local
        };
        let mut asset = Asset::file(file, &actual, mime, access).map_err(|_| not_found())?;
        if !favicon {
            asset.source_path = crate::workspace_roots::strip_verbatim(&actual)
                .to_str()
                .filter(|s| valid_text(s, 1024))
                .map(str::to_owned);
        }
        Ok(asset)
    }
}
