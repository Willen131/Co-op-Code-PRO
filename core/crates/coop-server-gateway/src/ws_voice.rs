//! @layer L3
//! @purpose `/ws/voice` streaming 16kHz PCM -> `coop-ffi-speech` and `DeviceHubProxy` (allowlisted HTTP/WS, 32 max concurrent, 1 MiB body cap)
//! @invariants Validates PCM via `coop-ffi-speech`, strips auth/cookie headers on DeviceHub forwarding, and enforces 32-concurrency & 1 MiB caps
//! @public-surface MAX_CONCURRENT_DEVICE_HUB_REQUESTS, DEVICE_HUB_MAX_BODY_BYTES, VoiceTranscriptUpdate, VoiceStreamBackend, DefaultVoiceStreamBackend, VoiceWsState, DeviceHubRouteKind, DeviceHubProxy, handle_voice_http, handle_voice_ws_upgrade, normalize_device_hub_path, classify_device_hub_path, sanitize_device_hub_query

use std::sync::Arc;
use std::time::Duration;

#[path = "speech.rs"]
mod speech;
use axum::extract::ws::CloseFrame;
use coop_ffi_speech::pcm::{MAX_OPTIONS_BYTES, MAX_SAMPLES, SAMPLE_RATE_HZ};
use serde_json::Value;
pub use speech::{DefaultVoiceStreamBackend, LocalSpeech, handle_voice_http};
use speech::{Prepared, bad, blocking};

use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{FromRequest, Query, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_SECURITY_POLICY, ORIGIN, REFERRER_POLICY, SET_COOKIE,
    X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, HeaderValue, Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use coop_ffi_speech::pcm::BorrowedPcm16kMono;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, broadcast};

use crate::GatewayError;
use crate::auth::{
    AuthService, AuthenticatedSession, SessionInvalidationEvent, WebSocketTicketUse, unix_now_secs,
};

pub const MAX_CONCURRENT_DEVICE_HUB_REQUESTS: usize = 32;
pub const DEVICE_HUB_MAX_BODY_BYTES: usize = 1024 * 1024;
pub const MAX_VOICE_PCM_SAMPLES: usize = MAX_SAMPLES;
const MAX_CHUNK_BYTES: usize = SAMPLE_RATE_HZ as usize * 4;
static VOICE_SOCKETS: Semaphore = Semaphore::const_new(16);

#[cfg(test)]
#[path = "speech_tests.rs"]
mod tests;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceTranscriptUpdate {
    pub revision: u64,
    pub sample_count: usize,
    pub text: String,
    pub is_final: bool,
}

pub trait VoiceStreamBackend: Send + Sync {
    fn local_speech(&self) -> Result<Option<Arc<LocalSpeech>>, GatewayError> {
        Ok(None)
    }

    fn transcribe_pcm_chunk(
        &self,
        pcm: BorrowedPcm16kMono<'_>,
        is_final: bool,
    ) -> Result<VoiceTranscriptUpdate, GatewayError>;
}

pub struct VoiceWsState {
    pub auth: Arc<AuthService>,
    pub backend: Arc<dyn VoiceStreamBackend>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceWsQuery {
    pub ws_ticket: Option<String>,
    pub dpop: Option<String>,
}

/// Decodes little-endian f32 PCM bytes and validates 16 kHz mono range `[-1.0, 1.0]` via `coop-ffi-speech`.
pub fn decode_pcm_f32_le(bytes: &[u8]) -> Result<Vec<f32>, GatewayError> {
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return Err(GatewayError::BadRequest {
            reason: String::from("PCM binary chunk must be non-empty 4-byte aligned f32 LE"),
        });
    }
    let (chunks, _) = bytes.as_chunks::<4>();
    let samples: Vec<f32> = chunks.iter().copied().map(f32::from_le_bytes).collect();
    let _ = BorrowedPcm16kMono::new(&samples).map_err(|e| GatewayError::BadRequest {
        reason: e.to_string(),
    })?;
    Ok(samples)
}

pub async fn handle_voice_ws_upgrade(
    State(state): State<Arc<VoiceWsState>>,
    Query(query): Query<VoiceWsQuery>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let now = unix_now_secs();
    let (origin, _) = crate::http_auth_handlers::request_origin_info(&headers);
    let htu = format!("{origin}/ws/voice");
    let invalidation_rx = state.auth.subscribe_invalidation();
    let session = if let Some(ticket) = query.ws_ticket.as_deref() {
        let dpop = query
            .dpop
            .as_deref()
            .or_else(|| headers.get("dpop").and_then(|v| v.to_str().ok()));
        state
            .auth
            .verify_ws_ticket(ticket, WebSocketTicketUse::Media, dpop, "GET", &htu, now)
    } else {
        state
            .auth
            .authenticate_http_headers(&headers, "GET", &htu, now)
    };
    let Ok(session) = session else {
        return (StatusCode::UNAUTHORIZED, "voice websocket unauthorized").into_response();
    };
    if session.is_mcp_client || !session.has_scope("orchestration:operate") {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(permit) = VOICE_SOCKETS.try_acquire() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    let backend = Arc::clone(&state.backend);
    ws.max_message_size(MAX_OPTIONS_BYTES + 1)
        .on_upgrade(move |socket| async move {
            let _permit = permit;
            let _ = tokio::time::timeout(
                Duration::from_secs(600),
                run_voice_socket(socket, session, backend, invalidation_rx),
            )
            .await;
        })
}

struct VoiceCancelGuard {
    backend: Arc<dyn VoiceStreamBackend>,
    armed: bool,
}

impl VoiceCancelGuard {
    fn new(backend: Arc<dyn VoiceStreamBackend>) -> Self {
        Self { backend, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for VoiceCancelGuard {
    fn drop(&mut self) {
        if self.armed
            && let Ok(Some(speech)) = self.backend.local_speech()
        {
            tokio::task::spawn_blocking(move || speech.cancel_active());
        }
    }
}

#[derive(Default)]
struct Recording {
    session: Option<Prepared>,
    cancel_guard: Option<VoiceCancelGuard>,
    samples: Vec<f32>,
    received: usize,
    last_decode: usize,
    committed: String,
    revision: u64,
}

impl Recording {
    async fn receive(
        &mut self,
        backend: &Arc<dyn VoiceStreamBackend>,
        msg: Message,
    ) -> Result<Value, GatewayError> {
        match msg {
            Message::Text(cmd) if cmd.len() <= MAX_OPTIONS_BYTES => {
                let command: Value = serde_json::from_str(&cmd)
                    .map_err(|_| bad("Invalid speech stream command."))?;
                match command["type"].as_str() {
                    Some("start") => {
                        if self.session.is_some() {
                            return Err(bad("Speech stream already started."));
                        }
                        let options = speech::options(command["options"].clone())?;
                        let backend_for_start = backend.clone();
                        self.session =
                            Some(blocking(move || Prepared::new(backend_for_start, &options)).await?);
                        self.cancel_guard = Some(VoiceCancelGuard::new(Arc::clone(backend)));
                        Ok(json!({"type":"ready"}))
                    }
                    Some("finish") => {
                        let session = self
                            .session
                            .take()
                            .ok_or_else(|| bad("Start speech transcription before finishing."))?;
                        let samples = std::mem::take(&mut self.samples);
                        if !samples.is_empty() {
                            let text = blocking(move || {
                                session.finish(
                                    BorrowedPcm16kMono::new(&samples)
                                        .map_err(|_| bad("invalid_audio"))?,
                                )
                            })
                            .await?;
                            speech::append_segment(&mut self.committed, &text);
                        }
                        if let Some(guard) = self.cancel_guard.as_mut() {
                            guard.disarm();
                        }
                        Ok(json!({"type":"finished","text":self.committed}))
                    }
                    _ => Err(bad("Invalid speech stream command.")),
                }
            }
            Message::Binary(bytes) => {
                if bytes.len() > MAX_CHUNK_BYTES {
                    return Err(bad("Speech audio chunk is too large."));
                }
                if self.session.is_none() {
                    return Err(bad("Start speech transcription before sending audio."));
                }
                if self.received + bytes.len() / 4 > MAX_VOICE_PCM_SAMPLES {
                    return Err(bad("Speech stream audio limit exceeded."));
                }
                let chunk = decode_pcm_f32_le(&bytes)?;
                self.received += chunk.len();
                self.samples.extend(chunk);
                self.revision += 1;
                let text = self.preview().await?;
                Ok(json!({"type":"update","revision":self.revision,"text":text}))
            }
            _ => Err(bad("Invalid speech stream command.")),
        }
    }
}

async fn run_voice_socket(
    mut socket: WebSocket,
    session: AuthenticatedSession,
    backend: Arc<dyn VoiceStreamBackend>,
    mut invalidation_rx: broadcast::Receiver<SessionInvalidationEvent>,
) {
    let revoked = async {
        loop {
            match invalidation_rx.recv().await {
                Ok(SessionInvalidationEvent::SessionRevoked { session_id, jkt })
                    if session_id == session.session_id
                        || (session.jkt.is_some() && session.jkt == jkt) =>
                {
                    break;
                }
                Ok(SessionInvalidationEvent::MobileDisabled) if session.is_mobile_access => break,
                Err(_) => break,
                _ => {}
            }
        }
    };
    let work = async {
        let mut stream = Recording::default();
        while let Some(Ok(msg)) = socket.recv().await {
            match msg {
                Message::Close(_) => break,
                Message::Ping(_) | Message::Pong(_) => continue,
                _ => {}
            }
            let response = stream
                .receive(&backend, msg)
                .await
                .unwrap_or_else(|err| json!({"type":"error","message":err.to_string()}));
            if socket
                .send(Message::Text(response.to_string().into()))
                .await
                .is_err()
            {
                break;
            }
            let (code, reason) = match response["type"].as_str() {
                Some("finished") => (1000, ""),
                Some("error") => (1008, "Speech stream ended"),
                _ => continue,
            };
            let _ = socket
                .send(Message::Close(Some(CloseFrame {
                    code,
                    reason: reason.into(),
                })))
                .await;
            break;
        }
    };
    tokio::select! { biased; _=revoked=>{}, _=work=>{} }
}

#[path = "ws_voice/device_hub.rs"]
mod device_hub;
pub use device_hub::*;

#[cfg(test)]
#[tokio::test]
async fn zero_sample_finish_returns_empty_transcript() -> Result<(), GatewayError> {
    struct NoopBackend;
    impl VoiceStreamBackend for NoopBackend {
        fn transcribe_pcm_chunk(
            &self,
            _pcm: BorrowedPcm16kMono<'_>,
            is_final: bool,
        ) -> Result<VoiceTranscriptUpdate, GatewayError> {
            Ok(VoiceTranscriptUpdate {
                revision: 1,
                sample_count: 0,
                text: String::new(),
                is_final,
            })
        }
    }
    let mut stream = Recording::default();
    let backend: Arc<dyn VoiceStreamBackend> = Arc::new(NoopBackend);
    let opts = json!({
        "speechLanguage": "auto",
        "speechTranslateToEnglish": false,
        "speechRemoveFillerWords": true,
        "speechCustomWords": []
    });
    let start = Message::Text(json!({"type": "start", "options": opts}).to_string().into());
    assert_eq!(stream.receive(&backend, start).await?, json!({"type": "ready"}));
    let done = stream
        .receive(&backend, Message::Text(r#"{"type":"finish"}"#.into()))
        .await?;
    assert_eq!(done, json!({"type": "finished", "text": ""}));
    Ok(())
}
