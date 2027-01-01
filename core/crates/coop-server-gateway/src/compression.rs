//! Stateless gzip for remote snapshot reads and opt-in RPC output. Neither authentication
//! responses nor untrusted inbound compressed bodies go through this path.
use axum::{
    body::{Body, HttpBody, to_bytes},
    extract::ConnectInfo,
    http::{Extensions, HeaderMap, HeaderValue, Method, Request, StatusCode, header},
    response::{IntoResponse, Response},
};
use flate2::{Compression, write::GzEncoder};
use std::{io::Write, net::SocketAddr};
use tokio::sync::Semaphore;

const MIN_BYTES: usize = 1024;
const MAX_HTTP_BYTES: usize = 8 * 1024 * 1024;
static ENCODERS: Semaphore = Semaphore::const_new(4);

pub(crate) fn remote(ext: &Extensions, headers: &HeaderMap) -> bool {
    ext.get::<ConnectInfo<SocketAddr>>().is_some_and(|peer| {
        !crate::origin_guard::is_loopback_ip(peer.0.ip())
            || headers
                .keys()
                .any(|name| name == "forwarded" || name.as_str().starts_with("x-forwarded-"))
    })
}

fn accepts_gzip(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|value| {
            let mut fields = value.split(';').map(str::trim);
            fields
                .next()
                .is_some_and(|codec| codec.eq_ignore_ascii_case("gzip"))
                && fields.all(|field| {
                    field.split_once('=').is_some_and(|(name, value)| {
                        name.eq_ignore_ascii_case("q")
                            && value.parse::<f32>().is_ok_and(|q| q > 0.0 && q <= 1.0)
                    })
                })
        })
}

pub(crate) fn snapshot_request(request: &Request<Body>) -> bool {
    request.method() == Method::GET
        && request.uri().path().starts_with("/api/orchestration/")
        && remote(request.extensions(), request.headers())
        && accepts_gzip(request.headers())
}

fn gzip(input: &[u8]) -> Option<Vec<u8>> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(input).ok()?;
    let bytes = encoder.finish().ok()?;
    (bytes.len() < input.len()).then_some(bytes)
}

// Never queue compression work behind a busy blocking pool. Holding the permit inside
// the job bounds CPU and retained input even if a client disconnects during encoding.
pub(crate) async fn encode<T: AsRef<[u8]> + Send + 'static>(input: T) -> Option<Vec<u8>> {
    if !(MIN_BYTES..=MAX_HTTP_BYTES).contains(&input.as_ref().len()) {
        return None;
    }
    let permit = ENCODERS.try_acquire().ok()?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        gzip(input.as_ref())
    })
    .await
    .ok()
    .flatten()
}

pub(crate) async fn snapshot_response(response: Response) -> Response {
    if response.status() != StatusCode::OK
        || response.headers().contains_key(header::CONTENT_ENCODING)
        || !response
            .body()
            .size_hint()
            .exact()
            .is_some_and(|size| (MIN_BYTES as u64..=MAX_HTTP_BYTES as u64).contains(&size))
    {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let Ok(input) = to_bytes(body, MAX_HTTP_BYTES).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let Some(compressed) = encode(input.clone()).await else {
        return Response::from_parts(parts, Body::from(input));
    };
    parts.headers.remove(header::CONTENT_LENGTH);
    parts
        .headers
        .insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    parts
        .headers
        .append(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    Response::from_parts(parts, Body::from(compressed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[tokio::test]
    async fn remote_only_opt_in_and_round_trip() -> Result<(), Box<dyn std::error::Error>> {
        let mut request = Request::builder()
            .uri("/api/orchestration/shell")
            .header("accept-encoding", "br, gzip;q=0.9")
            .body(Body::empty())?;
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 80))));
        assert!(!snapshot_request(&request));
        request
            .headers_mut()
            .insert("x-forwarded-proto", HeaderValue::from_static("https"));
        assert!(snapshot_request(&request));
        request.headers_mut().remove("x-forwarded-proto");
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([192, 0, 2, 1], 80))));
        assert!(snapshot_request(&request));
        request
            .headers_mut()
            .insert("accept-encoding", HeaderValue::from_static("br, gzip;q=0"));
        assert!(!snapshot_request(&request));
        assert!(encode("small").await.is_none());
        let text = "界".repeat(32768);
        let response = snapshot_response(text.clone().into_response()).await;
        assert_eq!(response.headers()[header::CONTENT_ENCODING], "gzip");
        let bytes = to_bytes(response.into_body(), text.len()).await?;
        assert!(bytes.len() < text.len());
        let mut decoded = String::new();
        flate2::read::GzDecoder::new(&bytes[..]).read_to_string(&mut decoded)?;
        assert_eq!(decoded, text);
        Ok(())
    }
}
