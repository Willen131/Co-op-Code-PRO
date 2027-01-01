//! Local speech engine, HTTP control routes and audio framing.
use super::{VoiceCancelGuard, VoiceStreamBackend, VoiceTranscriptUpdate, bad};
use crate::auth::unix_now_secs;
use crate::http_auth_handlers::request_origin_info;
use crate::ws_rpc_settings::SettingsStore;
use crate::{GatewayError, GatewayState};
use axum::{
    Json,
    body::{Body, Bytes, to_bytes},
    extract::{Query, State},
    http::{Request, StatusCode},
    response::{IntoResponse, Response},
};
use coop_ffi_speech::{
    SileroVad,
    catalog::{Catalog, Model, SpeechModelStore},
    engine::{ModelKey, SpeechEngine},
    lifecycle::{AccelerationPolicy, SpeechUnloadTimeout, UnloadTimeoutPreset},
    pcm::{BorrowedPcm16kMono, MAX_OPTIONS_BYTES, MAX_SAMPLES, parse_transcribe_body_mut},
};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};

#[cfg(test)]
#[path = "speech_model_tests.rs"]
mod tests;
#[cfg(test)]
#[macro_use]
#[path = "../tests/voice_cancel_generation.rs"]
mod generation_fixture;
#[cfg(test)]
voice_cancel_generation_tests!();

const NO_POST_PROCESSING: &str =
    "Speech post-processing is unavailable without a text generation service.";

fn unavailable(reason: impl Into<String>) -> GatewayError {
    GatewayError::ServiceUnavailable {
        reason: reason.into(),
    }
}

fn storage(_: impl std::fmt::Display) -> GatewayError {
    unavailable("Cannot access the local speech model store.")
}

pub(super) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, GatewayError> + Send + 'static,
) -> Result<T, GatewayError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| unavailable("Speech worker stopped."))?
}

fn timeout_preset(name: &str) -> Result<UnloadTimeoutPreset, GatewayError> {
    UnloadTimeoutPreset::parse(name).map_err(|_| bad("Invalid speech model unload timeout."))
}

#[derive(Default)]
pub struct DefaultVoiceStreamBackend {
    service: Option<Arc<LocalSpeech>>,
    revision: AtomicU64,
}

impl std::fmt::Debug for DefaultVoiceStreamBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DefaultVoiceStreamBackend")
            .field("configured", &self.service.is_some())
            .finish()
    }
}

impl DefaultVoiceStreamBackend {
    pub fn new(home: &Path, settings: Arc<SettingsStore>) -> Result<Self, GatewayError> {
        Ok(Self {
            service: Some(Arc::new(LocalSpeech::new(home, settings)?)),
            ..Self::default()
        })
    }
}

impl VoiceStreamBackend for DefaultVoiceStreamBackend {
    fn local_speech(&self) -> Result<Option<Arc<LocalSpeech>>, GatewayError> {
        self.service
            .clone()
            .map(Some)
            .ok_or_else(|| unavailable("Local speech engine is not configured."))
    }

    fn transcribe_pcm_chunk(
        &self,
        pcm: BorrowedPcm16kMono<'_>,
        is_final: bool,
    ) -> Result<VoiceTranscriptUpdate, GatewayError> {
        let service = self
            .service
            .as_ref()
            .ok_or_else(|| unavailable("Local speech engine is not configured."))?;
        let session = service.prepare(&json!({}))?;
        Ok(VoiceTranscriptUpdate {
            text: session.run(pcm, is_final)?,
            sample_count: pcm.samples().len(),
            revision: self.revision.fetch_add(1, Ordering::Relaxed) + 1,
            is_final,
        })
    }
}

pub(super) enum Prepared {
    Local(Box<NativeSession>),
    Custom(Arc<dyn VoiceStreamBackend>),
}

#[path = "speech_admission.rs"]
mod admission;

impl Prepared {
    pub(super) fn cancel_guard(&self) -> Option<VoiceCancelGuard> {
        let Self::Local(session) = self else {
            return None;
        };
        Some(session.guard())
    }

    pub(super) async fn start(backend: Arc<dyn VoiceStreamBackend>, options: Value) -> Result<Self, GatewayError> {
        admission::tracked(move |pending| Self::new(backend, &options, pending)).await
    }

    fn new(backend: Arc<dyn VoiceStreamBackend>, options: &Value, pending: &admission::Pending) -> Result<Self, GatewayError> {
        match backend.local_speech()? {
            Some(service) => service.prepare_pending(options, pending).map(Box::new).map(Self::Local),
            None => Ok(Self::Custom(backend)),
        }
    }
    pub(super) fn finish(self, pcm: BorrowedPcm16kMono<'_>) -> Result<String, GatewayError> {
        self.decode(pcm, true)
    }

    fn decode(&self, pcm: BorrowedPcm16kMono<'_>, complete: bool) -> Result<String, GatewayError> {
        match self {
            Self::Local(session) => session.run(pcm, complete),
            Self::Custom(backend) => backend.transcribe_pcm_chunk(pcm, complete).map(|v| v.text),
        }
    }
}

#[path = "speech_stream.rs"]
mod speech_stream;
#[path = "speech_text.rs"]
mod speech_text;
pub(super) use speech_stream::append_segment;

pub(super) struct NativeSession {
    service: Arc<LocalSpeech>,
    generation: u64,
    cancelled: Arc<AtomicBool>,
    key: ModelKey,
    options: String,
    rules: speech_text::Rules,
    silence_filtering: bool,
    idle: UnloadTimeoutPreset,
    _permit: OwnedSemaphorePermit,
}

impl Drop for NativeSession {
    fn drop(&mut self) {
        // Drain a matching cancellation before restoring idle policy and releasing the permit.
        self.service.with_active_generation(self.generation, || {
            self.service.active_generation.store(0, Ordering::Release);
        });
        self.service.engine.set_timeout_preset(self.idle);
    }
}

impl NativeSession {
    fn guard(&self) -> VoiceCancelGuard {
        VoiceCancelGuard {
            speech: Arc::clone(&self.service),
            generation: self.generation,
            cancelled: Some(Arc::clone(&self.cancelled)),
        }
    }
    fn check_cancelled(&self) -> Result<(), GatewayError> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(unavailable("Speech transcription cancelled."));
        }
        Ok(())
    }

    fn run(&self, pcm: BorrowedPcm16kMono<'_>, complete: bool) -> Result<String, GatewayError> {
        let filtered = if self.silence_filtering {
            self.check_cancelled()?;
            self.service.filter_silence(&self.key.path, pcm, !complete, &self.cancelled)?
        } else {
            None
        };
        let audio = match filtered.as_deref() {
            Some([]) => return Ok(String::new()),
            Some(samples) => BorrowedPcm16kMono::new(samples).map_err(|_| bad("invalid_audio"))?,
            None => pcm,
        };
        self.check_cancelled()?;
        let text = self
            .service
            .engine
            .transcribe_recording(&self.key, audio, &self.options, &self.cancelled)
            .map_err(|e| unavailable(format!("Local Whisper transcription failed: {e}")))?;
        Ok(self
            .rules
            .apply(&format!("{}{}", text.committed, text.tentative), complete))
    }
}

pub(super) async fn transcribe(
    backend: &Arc<dyn VoiceStreamBackend>,
    body: Bytes,
) -> Result<Value, GatewayError> {
    let backend = Arc::clone(backend);
    admission::tracked(move |pending| {
        let mut buf: Vec<u8> = body.into();
        let parsed = parse_transcribe_body_mut(&mut buf, |s| {
            let value = serde_json::from_str(s).map_err(|_| bad("Invalid options."))?;
            super::transcription_options(value)
        })
        .map_err(|_| bad("invalid_audio"))?;
        let text = Prepared::new(backend, &parsed.options, pending)?.finish(parsed.pcm())?;
        Ok(json!({"text":text}))
    })
    .await
}

pub struct LocalSpeech {
    settings: Arc<SettingsStore>,
    root: PathBuf,
    catalog: Catalog,
    store: SpeechModelStore,
    engine: SpeechEngine,
    vad: Mutex<Option<Arc<SileroVad>>>,
    gate: Arc<Semaphore>,
    active_generation: AtomicU64,
    last_generation: Mutex<u64>,
    download: Mutex<Option<Download>>,
    verified: Mutex<HashMap<String, (std::time::SystemTime, bool)>>,
}

fn valid_file(path: &Path, model: &Model) -> Result<bool, GatewayError> {
    let mut file = fs::File::open(path).map_err(storage)?;
    let mut digest = Sha256::new();
    let count = io::copy(&mut file, &mut digest).map_err(storage)?;
    Ok(count == model.size && format!("{:x}", digest.finalize()) == model.sha256)
}

impl LocalSpeech {
    fn new(home: &Path, settings: Arc<SettingsStore>) -> Result<Self, GatewayError> {
        let root = home.join("userdata/speech/models");
        let mut catalog = Catalog::embedded().map_err(storage)?;
        catalog.models.retain(|m| {
            matches!(
                m.id.as_str(),
                "handy-computer/whisper-tiny-gguf"
                    | "handy-computer/whisper-tiny.en-gguf"
                    | "handy-computer/whisper-base-gguf"
                    | "handy-computer/whisper-base.en-gguf"
                    | "handy-computer/whisper-small-gguf"
                    | "handy-computer/whisper-small.en-gguf"
                    | "handy-computer/whisper-medium-gguf"
                    | "handy-computer/whisper-medium.en-gguf"
                    | "handy-computer/whisper-large-gguf"
                    | "handy-computer/whisper-large-v2-gguf"
                    | "handy-computer/whisper-large-v3-gguf"
                    | "handy-computer/whisper-large-v3-turbo-gguf"
            )
        });
        let initial_preset = settings.snapshot()["speechModelUnloadTimeout"]
            .as_str()
            .and_then(|raw| UnloadTimeoutPreset::parse(raw).ok())
            .unwrap_or_else(|| UnloadTimeoutPreset::from(SpeechUnloadTimeout::Min15));
        Ok(Self {
            settings,
            store: SpeechModelStore::new(&root).map_err(storage)?,
            root,
            catalog,
            engine: SpeechEngine::new_with_preset(initial_preset).map_err(storage)?,
            vad: Mutex::new(None),
            gate: Arc::new(Semaphore::new(1)),
            active_generation: AtomicU64::new(0),
            last_generation: Mutex::new(0),
            download: Mutex::new(None),
            verified: Mutex::new(HashMap::new()),
        })
    }
    fn activate(&self) -> Result<u64, GatewayError> {
        let mut last = self.last_generation.lock();
        *last = last
            .checked_add(1)
            .ok_or_else(|| unavailable("Speech generation exhausted."))?;
        self.active_generation.store(*last, Ordering::Release);
        Ok(*last)
    }
    fn with_active_generation(&self, generation: u64, action: impl FnOnce()) {
        // Check and interrupt under the same lock as retirement, never held across decode.
        let _lifecycle = self.last_generation.lock();
        if generation != 0 && self.active_generation.load(Ordering::Acquire) == generation {
            action();
        }
    }
    pub(super) fn cancel_active(&self, generation: u64) {
        self.with_active_generation(generation, || {
            if let Some(vad) = self.vad.lock().take() {
                vad.cancel();
            }
            self.engine.cancel();
        });
    }
    fn filter_silence(
        &self,
        model_path: &Path,
        pcm: BorrowedPcm16kMono<'_>,
        streaming: bool,
        cancelled: &AtomicBool,
    ) -> Result<Option<Vec<f32>>, GatewayError> {
        let vad = {
            let mut slot = self.vad.lock();
            if cancelled.load(Ordering::Acquire) { return Err(unavailable("Speech transcription cancelled.")); }
            if let Some(existing) = slot.as_ref() {
                Some(Arc::clone(existing))
            } else {
                let silero_path = self.root.join(&self.catalog.silero.filename);
                let loaded = if silero_path.is_file() {
                    SileroVad::load(&silero_path).ok()
                } else {
                    SileroVad::load(model_path).ok()
                };
                loaded.map(|v| {
                    let shared = Arc::new(v);
                    *slot = Some(Arc::clone(&shared));
                    shared
                })
            }
        };
        let Some(vad) = vad else {
            return Ok(None);
        };
        vad.filter_pcm(pcm, streaming)
            .map(Some)
            .map_err(|e| unavailable(format!("Local speech VAD failed: {e}")))
    }
    fn reserve(&self) -> Result<OwnedSemaphorePermit, GatewayError> {
        self.gate
            .clone()
            .try_acquire_owned()
            .map_err(|_| bad("speech_busy"))
    }
    fn model(&self, id: &str) -> Result<&Model, GatewayError> {
        self.catalog
            .models
            .iter()
            .find(|m| m.id == id)
            .ok_or_else(|| bad("Unknown or unsupported local speech model. Choose Whisper."))
    }
    fn installed(&self, m: &Model) -> bool {
        fs::metadata(self.root.join(&m.filename)).is_ok_and(|meta| {
            meta.is_file()
                && meta.len() == m.size
                && !self
                    .verified
                    .lock()
                    .get(&m.id)
                    .is_some_and(|(modified, ok)| {
                        !ok && meta.modified().is_ok_and(|t| t == *modified)
                    })
        })
    }
    fn selected(&self, settings: &Value) -> Result<&Model, GatewayError> {
        let preferred = settings["speechModelId"]
            .as_str()
            .and_then(|id| self.model(id).ok());
        preferred
            .filter(|m| self.installed(m))
            .or_else(|| self.catalog.models.iter().find(|m| self.installed(m)))
            .or(preferred)
            .or_else(|| {
                self.catalog
                    .models
                    .iter()
                    .find(|m| m.id == "handy-computer/whisper-tiny-gguf")
            })
            .ok_or_else(|| unavailable("No compatible local speech models."))
    }

    fn status(&self) -> Result<Value, GatewayError> {
        let settings = self.settings.snapshot();
        let model = self.selected(&settings)?;
        let meta = &model.metadata;
        let state = if self.active_generation.load(Ordering::Acquire) != 0 {
            "transcribing"
        } else if self.installed(model) {
            "ready"
        } else {
            "missing-model"
        };
        Ok(json!({
            "supported":true,"state":state,"modelId":model.id,"model":meta["name"],"size":model.size,
            "supportsStreaming":false,"supportsBufferedStreaming":true,"supportsModelLinking":true,
            "supportsTranslation":false,"languages":meta["languages"],"supportsLanguageDetection":meta["supportsLanguageDetection"],
            "acceleration":settings["speechAcceleration"],"benchmarkTier":"cpu",
            "modelUnloadTimeout":settings["speechModelUnloadTimeout"],"gpuDevices":[],
        }))
    }
}

#[path = "speech_models.rs"]
mod speech_models;

type Download = (String, Arc<Notify>);
struct DownloadGuard<'a>(&'a Mutex<Option<Download>>);
impl Drop for DownloadGuard<'_> {
    fn drop(&mut self) {
        self.0.lock().take();
    }
}

#[derive(Deserialize)]
struct ModelQuery {
    benchmarks: Option<String>,
}

async fn handle(state: Arc<GatewayState>, req: Request<Body>) -> Result<Value, GatewayError> {
    let (origin, _) = request_origin_info(req.headers());
    let path = req.uri().path();
    let action = path
        .strip_prefix("/api/voice/")
        .ok_or_else(|| bad("invalid_command"))?
        .to_owned();
    let session = state.auth.authenticate_http_headers(
        req.headers(),
        req.method().as_str(),
        &format!("{origin}{path}"),
        unix_now_secs(),
    )?;
    let scope = match action.as_str() {
        "transcribe" | "post-process" | "models" | "status" => "orchestration:operate",
        _ => "settings:write",
    };
    let show_paths = session.has_scope("filesystem:read");
    if !state.allows_session(&session)
        || session.is_mcp_client
        || !session.has_scope(scope)
        || (action == "models/link" && !show_paths)
    {
        return Err(GatewayError::Forbidden {
            reason: if session.has_scope(scope) && !show_paths && action == "models/link" {
                "filesystem:read"
            } else {
                scope
            }
            .into(),
        });
    }
    let backend = &state.ws_voice.backend;
    if action == "transcribe" {
        let bytes = to_bytes(req.into_body(), 4 + MAX_OPTIONS_BYTES + MAX_SAMPLES * 4)
            .await
            .map_err(|_| bad("invalid_audio"))?;
        return transcribe(backend, bytes).await;
    }
    let service = backend
        .local_speech()?
        .ok_or_else(|| unavailable("Speech model management unavailable."))?;
    match action.as_str() {
        "status" => blocking(move || service.status()).await,
        "models" => {
            let Query(query) =
                Query::<ModelQuery>::try_from_uri(req.uri()).map_err(|_| bad("invalid_command"))?;
            blocking(move || service.models(query.benchmarks.as_deref() == Some("1"), show_paths))
                .await
        }
        _ => {
            let body = to_bytes(req.into_body(), 1024 * 1024)
                .await
                .map_err(|_| bad("invalid_command"))?;
            let payload = serde_json::from_slice(&body).map_err(|_| bad("invalid_command"))?;
            service.control(&action, payload, show_paths).await
        }
    }
}

fn speech_error(error: GatewayError) -> Response {
    let trace = crate::auth::random_hex(16);
    let (status, mut body) = match &error {
        GatewayError::Unauthorized { .. } => (
            StatusCode::UNAUTHORIZED,
            json!({"_tag":"EnvironmentAuthInvalidError","code":"auth_invalid","reason":"invalid_credential"}),
        ),
        GatewayError::Forbidden { reason } => (
            StatusCode::FORBIDDEN,
            json!({"_tag":"EnvironmentScopeRequiredError","code":"insufficient_scope","requiredScope":reason}),
        ),
        GatewayError::BadRequest { reason } | GatewayError::ServiceUnavailable { reason } => {
            let reason = match reason.as_str() {
                "invalid_audio" | "speech_busy" => reason.as_str(),
                _ if matches!(error, GatewayError::ServiceUnavailable { .. }) => {
                    "speech_unavailable"
                }
                _ => "invalid_command",
            };
            (
                StatusCode::BAD_REQUEST,
                json!({"_tag":"EnvironmentRequestInvalidError","code":"invalid_request","reason":reason}),
            )
        }
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"_tag":"EnvironmentInternalError","code":"internal_error","reason":"internal_error"}),
        ),
    };
    body["traceId"] = json!(trace);
    if matches!(
        error,
        GatewayError::ServiceUnavailable { .. } | GatewayError::BadRequest { .. }
    ) {
        body["error"] = json!(error.to_string());
    }
    if let GatewayError::Internal { reason } = error
        && reason == NO_POST_PROCESSING
    {
        body["error"] = json!(reason);
    }
    (status, Json(body)).into_response()
}

pub async fn handle_voice_http(
    State(state): State<Arc<GatewayState>>,
    req: Request<Body>,
) -> Response {
    match handle(state, req).await {
        Ok(value) => Json(value).into_response(),
        Err(e) => speech_error(e),
    }
}
