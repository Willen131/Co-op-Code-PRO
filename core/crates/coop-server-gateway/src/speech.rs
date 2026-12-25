//! Local speech engine, HTTP control routes and audio framing.
use super::{VoiceStreamBackend, VoiceTranscriptUpdate};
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
    collections::{HashMap, HashSet},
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

const NO_POST_PROCESSING: &str =
    "Speech post-processing is unavailable without a text generation service.";

fn unavailable(reason: impl Into<String>) -> GatewayError {
    GatewayError::ServiceUnavailable {
        reason: reason.into(),
    }
}

pub(super) fn bad(reason: &str) -> GatewayError {
    GatewayError::BadRequest {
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

pub(super) fn options(value: Value) -> Result<Value, GatewayError> {
    let invalid = || bad("Invalid speech transcription options.");
    let words = value["speechCustomWords"].as_array().ok_or_else(invalid)?;
    if !value["speechLanguage"]
        .as_str()
        .is_some_and(|v| (2..=16).contains(&v.encode_utf16().count()))
        || !value["speechTranslateToEnglish"].is_boolean()
        || !value["speechRemoveFillerWords"].is_boolean()
        || value
            .get("speechSilenceFiltering")
            .is_some_and(|v| !v.is_boolean())
        || value
            .get("speechCorrectionWord")
            .is_some_and(|v| !v.as_str().is_some_and(|s| s.encode_utf16().count() <= 50))
        || words.len() > 100
    {
        return Err(invalid());
    }
    let mut seen = HashSet::new();
    for word in words {
        let aliases = word["aliases"].as_array().ok_or_else(invalid)?;
        if aliases.len() > 8 {
            return Err(invalid());
        }
        for spelling in std::iter::once(&word["term"]).chain(aliases) {
            let text = spelling.as_str().ok_or_else(invalid)?;
            if text.trim().is_empty()
                || text.encode_utf16().count() > 50
                || !seen.insert(text.trim().to_lowercase())
            {
                return Err(invalid());
            }
        }
    }
    Ok(value)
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

impl Prepared {
    pub(super) fn new(
        backend: Arc<dyn VoiceStreamBackend>,
        options: &Value,
    ) -> Result<Self, GatewayError> {
        match backend.local_speech()? {
            Some(service) => service.prepare(options).map(Box::new).map(Self::Local),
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
    key: ModelKey,
    options: String,
    rules: speech_text::Rules,
    silence_filtering: bool,
    idle: UnloadTimeoutPreset,
    _permit: OwnedSemaphorePermit,
}

impl Drop for NativeSession {
    fn drop(&mut self) {
        self.service.engine.set_timeout_preset(self.idle);
        self.service.recording.store(false, Ordering::Release);
    }
}

impl NativeSession {
    fn run(&self, pcm: BorrowedPcm16kMono<'_>, complete: bool) -> Result<String, GatewayError> {
        let filtered = if self.silence_filtering {
            self.service.filter_silence(&self.key.path, pcm, !complete)?
        } else {
            None
        };
        let audio = match filtered.as_deref() {
            Some([]) => return Ok(String::new()),
            Some(samples) => BorrowedPcm16kMono::new(samples).map_err(|_| bad("invalid_audio"))?,
            None => pcm,
        };
        let text = self
            .service
            .engine
            .transcribe(&self.key, audio, &self.options)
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
    blocking(move || {
        let mut buf: Vec<u8> = body.into();
        let parsed = parse_transcribe_body_mut(&mut buf, |s| {
            options(serde_json::from_str(s).map_err(|_| bad("Invalid options."))?)
        })
        .map_err(|_| bad("invalid_audio"))?;
        let text = Prepared::new(backend, &parsed.options)?.finish(parsed.pcm())?;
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
    recording: AtomicBool,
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
            recording: AtomicBool::new(false),
            download: Mutex::new(None),
            verified: Mutex::new(HashMap::new()),
        })
    }
    pub(super) fn cancel_active(&self) {
        if self.recording.load(Ordering::Acquire) {
            if let Some(vad) = self.vad.lock().take() {
                vad.cancel();
            }
            self.engine.unload();
        }
    }
    fn filter_silence(
        &self,
        model_path: &Path,
        pcm: BorrowedPcm16kMono<'_>,
        streaming: bool,
    ) -> Result<Option<Vec<f32>>, GatewayError> {
        let vad = {
            let mut slot = self.vad.lock();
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

    fn prepare(self: &Arc<Self>, options: &Value) -> Result<NativeSession, GatewayError> {
        let permit = self.reserve()?;
        let settings = self.settings.snapshot();
        let model = self.selected(&settings)?;
        if !self.installed(model) {
            return Err(unavailable(
                "Install or link a local Whisper model before recording.",
            ));
        }
        if options["speechTranslateToEnglish"] == true {
            return Err(unavailable(
                "Translation is unavailable in the local Whisper engine.",
            ));
        }
        let policy = match settings["speechAcceleration"].as_str() {
            Some("auto") => AccelerationPolicy::Auto,
            Some("cpu") => AccelerationPolicy::Cpu,
            _ => {
                return Err(unavailable(
                    "GPU acceleration is unavailable. Choose CPU or auto.",
                ));
            }
        };
        let modified = self.verify_installed(model)?;
        let rules = speech_text::Rules::new(options, model.filename.contains(".en-"))?;
        let key = ModelKey::new(&model.id, self.root.join(&model.filename), policy);
        let idle = timeout_preset(
            settings["speechModelUnloadTimeout"]
                .as_str()
                .unwrap_or("min_15"),
        )?;
        // Idle unloading applies between recordings, never between two preview frames.
        self.engine.set_timeout(SpeechUnloadTimeout::Never);
        self.engine.capabilities(&key).map_err(|e| {
            self.engine.set_timeout_preset(idle);
            if matches!(e, coop_ffi_speech::SpeechError::Native(1)) {
                self.verified
                    .lock()
                    .insert(model.id.clone(), (modified, false));
            }
            unavailable(format!("Cannot load local Whisper model: {e}"))
        })?;
        self.recording.store(true, Ordering::Release);
        Ok(NativeSession {
            service: self.clone(),
            key,
            options: options.to_string(),
            rules,
            silence_filtering: options["speechSilenceFiltering"] == true,
            idle,
            _permit: permit,
        })
    }

    fn status(&self) -> Result<Value, GatewayError> {
        let settings = self.settings.snapshot();
        let model = self.selected(&settings)?;
        let meta = &model.metadata;
        let state = if self.recording.load(Ordering::Acquire) {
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
    if session.is_mcp_client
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
