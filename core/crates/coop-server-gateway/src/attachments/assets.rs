//! Expiring, single-resource grants. Keep host paths and projection identifiers out of URLs.
use super::*;
use crate::static_assets::{RangeOutcome, parse_range_header};
use parking_lot::Mutex;
use sources::{Asset, Content, Source, failure, preview_mime};
use std::{collections::BTreeMap, sync::Weak};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

const TTL_MS: u64 = 3_600_000;
const MAX_GRANTS: usize = 8192;

pub(super) struct Grant {
    source: Source,
    db: Weak<SqliteKernel>,
}

pub(super) type Grants = Mutex<BTreeMap<(u64, String), Arc<Grant>>>;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct AssetClaims {
    version: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mobile_session: Option<String>,
    kind: String,
    #[serde(default)]
    attachment_id: Option<String>,
    #[serde(default)]
    grant_id: Option<String>,
    #[serde(default)]
    download: bool,
    file_name: Option<String>,
    revision: Option<String>,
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

impl AttachmentStore {
    fn attachment(
        &self,
        id: &str,
        mobile: Option<(&SqliteKernel, &crate::MobileFilesService)>,
    ) -> Option<Asset> {
        if let Some((db, files)) = mobile
            && !mobile::allows_attachment(db, files, id)
        {
            return None;
        }
        let path = self.locate(id)?;
        let file = if mobile.is_some() {
            crate::mobile_files_fs::open_regular_nofollow(&path).ok()?.0
        } else {
            open_regular(&path).ok()?
        };
        let mime = preview_mime(&path).unwrap_or("application/octet-stream");
        Asset::file(file, &path, mime, sources::FileAccess::Managed).ok()
    }

    // Retained for local callers and legacy v1 attachment links.
    pub fn create_asset_url(&self, payload: &Value) -> Result<Value, GatewayError> {
        self.mint_attachment(&payload["resource"], now_ms() + TTL_MS, None, None)
    }

    fn mint_attachment(
        &self,
        resource: &Value,
        expires_at: u64,
        mobile_session: Option<String>,
        access: Option<(&SqliteKernel, &crate::MobileFilesService)>,
    ) -> Result<Value, GatewayError> {
        if resource["_tag"] != "attachment"
            || resource
                .get("disposition")
                .is_some_and(|v| v != "attachment" && v != "inline")
            || resource
                .get("mimeType")
                .is_some_and(|v| !v.as_str().is_some_and(|s| valid_text(s, 100)))
            || resource.get("renderIntent").is_some_and(|v| v != "mcp-app")
        {
            return Err(invalid());
        }
        let id = resource["attachmentId"]
            .as_str()
            .filter(|s| valid_text(s, 256))
            .ok_or_else(invalid)?;
        let mut asset = self
            .attachment(id, access)
            .ok_or_else(|| failure("AssetAttachmentNotFoundError", resource))?;
        let name = resource
            .get("fileName")
            .map(|v| {
                v.as_str()
                    .filter(|s| {
                        valid_text(s, 255) && !matches!(*s, "." | "..") && !s.contains(['/', '\\'])
                    })
                    .map(str::to_owned)
                    .ok_or_else(invalid)
            })
            .transpose()?;
        let image_upload = matches!(parse_id(id), Some((_, None)));
        let inline = resource["disposition"] == "inline"
            || (image_upload && resource.get("disposition").is_none());
        let claims = AssetClaims {
            version: 1,
            kind: "attachment".into(),
            mobile_session,
            attachment_id: Some(id.to_owned()),
            grant_id: Some(uuid()),
            download: !inline || asset.mime == "application/octet-stream",
            file_name: name,
            expires_at,
            revision: Some(asset.revision.clone()),
        };
        self.signed_result(&claims, &mut asset)
    }

    pub(super) fn mint(
        &self,
        db: &Arc<SqliteKernel>,
        resource: &Value,
        expiry: u64,
        mobile: Option<(String, Arc<crate::MobileFilesService>)>,
    ) -> Result<Value, GatewayError> {
        let (mobile_session, files) = mobile.unzip();
        let expires_at = expiry.min(now_ms() + TTL_MS);
        if resource["_tag"] == "attachment" {
            return self.mint_attachment(
                resource,
                expires_at,
                mobile_session,
                files.as_deref().map(|f| (db.as_ref(), f)),
            );
        }
        let source = Source::parse(resource)?;
        let mut asset = source.open(db, resource, files.as_deref())?;
        let id = uuid();
        let claims = AssetClaims {
            version: 1,
            kind: "asset".into(),
            mobile_session,
            grant_id: Some(id.clone()),
            attachment_id: None,
            download: resource["disposition"] == "attachment",
            file_name: None,
            expires_at,
            revision: Some(asset.revision.clone()),
        };
        let result = self.signed_result(&claims, &mut asset)?;
        let mut grants = self.grants.lock();
        let now = now_ms();
        while grants
            .first_key_value()
            .is_some_and(|((expiry, _), _)| *expiry <= now)
        {
            grants.pop_first();
        }
        if grants.len() >= MAX_GRANTS {
            return Err(GatewayError::RateLimited {
                reason: "too many active asset URLs".into(),
            });
        }
        grants.insert(
            (expires_at, id),
            Arc::new(Grant {
                source,
                db: Arc::downgrade(db),
            }),
        );
        Ok(result)
    }

    fn signed_result(
        &self,
        claims: &AssetClaims,
        asset: &mut Asset,
    ) -> Result<Value, GatewayError> {
        let token = self.signer.sign(claims)?;
        let name = claims.file_name.as_deref().unwrap_or(&asset.name);
        let url = format!("{ASSET_PREFIX}/{token}/{}", encoded_name(name));
        if url.len() > 4096 {
            return Err(invalid());
        }
        let mut result =
            json!({"relativeUrl":url,"expiresAt":claims.expires_at,"fileRevision":asset.revision});
        if let Some(path) = &asset.source_path {
            result["sourcePath"] = json!(path);
        }
        if let Some(dimensions) = images::dimensions(asset) {
            result["imageDimensions"] = dimensions;
        }
        if claims.expires_at <= now_ms() {
            return Err(GatewayError::Unauthorized {
                reason: "session expired during asset inspection".into(),
            });
        }
        Ok(result)
    }

    fn verify_url<'a>(&self, path: &'a str) -> Option<(&'a str, AssetClaims)> {
        let (token, name) = path.split_once('/')?;
        if path.len() > 4096
            || name.is_empty()
            || name.contains(['/', '\\'])
            || matches!(name, "." | "..")
        {
            return None;
        }
        let claims: AssetClaims = self.signer.verify_and_decode(token).ok()?;
        if claims.version != 1 || claims.expires_at <= now_ms() {
            return None;
        }
        let valid = match claims.kind.as_str() {
            "attachment" => {
                claims.attachment_id.as_deref().and_then(parse_id).is_some()
                    && (claims.mobile_session.is_none() || claims.revision.is_some())
            }
            "asset" => claims.grant_id.is_some() && claims.revision.is_some(),
            _ => false,
        };
        valid.then_some((name, claims))
    }

    fn resolve(
        &self,
        name: &str,
        claims: &AssetClaims,
        gateway: Option<&crate::GatewayState>,
    ) -> Option<Asset> {
        #[cfg(test)]
        self.resolve_calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if claims.expires_at <= now_ms() {
            return None;
        }
        let mobile = if claims.mobile_session.is_some() {
            let state = gateway?;
            if !*state.mobile_enabled.read() {
                return None;
            }
            Some((state.auth.sqlite.as_ref(), state.mobile_files.as_ref()))
        } else {
            None
        };
        let asset = match claims.kind.as_str() {
            "attachment" => self.attachment(claims.attachment_id.as_deref()?, mobile)?,
            "asset" => {
                let key = (claims.expires_at, claims.grant_id.clone()?);
                let grant = self.grants.lock().get(&key)?.clone();
                let db = grant.db.upgrade()?;
                grant
                    .source
                    .open(&db, &Value::Null, mobile.map(|(_, files)| files))
                    .ok()?
            }
            _ => return None,
        };
        // Legacy v1 attachment URLs have no revision and an arbitrary display segment.
        if let Some(revision) = &claims.revision {
            let display = claims.file_name.as_deref().unwrap_or(&asset.name);
            if revision != &asset.revision || name != display {
                return None;
            }
        }
        (claims.expires_at > now_ms()).then_some(asset)
    }
}

async fn serve(
    asset: Asset,
    claims: AssetClaims,
    method: Method,
    headers: HeaderMap,
) -> Option<Response> {
    let size = usize::try_from(asset.size).ok()?;
    // Only a desktop HTML preview may execute scripts, in an opaque origin.
    // Chromium's built-in PDF viewer needs an unsandboxed document.
    let csp = if claims.mobile_session.is_some()
        && (asset.mime.starts_with("text/html") || asset.mime.starts_with("image/svg+xml"))
    {
        "sandbox; default-src 'none'; script-src 'none'; style-src 'unsafe-inline'; img-src data:; base-uri 'none'; form-action 'none'"
    } else if asset.mime.starts_with("text/html") {
        "sandbox allow-scripts allow-downloads; default-src 'none'; script-src 'unsafe-inline' blob:; style-src 'unsafe-inline'; img-src data: blob:; media-src data: blob:; font-src data:; base-uri 'none'; form-action 'none'"
    } else if asset.mime == "application/pdf" {
        "default-src 'none'; base-uri 'none'; form-action 'none'"
    } else {
        "sandbox; default-src 'none'; style-src 'unsafe-inline'; img-src data:"
    };
    let mut response = Response::builder()
        .header(header::CONTENT_TYPE, asset.mime)
        .header(header::CACHE_CONTROL, "private, no-store")
        .header(header::CONTENT_SECURITY_POLICY, csp)
        .header(header::REFERRER_POLICY, "no-referrer")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::ACCEPT_RANGES, "bytes");
    if claims.download || asset.mime == "application/octet-stream" {
        let name = claims.file_name.as_deref().unwrap_or(&asset.name);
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
    let (offset, len) = match range {
        RangeOutcome::Unsatisfiable => {
            return response
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{size}"))
                .body(Body::empty())
                .ok();
        }
        RangeOutcome::Partial(r) => {
            response = response.status(StatusCode::PARTIAL_CONTENT).header(
                header::CONTENT_RANGE,
                format!("bytes {}-{}/{size}", r.start, r.end),
            );
            (r.start, r.end - r.start + 1)
        }
        RangeOutcome::Full => (0, size),
    };
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        match asset.content {
            Content::File(file) => {
                let mut file = tokio::fs::File::from_std(file);
                if offset > 0 {
                    file.seek(io::SeekFrom::Start(offset as u64)).await.ok()?;
                }
                Body::from_stream(tokio_util::io::ReaderStream::with_capacity(
                    file.take(len as u64),
                    64 * 1024,
                ))
            }
            Content::Image(data) => {
                Body::from(axum::body::Bytes::from(data).slice(offset..offset + len))
            }
        }
    };
    response.header(header::CONTENT_LENGTH, len).body(body).ok()
}

pub async fn attachment_asset(
    State(store): State<Arc<AttachmentStore>>,
    method: Method,
    AxumPath(path): AxumPath<String>,
    headers: HeaderMap,
) -> Response {
    gateway_asset(store, method, path, headers, None).await
}

pub(crate) async fn gateway_asset(
    store: Arc<AttachmentStore>,
    method: Method,
    path: String,
    headers: HeaderMap,
    request: Option<(&Arc<crate::GatewayState>, &axum::http::Extensions)>,
) -> Response {
    use crate::origin_guard::{MobileRequestClass, classify_mobile_request};
    use axum::extract::ConnectInfo;
    use std::net::SocketAddr;

    let not_found = || (StatusCode::NOT_FOUND, "Not Found").into_response();
    let Some((name, claims)) = store.verify_url(&path) else {
        return not_found();
    };
    let gateway = request.map(|(state, _)| state);
    if let Some((state, extensions)) = request {
        if claims.mobile_session.is_some() {
            let cfg = state.origin_guard.read();
            let phone_transport = extensions
                .get::<ConnectInfo<SocketAddr>>()
                .is_some_and(|peer| {
                    classify_mobile_request(peer.0.ip(), &headers, &cfg)
                        == Ok(MobileRequestClass::Mobile)
                });
            // Same-origin <img> and media GETs commonly omit Origin. They
            // still need the full paired HTTPS transport and a signed grant.
            let wrong_origin = headers
                .get_all(header::ORIGIN)
                .iter()
                .any(|value| value.to_str().ok() != cfg.paired_mobile_origin.as_deref());
            if !*state.mobile_enabled.read()
                || !phone_transport
                || wrong_origin
                || headers
                    .get("sec-fetch-site")
                    .is_some_and(|site| site != "same-origin" && site != "none")
            {
                return StatusCode::FORBIDDEN.into_response();
            }
        } else if mobile_asset_request(state, &headers) {
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    let session = claims.mobile_session.clone();
    let expiry = claims.expires_at;
    with_mobile_grant(gateway, session, Some(expiry), async {
        let Ok(permit) = store.inspections.clone().acquire_owned().await else {
            return not_found();
        };
        if expiry <= now_ms() {
            return not_found();
        }
        if claims.mobile_session.is_some()
            && let Some(state) = gateway
            && state.mobile_files.refresh_asset_roots().await.is_err()
        {
            return not_found();
        }
        let state = gateway.cloned();
        let name = name.to_owned();
        let Ok(Some((asset, claims))) = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let asset = store.resolve(&name, &claims, state.as_deref())?;
            Some((asset, claims))
        })
        .await
        else {
            return not_found();
        };
        serve(asset, claims, method, headers)
            .await
            .unwrap_or_else(not_found)
    })
    .await
}
