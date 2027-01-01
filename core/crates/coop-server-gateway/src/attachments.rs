//! Immutable uploads and signed, expiring access to individual assets.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{
    Router,
    body::Body,
    extract::{Path as AxumPath, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use coop_server_runtime::ServerSecretStore;
use coop_sqlite::SqliteKernel;
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use crate::{
    GatewayError,
    auth::{AuthenticatedSession, HmacPayloadSigner},
};

mod assets;
mod claim;
mod images;
mod mobile;
mod sources;
mod upload;
pub use assets::attachment_asset;
pub(crate) use assets::gateway_asset;
pub(crate) use claim::ClaimedAttachments;
pub use upload::attachment_upload;
pub(crate) use upload::gateway_upload;

#[cfg(test)]
mod tests;

const IMAGE_LIMIT: u64 = 10 * 1024 * 1024;
pub(crate) const FILE_LIMIT: u64 = 50 * 1024 * 1024;
const IMAGE_EXTENSIONS: &[&str] = &[
    "avif", "bmp", "gif", "heic", "heif", "ico", "jpeg", "jpg", "png", "svg", "tiff", "webp", "bin",
];
const UPLOAD_PREFIX: &str = "/api/attachments/upload";
const ASSET_PREFIX: &str = "/api/assets";

pub struct AttachmentStore {
    dir: PathBuf,
    signer: HmacPayloadSigner,
    permits: Semaphore,
    grants: assets::Grants,
    inspections: Arc<Semaphore>,
    #[cfg(test)]
    pub(crate) resolve_calls: std::sync::atomic::AtomicUsize,
}

pub(crate) async fn create_asset_url(
    store: &Arc<AttachmentStore>,
    db: &Arc<SqliteKernel>,
    files: Option<&Arc<crate::MobileFilesService>>,
    session: &AuthenticatedSession,
    payload: &Value,
) -> Result<Value, GatewayError> {
    crate::rpc_permissions::authorize("assets.createUrl", payload, session)?;
    let expiry = session.expires_at.saturating_mul(1000).max(0) as u64;
    if expiry <= now_ms() {
        return Err(GatewayError::Unauthorized {
            reason: "session expired".into(),
        });
    }
    let permit = store
        .inspections
        .clone()
        .acquire_owned()
        .await
        .map_err(storage_error)?;
    let store = Arc::clone(store);
    let db = Arc::clone(db);
    let mobile = if session.is_mobile_access {
        let files = files.ok_or_else(|| GatewayError::Forbidden {
            reason: "mobile file access unavailable".into(),
        })?;
        files.refresh_asset_roots().await?;
        Some((session.session_id.clone(), Arc::clone(files)))
    } else {
        None
    };
    let resource = payload["resource"].clone();
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let phone = mobile.is_some();
        match store.mint(&db, &resource, expiry, mobile) {
            // Do not echo an attachment ID, checked path, or the outcome of
            // owner lookup. Keep the wire error identical for missing assets.
            Err(
                GatewayError::RpcFailure { .. }
                | GatewayError::BadRequest { .. }
                | GatewayError::NotFound { .. }
                | GatewayError::Forbidden { .. },
            ) if phone => Err(crate::rpc_permissions::rpc_error(
                "assets.createUrl",
                GatewayError::Forbidden {
                    reason: "Mobile asset unavailable".into(),
                },
            )),
            result => result,
        }
    })
    .await
    .map_err(storage_error)?
}

// A paired host must never fall back to the public static directory or
// accept a desktop grant, including when the forwarded login is wrong.
pub(crate) fn mobile_asset_request(state: &crate::GatewayState, headers: &HeaderMap) -> bool {
    let paired = headers
        .get(header::HOST)
        .and_then(|host| host.to_str().ok())
        .and_then(|host| crate::origin_guard::parse_host_header(host).ok())
        .is_some_and(|host| {
            state
                .origin_guard
                .read()
                .paired_mobile_origin
                .as_deref()
                .and_then(|origin| origin.strip_prefix("https://"))
                == Some(host.as_str())
        });
    paired || state.auth.carries_mobile_session(headers)
}

// Signed URLs may be fetched without cookies. A phone-issued grant is only
// usable while the issuing session is active, even on a new HTTP connection.
async fn with_mobile_grant(
    gateway: Option<&Arc<crate::GatewayState>>,
    session_id: Option<String>,
    asset_expiry: Option<u64>,
    transfer: impl Future<Output = Response>,
) -> Response {
    let Some(id) = session_id else {
        return transfer.await;
    };
    let denied = || StatusCode::FORBIDDEN.into_response();
    let Some(state) = gateway else {
        return denied();
    };
    if !*state.mobile_enabled.read() {
        return denied();
    }
    let auth = state.auth.clone();
    let events = auth.subscribe_invalidation();
    let Ok(Ok(session)) = tokio::task::spawn_blocking(move || {
        auth.load_active_session_by_id(&id, crate::auth::unix_now_secs())
    })
    .await
    else {
        return denied();
    };
    if !session.is_mobile_access
        || session.is_mcp_client
        || (asset_expiry.is_some() && !session.has_scope("orchestration:read"))
    {
        return denied();
    }
    let Some(mut access) = crate::auth::SessionGuard::authorize(session, Some(state), events)
    else {
        return denied();
    };
    let response = tokio::select! {
        biased;
        () = access.invalidated() => return denied(),
        response = transfer => response,
    };
    if !access.active() {
        return denied();
    }
    match asset_expiry {
        Some(expiry) if response.status().is_success() => {
            mobile::guard_body(response, access, expiry)
        }
        _ => response,
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn uuid() -> String {
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = format!("{:032x}", u128::from_be_bytes(bytes));
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

fn valid_extension(ext: &str) -> bool {
    (1..=10).contains(&ext.len())
        && ext.bytes().all(|b| b.is_ascii_alphanumeric())
        && !ext.eq_ignore_ascii_case("part")
}

// The optional suffix follows a UUID. Thread segments themselves may contain hyphens.
fn parse_id(id: &str) -> Option<(&str, Option<&str>)> {
    if id.len() > 128 || !id.is_ascii() {
        return None;
    }
    let parse = |s: &str| {
        let (prefix, uuid) = s.split_at_checked(s.len().checked_sub(36)?)?;
        let segment = prefix.strip_suffix('-')?;
        if !(1..=80).contains(&segment.len())
            || segment.split('-').any(|word| {
                word.is_empty() || !word.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            })
        {
            return None;
        }
        uuid.bytes()
            .enumerate()
            .all(|(i, b)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    b == b'-'
                } else {
                    b.is_ascii_hexdigit()
                }
            })
            .then_some(segment.len())
    };
    if let Some(length) = parse(id) {
        return Some((&id[..length], None));
    }
    let (base, ext) = id.rsplit_once('-')?;
    let length = parse(base)?;
    valid_extension(ext).then_some((&id[..length], Some(ext)))
}

fn valid_text(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.trim() == s
        && s.encode_utf16().count() <= max
        && !s.chars().any(char::is_control)
}

fn invalid() -> GatewayError {
    GatewayError::BadRequest {
        reason: "Invalid attachment parameters.".into(),
    }
}

fn missing() -> GatewayError {
    GatewayError::NotFound {
        reason: "Attachment not found.".into(),
    }
}

fn storage_error(_: impl std::fmt::Display) -> GatewayError {
    GatewayError::Internal {
        reason: "Attachment storage failed.".into(),
    }
}

#[derive(Deserialize, Serialize, Default, PartialEq)]
#[serde(rename_all = "lowercase")]
enum UploadType {
    #[default]
    Image,
    File,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct UploadInput {
    #[serde(default, rename = "type")]
    ty: UploadType,
    name: String,
    mime_type: String,
    size_bytes: u64,
}

impl UploadInput {
    fn extension(&self) -> Option<&str> {
        if !valid_text(&self.mime_type, 100) || self.size_bytes == 0 {
            return None;
        }
        let lower_mime = self.mime_type.to_ascii_lowercase();
        match self.ty {
            UploadType::Image if self.size_bytes <= IMAGE_LIMIT => match lower_mime.as_str() {
                "image/png" => Some("png"),
                "image/jpeg" | "image/jpg" => Some("jpg"),
                "image/avif" => Some("avif"),
                "image/bmp" => Some("bmp"),
                "image/heic" => Some("heic"),
                "image/heif" => Some("heif"),
                "image/tiff" => Some("tiff"),
                "image/webp" => Some("webp"),
                "image/gif" => Some("gif"),
                _ => None,
            },
            UploadType::File if self.size_bytes <= FILE_LIMIT => {
                let name = self.name.rsplit(['/', '\\']).next()?;
                Some(
                    name.rsplit_once('.')
                        .filter(|(stem, ext)| !stem.is_empty() && valid_extension(ext))
                        .map_or("bin", |(_, ext)| ext),
                )
            }
            _ => None,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct UploadClaims {
    version: u8,
    kind: String,
    #[serde(flatten)]
    input: UploadInput,
    attachment_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mobile_session: Option<String>,
    expires_at: u64,
}

impl AttachmentStore {
    pub fn open(home_dir: &Path) -> Result<Self, GatewayError> {
        let data = home_dir.join("userdata");
        let secrets = ServerSecretStore::new(data.join("secrets")).map_err(storage_error)?;
        Self::new(data.join("attachments"), &secrets)
    }

    pub fn new(dir: impl Into<PathBuf>, secrets: &ServerSecretStore) -> Result<Self, GatewayError> {
        let dir = dir.into();
        fs::create_dir_all(&dir).map_err(storage_error)?;
        if !fs::symlink_metadata(&dir).map_err(storage_error)?.is_dir() {
            return Err(invalid());
        }
        let key = secrets
            .get_or_create_random("asset-access-signing-key", 32)
            .map_err(storage_error)?;
        Ok(Self {
            dir: dir.canonicalize().map_err(storage_error)?,
            signer: HmacPayloadSigner::new(key.expose_secret().to_vec())?,
            permits: Semaphore::new(8),
            grants: Default::default(),
            inspections: Arc::new(Semaphore::new(8)),
            #[cfg(test)]
            resolve_calls: Default::default(),
        })
    }

    pub fn router(self: Arc<Self>) -> Router {
        Router::new()
            .route(
                "/api/attachments/upload/{token}",
                post(attachment_upload).put(attachment_upload),
            )
            .route("/api/assets/{*path}", get(attachment_asset))
            .with_state(self)
    }

    pub fn create_upload_url(&self, payload: &Value) -> Result<Value, GatewayError> {
        self.mint_upload(payload, None)
    }

    pub(crate) fn mint_upload(
        &self,
        payload: &Value,
        session: Option<&AuthenticatedSession>,
    ) -> Result<Value, GatewayError> {
        let mobile_session = session
            .filter(|s| s.is_mobile_access)
            .map(|s| s.session_id.clone());
        let mut input: UploadInput =
            serde_json::from_value(payload.clone()).map_err(|_| invalid())?;
        if !valid_text(&input.name, 255) {
            return Err(invalid());
        }
        if input.ty == UploadType::File
            && input
                .mime_type
                .split(';')
                .next()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("image/svg+xml"))
            && !input.name.to_ascii_lowercase().ends_with(".svg")
        {
            input.name.push_str(".svg");
        }
        let extension = input.extension().ok_or_else(invalid)?.to_ascii_lowercase();
        let mut id = format!("pending-{}", uuid());
        if input.ty == UploadType::File {
            id.push('-');
            id.push_str(&extension);
        }
        let claims = UploadClaims {
            version: 1,
            kind: "attachment-upload".into(),
            input,
            attachment_id: id,
            mobile_session,
            expires_at: now_ms() + 600_000,
        };
        let token = self.signer.sign(&claims)?;
        Ok(
            json!({"attachmentId":claims.attachment_id,"relativeUrl":format!("{UPLOAD_PREFIX}/{token}"),"expiresAt":claims.expires_at}),
        )
    }

    fn validate_upload(&self, token: &str) -> Option<(UploadClaims, PathBuf)> {
        if token.len() > 4096 {
            return None;
        }
        let claims: UploadClaims = self.signer.verify_and_decode(token).ok()?;
        let (segment, suffix) = parse_id(&claims.attachment_id)?;
        let ext = claims.input.extension()?.to_ascii_lowercase();
        let expected = (claims.input.ty == UploadType::File).then_some(ext.as_str());
        if claims.version != 1
            || claims.kind != "attachment-upload"
            || claims.expires_at <= now_ms()
            || segment != "pending"
            || suffix != expected
            || !valid_text(&claims.input.name, 259)
        {
            return None;
        }
        let path = self.dir.join(format!("{}.{ext}", claims.attachment_id));
        Some((claims, path))
    }

    fn check_root(&self) -> io::Result<()> {
        if self.dir.canonicalize()? != self.dir {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }

    pub(crate) fn locate(&self, id: &str) -> Option<PathBuf> {
        let (_, suffix) = parse_id(id)?;
        self.check_root().ok()?;
        let extensions = match &suffix {
            Some(ext) => std::slice::from_ref(ext),
            None => IMAGE_EXTENSIONS,
        };
        extensions
            .iter()
            .map(|ext| self.dir.join(format!("{id}.{}", ext.to_ascii_lowercase())))
            .find(|p| {
                fs::symlink_metadata(p).is_ok_and(|m| m.is_file())
                    && p.canonicalize().is_ok_and(|actual| actual == *p)
            })
    }

    pub fn delete_pending(&self, id: &str) -> Result<(), GatewayError> {
        if !matches!(parse_id(id), Some(("pending", _))) {
            return Ok(());
        }
        if let Some(path) = self.locate(id) {
            for file in [&path, &path.with_added_extension("txt")] {
                match fs::remove_file(file) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(storage_error(e)),
                }
            }
        }
        Ok(())
    }

    pub fn delete(&self, payload: &Value) -> Result<Value, GatewayError> {
        let id = payload["attachmentId"]
            .as_str()
            .filter(|s| valid_text(s, 256))
            .ok_or_else(invalid)?;
        self.delete_pending(id)?;
        Ok(Value::Null)
    }
}

// Open one verified regular file and retain its handle through hashing or serving.
fn open_regular(path: &Path) -> io::Result<fs::File> {
    if !fs::symlink_metadata(path)?.is_file() || path.canonicalize()? != path {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let file = crate::mobile_files_fs::open_nofollow(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(file)
}
