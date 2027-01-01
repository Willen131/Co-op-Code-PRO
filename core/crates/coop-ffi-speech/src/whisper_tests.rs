use super::*;

#[cfg(windows)]
fn memory() -> std::io::Result<usize> {
    #[repr(C)]
    #[derive(Default)]
    struct ProcessMemoryCountersEx {
        size: u32,
        faults: u32,
        peak_working_set: usize,
        working_set: usize,
        quotas_and_pagefile: [usize; 6],
        private_usage: usize,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn K32GetProcessMemoryInfo(
            process: *mut std::ffi::c_void,
            info: *mut ProcessMemoryCountersEx,
            size: u32,
        ) -> i32;
    }
    let mut info = ProcessMemoryCountersEx {
        size: size_of::<ProcessMemoryCountersEx>() as u32,
        ..Default::default()
    };
    // SAFETY: the pseudo handle is for this process and the buffer has the requested ABI size.
    if unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut info, info.size) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    eprintln!(
        "working_set={} private={}",
        info.working_set, info.private_usage
    );
    Ok(info.private_usage)
}

#[cfg(target_os = "linux")]
fn memory() -> std::io::Result<usize> {
    fs::read_to_string("/proc/self/status")?
        .lines()
        .find_map(|line| {
            line.strip_prefix("VmRSS:")?
                .split_whitespace()
                .next()?
                .parse::<usize>()
                .ok()
        })
        .map(|kb| kb * 1024)
        .ok_or_else(|| std::io::Error::other("missing VmRSS"))
}

fn wav(bytes: &[u8]) -> Result<Vec<f32>, SpeechError> {
    if !bytes.starts_with(b"RIFF") || bytes.get(8..12) != Some(b"WAVE") {
        return Err(SpeechError::InvalidPcm);
    }
    let mut chunks = &bytes[12..];
    let mut mono = false;
    while let Some((header, body)) = chunks.split_first_chunk::<8>() {
        let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
        let data = body.get(..len).ok_or(SpeechError::InvalidPcm)?;
        if &header[..4] == b"fmt " {
            mono = data.starts_with(&[1, 0, 1, 0, 128, 62, 0, 0, 0, 125, 0, 0, 2, 0, 16, 0]);
        } else if &header[..4] == b"data" && mono && len.is_multiple_of(2) {
            return Ok(data
                .as_chunks::<2>()
                .0
                .iter()
                .map(|p| f32::from(i16::from_le_bytes(*p)) / 32768.)
                .collect());
        }
        chunks = body.get(len + len % 2..).ok_or(SpeechError::InvalidPcm)?;
    }
    Err(SpeechError::InvalidPcm)
}

fn lexical(text: &str) {
    eprintln!("transcript={text}");
    let lower = text.to_ascii_lowercase();
    for word in ["fellow", "americans", "ask", "country"] {
        assert!(
            lower
                .split(|c: char| !c.is_ascii_alphabetic())
                .any(|w| w == word),
            "{text}"
        );
    }
}

#[test]
fn mono_pcm_fixture_rejects_truncation_and_wrong_rate() -> Test {
    let mut bytes = b"RIFF\x28\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\x3e\0\0\0\x7d\0\0\x02\0\x10\0data\x04\0\0\0\0\x80\0\x40".to_vec();
    assert_eq!(wav(&bytes)?, [-1., 0.5]);
    assert!(wav(&bytes[..bytes.len() - 1]).is_err());
    bytes[24] = 0;
    assert!(wav(&bytes).is_err());
    Ok(())
}

fn wait_for_idle(engine: &SpeechEngine, realtime: bool) {
    let mut state = engine.shared.state.lock();
    let delay = Duration::from_millis(300_000);
    assert_eq!(state.timeout, Some(delay));
    let start = Instant::now();
    let idle = state.idle_since;
    if !realtime {
        // Exercise the real timer and its boundary without slowing ordinary CI.
        state.idle_since = Some(start - delay);
        engine.shared.changed.notify_all();
    }
    let deadline = start + delay + Duration::from_secs(10);
    while state.loaded.is_some() {
        assert!(
            !engine
                .shared
                .changed
                .wait_until(&mut state, deadline)
                .timed_out()
        );
    }
    if realtime {
        assert!(idle.is_some_and(|since| since.elapsed() >= delay));
    }
    eprintln!("idle_wait={:?}", start.elapsed());
}

#[test]
fn speech_min5_unload_with_available_backend() -> Test {
    let dir = std::env::var_os("COOP_SPEECH_TEST_MODELS").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.cache/speech-models"),
        PathBuf::from,
    );
    let file = dir.join("ggml-tiny.en.bin");
    if file.is_file() && dir.join("jfk.wav").is_file() {
        return run_real_speech(&dir, &file);
    }
    assert!(
        std::env::var_os("COOP_SPEECH_REALTIME_IDLE").is_none()
            && std::env::var_os("COOP_SPEECH_TEST_MODELS").is_none(),
        "requested speech verification requires ggml-tiny.en.bin and jfk.wav"
    );
    let _adapter = TestAdapter::enable();
    let model = test_path("idle-adapter")?;
    fs::write(&model, fixture())?;
    let engine = SpeechEngine::new(SpeechUnloadTimeout::Min5)?;
    let key = ModelKey::new("idle", &model, AccelerationPolicy::Cpu);
    let samples = [0.1; 512];
    let options = format!("{{\"address\":{}}}", samples.as_ptr() as usize);
    let pcm = BorrowedPcm16kMono::new(&samples)?;
    assert_eq!(engine.transcribe(&key, pcm, &options)?.committed, "borrowed");
    assert!(engine.generation().is_some());
    wait_for_idle(&engine, false);
    assert_eq!(engine.generation(), None);
    Ok(())
}

fn run_real_speech(dir: &Path, file: &Path) -> Test {
    if std::env::var_os("COOP_ASR_ISOLATED").is_none() {
        let child = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", "engine::tests::whisper::speech_min5_unload_with_available_backend", "--nocapture"])
            .env("COOP_ASR_ISOLATED", "1")
            .output()?;
        assert!(child.status.success() && String::from_utf8_lossy(&child.stdout).contains("1 passed"),
            "isolated transcription did not pass: {child:?}");
        return Ok(());
    }
    let samples = wav(&fs::read(dir.join("jfk.wav"))?)?;
    let pcm = BorrowedPcm16kMono::new(&samples)?;
    let engine = SpeechEngine::new(SpeechUnloadTimeout::Min5)?;
    let key = ModelKey::new("tiny.en", file, AccelerationPolicy::Auto);
    #[cfg(any(windows, target_os = "linux"))]
    let before = memory()?;
    lexical(&engine.transcribe(&key, pcm, "{}")?.committed);
    let generation = engine.generation().ok_or(SpeechError::Cancelled)?;
    let bytes = file.metadata()?.len() as usize;
    assert_eq!(mapped(generation), bytes);
    eprintln!("mapped={bytes}");
    #[cfg(any(windows, target_os = "linux"))]
    let loaded = memory()?;
    wait_for_idle(
        &engine,
        std::env::var_os("COOP_SPEECH_REALTIME_IDLE").is_some(),
    );
    assert_eq!(mapped(generation), 0);
    assert_eq!(engine.generation(), None);
    #[cfg(any(windows, target_os = "linux"))]
    {
        let after = memory()?;
        assert!(loaded >= after + bytes * 9 / 10);
        // Allocators may keep small arenas and process-wide ggml tables.
        assert!(after <= before + 32 * 1024 * 1024);
    }
    let gguf = dir.join("whisper-tiny.en-Q8_0.gguf");
    let key = if gguf.exists() {
        ModelKey::new("tiny-q8", gguf, AccelerationPolicy::Cpu)
    } else {
        key
    };
    engine.set_timeout(SpeechUnloadTimeout::Immediately);
    let chunks = samples
        .chunks(8192)
        .map(BorrowedPcm16kMono::new)
        .collect::<Result<Vec<_>, _>>()?;
    let updates = engine.transcribe_chunks(&key, &chunks, "{}")?;
    assert_eq!(updates.len(), chunks.len() + 1);
    lexical(&updates[chunks.len()].text.committed);
    assert_eq!(engine.generation(), None);
    Ok(())
}
