//! Device-hub allowlisted HTTP/WS proxy and path classification.
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceHubRouteKind {
    ReadHttp,
    MutableHttp,
    ReadWs,
    OperateWs,
}

impl DeviceHubRouteKind {
    pub fn required_scope(self) -> &'static str {
        match self {
            Self::ReadHttp | Self::ReadWs => "orchestration:read",
            Self::MutableHttp | Self::OperateWs => "orchestration:operate",
        }
    }
}

/// Normalizes a `/api/device-hub/*` subpath and rejects `%2f`, `%5c`, `%00`, `..`, and NUL.
pub fn normalize_device_hub_path(raw: &str) -> Result<String, GatewayError> {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("%2f")
        || lower.contains("%5c")
        || lower.contains("%00")
        || raw.contains('\\')
        || raw.contains('\0')
    {
        return Err(GatewayError::Forbidden {
            reason: String::from("encoded separator or control byte rejected in device-hub path"),
        });
    }
    let trimmed = raw.strip_prefix('/').unwrap_or(raw);
    let mut parts = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty()
            || seg == "."
            || seg == ".."
            || !seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return Err(GatewayError::Forbidden {
                reason: String::from("invalid traversal segment in device-hub path"),
            });
        }
        parts.push(seg);
    }
    Ok(format!("/{}", parts.join("/")))
}

pub fn classify_device_hub_path(
    normalized: &str,
    method: &Method,
    is_ws_upgrade: bool,
) -> Result<DeviceHubRouteKind, GatewayError> {
    if is_ws_upgrade {
        return match normalized {
            "/api/devices/ws" => Ok(DeviceHubRouteKind::ReadWs),
            "/vendor/serve-sim/helper/ws" | "/vendor/serve-emu/ws" => {
                Ok(DeviceHubRouteKind::OperateWs)
            }
            _ => Err(GatewayError::Forbidden {
                reason: format!("device-hub websocket path `{normalized}` is not allowlisted"),
            }),
        };
    }
    let segs: Vec<&str> = normalized.trim_start_matches('/').split('/').collect();
    let is_read_method = matches!(*method, Method::GET | Method::HEAD);
    let path = segs.as_slice();
    let signal = matches!(
        path,
        [
            "vendor",
            "serve-sim",
            "helper",
            _,
            "webrtc",
            "offer" | "close"
        ] | ["vendor", "serve-emu", "webrtc", "offer" | "close"]
            | ["vendor", "serve-emu" | "serve-sim", "api", "screenshot"]
    );
    let tune = matches!(
        path,
        [
            "vendor",
            "serve-emu",
            "api",
            "stream-mode" | "stream-settings" | "fold"
        ]
    );
    let read = matches!(
        path,
        ["api", "devices"]
            | ["api", "devices", _, "screenshot" | "stream"]
            | ["vendor", "serve-sim" | "serve-emu", "api"]
            | ["vendor", "serve-sim", "api", "event-log"]
            | ["vendor", "serve-sim", "api", "event-log", "events"]
            | [
                "vendor",
                "serve-sim",
                "helper",
                _,
                "stream.mjpeg" | "stream.avcc" | "config" | "health" | "ax" | "foreground"
            ]
            | [
                "vendor",
                "serve-sim",
                "helper",
                _,
                "panel",
                "1" | "3",
                "stream.avcc"
            ]
            | ["vendor", "serve-sim", "appstate"]
            | ["vendor", "serve-emu", "health"]
            | ["vendor", "serve-emu", "api", "devices" | "accessibility"]
    );
    if (is_read_method && (read || tune))
        || (signal && (!is_read_method || !normalized.starts_with("/vendor/serve-emu/webrtc/")))
    {
        return Ok(DeviceHubRouteKind::ReadHttp);
    }
    if !is_read_method && tune {
        return Ok(DeviceHubRouteKind::MutableHttp);
    }
    Err(GatewayError::Forbidden {
        reason: format!("device-hub path `{normalized}` not allowed for {method}"),
    })
}

pub fn sanitize_device_hub_query(raw_query: Option<&str>) -> String {
    let Some(q) = raw_query else {
        return String::new();
    };
    let kept: Vec<&str> = q
        .split('&')
        .filter(|pair| !pair.is_empty())
        .filter(|pair| {
            let key = pair.split('=').next().unwrap_or("");
            !key.contains('%')
                && !["wsTicket", "hostId", "dpop"]
                    .iter()
                    .any(|k| key.eq_ignore_ascii_case(k))
        })
        .collect();
    if kept.is_empty() {
        String::new()
    } else {
        format!("?{}", kept.join("&"))
    }
}

pub struct DeviceHubProxy {
    pub auth: Arc<AuthService>,
    pub(crate) enabled: std::sync::OnceLock<tokio::sync::watch::Receiver<bool>>,
    pub upstream_origin: Option<String>,
    client: Option<reqwest::Client>,
    pub concurrency: Arc<Semaphore>,
}

impl DeviceHubProxy {
    pub fn new(auth: Arc<AuthService>, upstream_origin: Option<String>) -> Self {
        Self {
            auth,
            upstream_origin,
            enabled: Default::default(),
            client: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .ok(),
            concurrency: Arc::new(Semaphore::new(MAX_CONCURRENT_DEVICE_HUB_REQUESTS)),
        }
    }

    pub fn try_acquire(&self) -> Result<OwnedSemaphorePermit, GatewayError> {
        self.concurrency
            .clone()
            .try_acquire_owned()
            .map_err(|_| GatewayError::RateLimited {
                reason: String::from("device-hub proxy concurrency limit (32) reached"),
            })
    }

    pub async fn handle_http(&self, subpath: &str, req: Request<Body>) -> Response {
        let Ok(_permit) = self.try_acquire() else {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                "device-hub concurrency limit reached",
            )
                .into_response();
        };
        let normalized = match normalize_device_hub_path(subpath) {
            Ok(p) => p,
            Err(err) => return (StatusCode::FORBIDDEN, err.to_string()).into_response(),
        };
        let is_ws = req
            .headers()
            .get("upgrade")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|u| u.eq_ignore_ascii_case("websocket"));
        let kind = match classify_device_hub_path(&normalized, req.method(), is_ws) {
            Ok(k) => k,
            Err(err) => return (StatusCode::FORBIDDEN, err.to_string()).into_response(),
        };
        let Ok(Query(params)) =
            Query::<std::collections::HashMap<String, String>>::try_from_uri(req.uri())
        else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        if params.get("hostId").is_some_and(|id| id != "local") {
            return StatusCode::NOT_FOUND.into_response();
        }
        let events = self.auth.subscribe_invalidation();
        let session = match crate::preview::authenticate(
            &self.auth,
            req.headers(),
            &params,
            req.method().as_str(),
            req.uri().path(),
            kind.required_scope(),
        ) {
            Ok(s) => s,
            Err(resp) => return resp,
        };
        let gateway = req.extensions().get::<Arc<crate::GatewayState>>();
        let Some(mut access) = SessionGuard::authorize(session, gateway, events) else {
            return StatusCode::FORBIDDEN.into_response();
        };
        let method = req.method().clone();
        let query = sanitize_device_hub_query(req.uri().query());
        let Some(upstream) = self.upstream_origin.as_deref() else {
            let mut resp = (
                StatusCode::SERVICE_UNAVAILABLE,
                "device-hub upstream not configured",
            )
                .into_response();
            apply_device_hub_security_headers(resp.headers_mut());
            return resp;
        };
        let target_url = format!("{}{normalized}{query}", upstream.trim_end_matches('/'));
        let Some(mut enabled) = self.enabled.get().cloned() else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        if !*enabled.borrow_and_update() {
            return StatusCode::FORBIDDEN.into_response();
        }
        let ttl = access
            .session
            .expires_at
            .saturating_sub(unix_now_secs())
            .max(0) as u64;
        let mut revoked = Box::pin(async move {
            tokio::select! {
                _=tokio::time::timeout(Duration::from_secs(ttl), access.invalidated())=>{},
                _=enabled.changed()=>{}
            }
        });
        if is_ws {
            use tokio_tungstenite::tungstenite::client::IntoClientRequest;
            let Ok(ws) = WebSocketUpgrade::from_request(req, &()).await else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            let Ok(mut dial) = target_url
                .replacen("http://", "ws://", 1)
                .into_client_request()
            else {
                return StatusCode::BAD_GATEWAY.into_response();
            };
            let Ok(origin) = HeaderValue::from_str(upstream) else {
                return StatusCode::BAD_GATEWAY.into_response();
            };
            dial.headers_mut().insert(ORIGIN, origin);
            let connected = tokio::select! {
                biased;
                () = &mut revoked => return StatusCode::FORBIDDEN.into_response(),
                result = tokio::time::timeout(
                    Duration::from_secs(5),
                    tokio_tungstenite::connect_async(dial),
                ) => result,
            };
            let Ok(Ok((up, _))) = connected else {
                return StatusCode::BAD_GATEWAY.into_response();
            };
            return ws.on_upgrade(move |socket| async move {
                let _permit = _permit;
                tokio::select! {biased; _=revoked=>{},_=device_socket(socket,up)=>{}}
            });
        }
        let Some(client) = self.client.as_ref() else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        let mut forward = client.request(method, target_url);
        for (name, val) in req.headers() {
            if matches!(
                name.as_str(),
                "accept" | "content-type" | "range" | "if-none-match"
            ) {
                forward = forward.header(name, val);
            }
        }
        let Ok(body_bytes) = axum::body::to_bytes(req.into_body(), DEVICE_HUB_MAX_BODY_BYTES).await
        else {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                "device-hub body exceeds 1 MiB",
            )
                .into_response();
        };
        forward = forward.header(ORIGIN, upstream).body(body_bytes);
        let upstream_response = tokio::select! {
            biased;
            () = &mut revoked => return StatusCode::FORBIDDEN.into_response(),
            result = forward.send() => result,
        };
        match upstream_response {
            Ok(up) => {
                let status = up.status();
                let up_headers = up.headers().clone();
                let stream = up.bytes_stream().take_until(revoked).map(move |chunk| {
                    let _ = &_permit;
                    chunk
                });
                let mut resp = Response::new(Body::from_stream(stream));
                *resp.status_mut() = status;
                for (name, val) in &up_headers {
                    if !matches!(
                        name.as_str(),
                        "set-cookie" | "connection" | "transfer-encoding" | "location" | "upgrade"
                    ) {
                        resp.headers_mut().insert(name, val.clone());
                    }
                }
                apply_device_hub_security_headers(resp.headers_mut());
                resp
            }
            Err(_) => StatusCode::BAD_GATEWAY.into_response(),
        }
    }
}

async fn device_socket(
    socket: WebSocket,
    up: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) {
    use tokio_tungstenite::tungstenite::Message as Remote;
    let (mut local_tx, mut local_rx) = socket.split();
    let (mut remote_tx, mut remote_rx) = up.split();
    let send = async {
        while let Some(Ok(msg)) = local_rx.next().await {
            let outgoing = match msg {
                Message::Text(t) => Remote::Text(t.to_string().into()),
                Message::Binary(b) => Remote::Binary(b),
                Message::Close(_) => break,
                _ => continue,
            };
            if remote_tx.send(outgoing).await.is_err() {
                break;
            }
        }
    };
    let receive = async {
        while let Some(Ok(msg)) = remote_rx.next().await {
            let outgoing = match msg {
                Remote::Text(t) => Message::Text(t.to_string().into()),
                Remote::Binary(b) => Message::Binary(b),
                Remote::Close(_) => break,
                _ => continue,
            };
            if local_tx.send(outgoing).await.is_err() {
                break;
            }
        }
    };
    tokio::select! {_=send=>{},_=receive=>{}}
}

pub fn apply_device_hub_security_headers(headers: &mut HeaderMap) {
    headers.remove(SET_COOKIE);
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("no-store, no-transform"),
    );
    headers.insert(CONTENT_SECURITY_POLICY, HeaderValue::from_static("sandbox"));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
}

pub async fn handle_device_hub_proxy(
    State(proxy): State<Arc<DeviceHubProxy>>,
    req: Request<Body>,
) -> Response {
    let Some(subpath) = req
        .uri()
        .path()
        .strip_prefix("/api/device-hub/")
        .map(str::to_owned)
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    proxy.handle_http(&subpath, req).await
}
