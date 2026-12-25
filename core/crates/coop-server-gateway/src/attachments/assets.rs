//! Issue expiring attachment URLs and serve validated files and byte ranges.
use super::*;
use crate::static_assets::{RangeOutcome, infer_mime_type, parse_range_header};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct AssetClaims {
    version: u8,
    kind: String,
    attachment_id: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    download: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    file_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mime_type: Option<String>,
    expires_at: u64,
}

fn encoded_name(name: &str) -> String {
    let mut out = String::new();
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_~.".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn preview_mime(path: &Path) -> Option<&'static str> {
    let mime = infer_mime_type(path.file_name()?.to_str()?);
    (mime.starts_with("image/")
        || mime.starts_with("video/")
        || mime.starts_with("audio/")
        || mime == "application/pdf"
        || mime.starts_with("text/html"))
    .then_some(mime)
}

impl AttachmentStore {
    pub fn create_asset_url(&self, payload: &Value) -> Result<Value, GatewayError> {
        let resource = &payload["resource"];
        if resource["_tag"] != "attachment" {
            return Err(invalid());
        }
        let id = resource["attachmentId"].as_str().ok_or_else(invalid)?;
        let (_, suffix) = parse_id(id).ok_or_else(invalid)?;
        let path = self.locate(id).ok_or_else(missing)?;
        let name = match resource.get("fileName") {
            Some(v) => Some(
                v.as_str()
                    .filter(|s| valid_text(s, 255) && !matches!(*s, "." | ".."))
                    .ok_or_else(invalid)?
                    .to_owned(),
            ),
            None => None,
        };
        let display = name.as_deref().unwrap_or(
            path.file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(invalid)?,
        );
        let encoded = encoded_name(display);
        let preview = preview_mime(&path);
        let inline =
            resource["disposition"] == "inline" || preview.is_some_and(|m| m.starts_with("video/"));
        let download = suffix.is_some() && !(inline && preview.is_some());
        let mut expires_at = now_ms() + 3_600_000;
        let mime_type = if download {
            None
        } else {
            preview.map(|m| m.split(';').next().unwrap_or(m).to_owned())
        };
        if mime_type.as_deref() == Some("text/html") {
            expires_at = expires_at.div_ceil(1_800_000) * 1_800_000;
        }
        let token = self.signer.sign(&AssetClaims {
            version: 1,
            kind: "attachment".into(),
            attachment_id: id.to_owned(),
            download,
            file_name: name,
            mime_type,
            expires_at,
        })?;
        let url = format!("{ASSET_PREFIX}/{token}/{encoded}");
        if url.len() > 4096 {
            return Err(invalid());
        }
        Ok(json!({"relativeUrl":url,"expiresAt":expires_at}))
    }

    async fn read_asset(&self, path: &str, method: Method, headers: HeaderMap) -> Option<Response> {
        let (token, _) = path.split_once('/')?;
        if token.len() > 4096 {
            return None;
        }
        let claims: AssetClaims = self.signer.verify_and_decode(token).ok()?;
        if claims.version != 1 || claims.kind != "attachment" || claims.expires_at <= now_ms() {
            return None;
        }
        let path = self.locate(&claims.attachment_id)?;
        let file = open_regular(&path).ok()?;
        let size = usize::try_from(file.metadata().ok()?.len()).ok()?;
        let mut file = tokio::fs::File::from_std(file);
        let mime = preview_mime(&path)
            .filter(|_| !claims.download)
            .unwrap_or("application/octet-stream");
        let mut response = Response::builder()
            .header(header::CONTENT_TYPE, mime)
            .header(header::CACHE_CONTROL, "private, no-store")
            .header(
                header::CONTENT_SECURITY_POLICY,
                if mime.starts_with("text/html") {
                    "sandbox allow-scripts allow-downloads"
                } else {
                    "sandbox; default-src 'none'; style-src 'unsafe-inline'"
                },
            )
            .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
            .header(header::ACCEPT_RANGES, "bytes");
        if claims.download || mime == "application/octet-stream" {
            let name = claims
                .file_name
                .as_deref()
                .unwrap_or(path.file_name()?.to_str()?);
            response = response.header(
                header::CONTENT_DISPOSITION,
                format!("attachment; filename*=UTF-8''{}", encoded_name(name)),
            );
        }
        let range = headers
            .get(header::RANGE)
            .and_then(|s| s.to_str().ok())
            .filter(|_| method == Method::GET && !headers.contains_key(header::IF_RANGE))
            .map_or(RangeOutcome::Full, |s| parse_range_header(s, size));
        let (len, body) = match range {
            RangeOutcome::Unsatisfiable => {
                return response
                    .status(StatusCode::RANGE_NOT_SATISFIABLE)
                    .header(header::CONTENT_RANGE, format!("bytes */{size}"))
                    .body(Body::empty())
                    .ok();
            }
            RangeOutcome::Partial(r) => {
                let len = r.end - r.start + 1;
                response = response.status(StatusCode::PARTIAL_CONTENT).header(
                    header::CONTENT_RANGE,
                    format!("bytes {}-{}/{size}", r.start, r.end),
                );
                file.seek(io::SeekFrom::Start(r.start as u64)).await.ok()?;
                let body = if method == Method::HEAD {
                    Body::empty()
                } else {
                    let reader = file.take(len as u64);
                    Body::from_stream(tokio_util::io::ReaderStream::with_capacity(reader, 64 * 1024))
                };
                (len, body)
            }
            RangeOutcome::Full => (
                size,
                if method == Method::HEAD {
                    Body::empty()
                } else {
                    Body::new(reqwest::Body::from(file))
                },
            ),
        };
        response.header(header::CONTENT_LENGTH, len).body(body).ok()
    }
}

pub async fn attachment_asset(
    State(store): State<Arc<AttachmentStore>>,
    method: Method,
    AxumPath(path): AxumPath<String>,
    headers: HeaderMap,
) -> Response {
    store
        .read_asset(&path, method, headers)
        .await
        .unwrap_or_else(|| (StatusCode::NOT_FOUND, "Not Found").into_response())
}
