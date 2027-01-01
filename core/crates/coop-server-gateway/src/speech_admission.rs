//! Bind HTTP and WebSocket cancellation to the recording before model loading.
use super::*;

#[derive(Default)]
pub(super) struct Pending {
    cancelled: Arc<AtomicBool>,
    guard: Mutex<Option<VoiceCancelGuard>>,
}

struct CancelOnDrop(Arc<Pending>, bool);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if !self.1 {
            return;
        }
        let mut slot = self.0.guard.lock();
        self.0.cancelled.store(true, Ordering::Release);
        drop(slot.take());
    }
}

pub(super) async fn tracked<T: Send + 'static>(
    work: impl FnOnce(&Pending) -> Result<T, GatewayError> + Send + 'static,
) -> Result<T, GatewayError> {
    let pending = Arc::new(Pending::default());
    let mut owner = CancelOnDrop(Arc::clone(&pending), true);
    let result = blocking(move || work(&pending)).await;
    owner.1 = false;
    if let Some(mut guard) = owner.0.guard.lock().take() {
        guard.disarm();
    }
    result
}

impl LocalSpeech {
    pub(super) fn prepare(
        self: &Arc<Self>,
        options: &Value,
    ) -> Result<NativeSession, GatewayError> {
        let pending = Pending::default();
        let session = self.prepare_pending(options, &pending)?;
        if let Some(mut guard) = pending.guard.lock().take() {
            guard.disarm();
        }
        Ok(session)
    }

    pub(super) fn prepare_pending(
        self: &Arc<Self>,
        options: &Value,
        pending: &Pending,
    ) -> Result<NativeSession, GatewayError> {
        if pending.cancelled.load(Ordering::Acquire) {
            return Err(unavailable("Speech transcription cancelled."));
        }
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
        let session = NativeSession {
            service: self.clone(),
            generation: self.activate()?,
            cancelled: Arc::clone(&pending.cancelled),
            key,
            options: options.to_string(),
            rules,
            silence_filtering: options["speechSilenceFiltering"] == true,
            idle,
            _permit: permit,
        };
        {
            let mut slot = pending.guard.lock();
            session.check_cancelled()?;
            *slot = Some(session.guard());
        }
        self.engine.set_timeout(SpeechUnloadTimeout::Never);
        self.engine
            .prepare_recording(&session.key, &session.cancelled)
            .map_err(|e| {
                if matches!(e, coop_ffi_speech::SpeechError::Native(1)) {
                    self.verified
                        .lock()
                        .insert(model.id.clone(), (modified, false));
                }
                unavailable(format!("Cannot load local Whisper model: {e}"))
            })?;
        Ok(session)
    }
}
