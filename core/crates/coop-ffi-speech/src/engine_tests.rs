use super::*;
use crate::vad::SileroVad;
use std::fs;

unsafe extern "C" {
    fn coop_speech_mapped_bytes(generation: u64) -> usize;
}

#[link(name = "speech_test_backend", kind = "static")]
unsafe extern "C" {
    fn coop_speech_test_adapter(enabled: bool) -> bool;
}

struct TestAdapter;

impl TestAdapter {
    fn enable() -> Self {
        // SAFETY: this thread selects a static adapter until the guard drops.
        assert!(unsafe { coop_speech_test_adapter(true) });
        Self
    }
}

impl Drop for TestAdapter {
    fn drop(&mut self) {
        // SAFETY: clears only this test thread's adapter override.
        unsafe { coop_speech_test_adapter(false) };
    }
}

fn mapped(generation: u64) -> usize {
    // SAFETY: registry lookup by value, no borrowed handles.
    unsafe { coop_speech_mapped_bytes(generation) }
}

fn fixture() -> Vec<u8> {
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
    bytes
}

type Test = Result<(), Box<dyn std::error::Error>>;

struct TestModel(PathBuf);

impl AsRef<Path> for TestModel {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestModel {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
        if let Some(dir) = self.0.parent() {
            let _ = fs::remove_dir(dir);
        }
    }
}

fn test_path(name: &str) -> std::io::Result<TestModel> {
    let dir = std::env::temp_dir().join(format!("coop-speech-{}-{name}", std::process::id()));
    fs::create_dir(&dir)?;
    Ok(TestModel(dir.join("model.gguf")))
}

#[test]
fn validates_gguf_tensor_extent_and_version_before_mapping() -> Test {
    let file = test_path("invalid")?;
    let engine = SpeechEngine::new(SpeechUnloadTimeout::Immediately)?;
    let key = ModelKey::new("bad", &file, AccelerationPolicy::Cpu);
    let good = fixture();
    for bad in [0, 4, 33, 37, 45, 49] {
        let mut corrupt = good.clone();
        corrupt[bad] = 255;
        fs::write(&file, &corrupt)?;
        assert!(matches!(
            engine.capabilities(&key),
            Err(SpeechError::Native(1))
        ));
    }
    fs::write(&file, &good[..good.len() - 1])?;
    assert!(engine.capabilities(&key).is_err());
    Ok(())
}

#[test]
fn rejects_non_whisper_tensors_but_vad_still_scores_frames() -> Test {
    let file = test_path("idle")?;
    let bytes = fixture();
    fs::write(&file, &bytes)?;
    let engine = SpeechEngine::new(SpeechUnloadTimeout::default())?;
    assert_eq!(engine.generation(), None);
    let key = ModelKey::new("test", &file, AccelerationPolicy::Auto);
    let samples: [f32; 512] = std::array::from_fn(|i| (i as f32 * 0.15).sin() * 0.2);
    let audio = BorrowedPcm16kMono::new(&samples)?;
    assert!(matches!(
        engine.transcribe(&key, audio, "{}"),
        Err(SpeechError::Native(1))
    ));
    assert_eq!(engine.generation(), None);
    let silence = BorrowedPcm16kMono::new(&[0.; 512])?;
    let vad = SileroVad::load(file.as_ref())?;
    assert_eq!(
        vad.recording(audio, true)?.take_filtered(512, true),
        vec![0..512]
    );
    assert_eq!(vad.filter_pcm(audio, true)?.len(), 512);
    assert!(vad.filter_pcm(silence, true)?.is_empty());
    assert!(
        vad.recording(silence, true)?
            .take_filtered(512, true)
            .is_empty()
    );
    vad.unload();

    let gpu = ModelKey::new("test", &file, AccelerationPolicy::GpuDevice("gpu:1".into()));
    assert!(matches!(
        engine.capabilities(&gpu),
        Err(SpeechError::Native(5))
    ));
    Ok(())
}

#[path = "whisper_tests.rs"]
mod whisper;

#[test]
fn adapter_receives_original_pointer_and_replays_after_gpu_error() -> Test {
    let _adapter = TestAdapter::enable();
    let file = test_path("adapter")?;
    fs::write(&file, fixture())?;
    let engine = SpeechEngine::new(SpeechUnloadTimeout::Never)?;
    let key = ModelKey::new("adapter", &file, AccelerationPolicy::Auto);
    let samples = [0.1; 512];
    let pcm = BorrowedPcm16kMono::new(&samples)?;
    let options = format!("{{\"address\":{}}}", samples.as_ptr() as usize);
    assert_eq!(
        engine.transcribe(&key, pcm, &options)?.committed,
        "borrowed"
    );
    let generation = engine.generation().ok_or(SpeechError::Cancelled)?;
    let updates = engine.transcribe_chunks(&key, &[pcm; 3], &options)?;
    assert_eq!(
        updates.iter().map(|u| u.revision).collect::<Vec<_>>(),
        [1, 3, 4, 5]
    );
    assert_eq!(updates[0].text.tentative, "GPU");
    assert_eq!(updates[1].text.tentative, "CPU");
    assert_eq!(updates[3].text.committed, "complete");
    assert_eq!(mapped(generation), 0);
    let cpu = engine.generation();
    assert_eq!(
        engine.transcribe_chunks(&key, &[pcm; 3], &options)?[0]
            .text
            .tentative,
        "CPU"
    );
    assert_eq!(engine.generation(), cpu);
    engine.unload();
    Ok(())
}

#[test]
fn cancel_interrupts_stream_and_reuses_loaded_generation() -> Test {
    let _adapter = TestAdapter::enable();
    let file = test_path("cancel")?;
    let bytes = fixture();
    fs::write(&file, &bytes)?;
    let engine = SpeechEngine::new(SpeechUnloadTimeout::Never)?;
    engine.cancel();
    assert_eq!(engine.generation(), None);
    let key = ModelKey::new("cancel", &file, AccelerationPolicy::Cpu);
    let samples = [0.1; 512];
    let pcm = BorrowedPcm16kMono::new(&samples)?;
    let options = format!("{{\"address\":{}}}", samples.as_ptr() as usize);
    let json = options_json(&options)?;
    engine.capabilities(&key)?;
    let generation = engine.generation().ok_or(SpeechError::Cancelled)?;
    let before_entry = engine.begin(&key)?.run(|lease| {
        engine.cancel();
        let result = lease.handle()?.transcribe(pcm, &json);
        assert!(matches!(result, Err(SpeechError::Cancelled)));
        result
    });
    assert!(matches!(before_entry, Err(SpeechError::Cancelled)));
    let result = engine.begin(&key)?.run(|lease| {
        let mut stream = lease.handle()?.begin(&json)?;
        stream.feed(pcm)?;
        thread::scope(|scope| {
            scope.spawn(|| engine.cancel());
        });
        assert!(!lease.is_cancelled());
        assert!(matches!(stream.finish(), Err(SpeechError::Cancelled)));
        Ok(())
    });
    assert!(matches!(result, Err(SpeechError::Cancelled)));
    assert_eq!(mapped(generation), bytes.len());
    assert_eq!(engine.generation(), Some(generation));
    engine.cancel();
    assert_eq!(
        engine.transcribe(&key, pcm, &options)?.committed,
        "borrowed"
    );
    let updates = engine.transcribe_chunks(&key, &[pcm; 3], &options)?;
    assert_eq!(updates[3].text.committed, "complete");
    assert_eq!(engine.generation(), Some(generation));
    Ok(())
}
