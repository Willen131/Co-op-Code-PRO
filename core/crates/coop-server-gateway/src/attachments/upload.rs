//! Stream authorized uploads to temporary files and compare retries before publication.
use super::*;
use axum::body::HttpBody;
use sha2::{Digest, Sha256};
use std::{future::poll_fn, pin::Pin};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufWriter};

struct Part(PathBuf);

impl Drop for Part {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

impl Part {
    fn create(path: &Path) -> io::Result<(Self, tokio::fs::File)> {
        let part = path.with_added_extension(format!("{}.part", uuid()));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&part)?;
        Ok((Self(part), tokio::fs::File::from_std(file)))
    }
}

async fn identical(path: &Path, size: u64, digest: Sha256) -> io::Result<bool> {
    let file = open_regular(path)?;
    if file.metadata()?.len() != size {
        return Ok(false);
    }
    let mut file = tokio::fs::File::from_std(file).take(size + 1);
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(hash.finalize() == digest.finalize())
}

async fn store_body(
    store: &AttachmentStore,
    path: &Path,
    size: u64,
    mut body: Body,
) -> io::Result<Response> {
    store.check_root()?;
    let conflict = || (StatusCode::CONFLICT, "Attachment already uploaded.").into_response();
    // A retry must still consume and hash the stream, even when lengths match.
    let mut staging = match fs::symlink_metadata(path) {
        Ok(meta) if !meta.is_file() || meta.len() != size => return Ok(conflict()),
        Ok(_) => None,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let (part, file) = Part::create(path)?;
            Some((part, BufWriter::with_capacity(64 * 1024, file)))
        }
        Err(e) => return Err(e),
    };
    let mut hash = Sha256::new();
    let mut received = 0u64;
    while let Some(frame) = poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await {
        let Ok(frame) = frame else {
            return Ok((StatusCode::BAD_REQUEST, "Failed to read upload.").into_response());
        };
        let Ok(bytes) = frame.into_data() else {
            continue;
        };
        received = received.saturating_add(bytes.len() as u64);
        if received > size {
            break;
        }
        hash.update(&bytes);
        if let Some((_, file)) = &mut staging {
            file.write_all(&bytes).await?;
        }
    }
    if received != size {
        return Ok((
            StatusCode::BAD_REQUEST,
            format!("Body was {received} bytes, expected {size}."),
        )
            .into_response());
    }
    if let Some((part, mut file)) = staging {
        file.flush().await?;
        drop(file);
        store.check_root()?;
        match fs::hard_link(&part.0, path) {
            Ok(()) => return Ok(StatusCode::NO_CONTENT.into_response()),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    if !identical(path, size, hash).await? {
        return Ok(conflict());
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

pub async fn attachment_upload(
    State(store): State<Arc<AttachmentStore>>,
    AxumPath(token): AxumPath<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    gateway_upload(store, token, headers, body, None).await
}

pub(crate) async fn gateway_upload(
    store: Arc<AttachmentStore>,
    token: String,
    headers: HeaderMap,
    body: Body,
    gateway: Option<&Arc<crate::GatewayState>>,
) -> Response {
    let Some((claims, path)) = store.validate_upload(&token) else {
        return (StatusCode::NOT_FOUND, "Not Found").into_response();
    };
    let size = claims.input.size_bytes;
    if headers
        .get_all(header::CONTENT_LENGTH)
        .iter()
        .any(|v| v.to_str().ok().and_then(|s| s.parse::<u64>().ok()) != Some(size))
    {
        return (
            StatusCode::BAD_REQUEST,
            "Content-Length must match the upload size.",
        )
            .into_response();
    }
    with_mobile_grant(gateway, claims.mobile_session, None, async {
        let Ok(_permit) = store.permits.acquire().await else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        if claims.expires_at <= now_ms() {
            return StatusCode::NOT_FOUND.into_response();
        }
        store_body(&store, &path, size, body)
            .await
            .unwrap_or_else(|_| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Failed to persist upload.",
                )
                    .into_response()
            })
    })
    .await
}
