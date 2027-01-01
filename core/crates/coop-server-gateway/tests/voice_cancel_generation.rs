use coop_ffi_speech::{SileroVad, SpeechError, pcm::BorrowedPcm16kMono};
use std::{fs, path::PathBuf};

pub(crate) type Test<T = ()> = Result<T, Box<dyn std::error::Error>>;

pub(crate) struct Home(pub(crate) PathBuf);

impl Home {
    pub(crate) fn new() -> Test<Self> {
        let name = format!("voice-cancel-{:032x}", rand::random::<u128>());
        let path = std::env::temp_dir().join(name);
        fs::create_dir(&path)?;
        Ok(Self(path))
    }

    // A minimal single-tensor GGUF exercises the native VAD without a Whisper download.
    pub(crate) fn vad(&self) -> Test<SileroVad> {
        let path = self.0.join("vad.gguf");
        let mut bytes = b"GGUF".to_vec();
        bytes.extend(3_u32.to_le_bytes());
        bytes.extend(1_u64.to_le_bytes());
        bytes.extend(0_u64.to_le_bytes());
        bytes.extend(1_u64.to_le_bytes());
        bytes.push(b'w');
        bytes.extend(1_u32.to_le_bytes());
        bytes.extend(1_u64.to_le_bytes());
        bytes.extend(0_u32.to_le_bytes());
        bytes.extend(0_u64.to_le_bytes());
        bytes.resize(64, 0);
        bytes.extend(0.5_f32.to_le_bytes());
        fs::write(&path, bytes)?;
        Ok(SileroVad::load(&path)?)
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn cancelled_vad_rejects_new_frames() -> Test {
    let home = Home::new()?;
    let vad = home.vad()?;
    let pcm = BorrowedPcm16kMono::new(&[0.; 512])?;
    vad.filter_pcm(pcm, true)?;
    vad.cancel();
    assert!(matches!(
        vad.filter_pcm(pcm, true),
        Err(SpeechError::Cancelled)
    ));
    Ok(())
}

// Cargo also discovers this file as an integration crate. Expand the private cases only
// inside speech, so the production gateway need not expose its session internals.
#[macro_export]
macro_rules! voice_cancel_generation_tests {
    () => {
        mod voice_cancel_generation {
            use super::generation_fixture::{Home, Test};
            use super::*;
            use $crate::ws_voice::Recording;
            use std::sync::mpsc;
            use tokio::runtime::Builder;

            fn service(home: &Home) -> Test<Arc<LocalSpeech>> {
                let settings = Arc::new(SettingsStore::open(&home.0));
                Ok(Arc::new(LocalSpeech::new(&home.0, settings)?))
            }

            fn prepared(speech: &Arc<LocalSpeech>) -> Test<Prepared> {
                let permit = speech.reserve()?;
                let rules = speech_text::Rules::new(&json!({}), false)?;
                Ok(Prepared::Local(Box::new(NativeSession {
                    service: Arc::clone(speech),
                    generation: speech.activate()?,
                    cancelled: Arc::new(AtomicBool::new(false)),
                    key: ModelKey::new(
                        "test",
                        speech.root.join("unused.gguf"),
                        AccelerationPolicy::Cpu,
                    ),
                    options: "{}".into(),
                    rules,
                    silence_filtering: false,
                    idle: UnloadTimeoutPreset::from(SpeechUnloadTimeout::Never),
                    _permit: permit,
                })))
            }

            #[test]
            fn queued_guard_cannot_cancel_the_next_recording() -> Test {
                let home = Home::new()?;
                let speech = service(&home)?;
                let runtime = Builder::new_current_thread().max_blocking_threads(1).build()?;
                let _context = runtime.enter();
                let first = prepared(&speech)?;
                let guard = first.cancel_guard().ok_or("missing guard")?;
                let old = guard.generation;
                assert_ne!(old, 0);
                let recording = Recording {
                    cancel_guard: Some(guard),
                    session: Some(first),
                    ..Recording::default()
                };
                // Keep the only blocking thread occupied until the new generation owns the VAD.
                let (entered, ready) = mpsc::channel();
                let (release, wait) = mpsc::channel();
                let worker = runtime.spawn_blocking(move || {
                    entered.send(()).is_ok() && wait.recv().is_ok()
                });
                ready.recv()?;
                drop(recording);
                assert_eq!(speech.active_generation.load(Ordering::Acquire), 0);
                let next = prepared(&speech)?;
                let current = speech.active_generation.load(Ordering::Acquire);
                assert!(current > old);
                let vad = Arc::new(home.vad()?);
                *speech.vad.lock() = Some(Arc::clone(&vad));
                release.send(())?;
                assert!(runtime.block_on(worker)?);
                runtime.block_on(runtime.spawn_blocking(|| ()))?;
                assert_eq!(speech.active_generation.load(Ordering::Acquire), current);
                let cached = speech.vad.lock().clone().ok_or("new VAD removed")?;
                assert!(Arc::ptr_eq(&cached, &vad));
                vad.filter_pcm(BorrowedPcm16kMono::new(&[0.; 512])?, true)?;
                drop(next);
                assert_eq!(speech.active_generation.load(Ordering::Acquire), 0);
                Ok(())
            }

            #[test]
            fn guard_cancels_while_worker_owns_prepared() -> Test {
                let home = Home::new()?;
                let speech = service(&home)?;
                let runtime = Builder::new_current_thread().max_blocking_threads(1).build()?;
                let _context = runtime.enter();
                let session = prepared(&speech)?;
                let guard = session.cancel_guard().ok_or("missing guard")?;
                let generation = guard.generation;
                let vad = Arc::new(home.vad()?);
                *speech.vad.lock() = Some(Arc::clone(&vad));
                let (release, wait) = mpsc::channel();
                let worker = std::thread::spawn(move || {
                    wait.recv().map_err(|_| bad("worker stopped"))?;
                    let pcm = BorrowedPcm16kMono::new(&[0.; 512])
                        .map_err(|_| bad("invalid_audio"))?;
                    session.finish(pcm)
                });
                drop(guard);
                runtime.block_on(runtime.spawn_blocking(|| ()))?;
                assert_eq!(speech.active_generation.load(Ordering::Acquire), generation);
                assert!(speech.reserve().is_err());
                assert!(speech.vad.lock().is_none());
                let pcm = BorrowedPcm16kMono::new(&[0.; 512])?;
                assert!(matches!(
                    vad.filter_pcm(pcm, true),
                    Err(coop_ffi_speech::SpeechError::Cancelled)
                ));
                release.send(())?;
                assert_eq!(
                    worker.join().map_err(|_| "worker panicked")?,
                    Err(unavailable("Speech transcription cancelled."))
                );
                assert_eq!(speech.active_generation.load(Ordering::Acquire), 0);
                Ok(())
            }

            #[test]
            fn disarmed_guard_leaves_session_usable() -> Test {
                let home = Home::new()?;
                let speech = service(&home)?;
                let session = prepared(&speech)?;
                let mut guard = session.cancel_guard().ok_or("missing guard")?;
                guard.disarm();
                drop(guard);
                let Prepared::Local(native) = session else {
                    return Err("missing native session".into());
                };
                native.check_cancelled()?;
                assert_eq!(speech.active_generation.load(Ordering::Acquire), native.generation);
                Ok(())
            }

            #[test]
            fn generation_check_holds_retirement_lock_through_action() -> Test {
                let home = Home::new()?;
                let speech = service(&home)?;
                let session = prepared(&speech)?;
                let generation = speech.active_generation.load(Ordering::Acquire);
                let mut called = false;
                speech.with_active_generation(generation, || {
                    assert!(speech.last_generation.try_lock().is_none());
                    called = true;
                });
                assert!(called);
                drop(session);
                speech.with_active_generation(0, || called = false);
                speech.with_active_generation(generation, || called = false);
                assert!(called);
                *speech.last_generation.lock() = u64::MAX;
                assert!(speech.activate().is_err());
                assert_eq!(speech.active_generation.load(Ordering::Acquire), 0);
                Ok(())
            }
        }
    };
}
