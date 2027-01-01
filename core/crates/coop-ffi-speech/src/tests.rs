use crate::{
    SpeechError,
    lifecycle::{AccelerationPolicy, SpeechHandle, SpeechUnloadTimeout},
    pcm::{BorrowedPcm16kMono, MAX_OPTIONS_BYTES, MAX_SAMPLES, parse_transcribe_body},
    vad_contract::*,
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[test]
fn error_enum_formats_its_message() {
    let error = SpeechError::AbiMismatch {
        expected: 1,
        found: 2,
    };
    assert_eq!(
        error.to_string(),
        "speech ABI version mismatch: expected 1, found 2"
    );
    assert!(format!("{error:?}").contains("AbiMismatch"));
}

fn request(json: &[u8], pcm: &[u8]) -> Vec<u8> {
    let len = (json.len() as u32).to_le_bytes();
    [&len[..], json, pcm].concat()
}

fn decode_empty_options(json: &str) -> Result<&str, ()> {
    json.trim().eq("{}").then_some(json).ok_or(())
}

#[test]
fn borrows_aligned_samples_and_realigns_wire_floats() -> Result<(), SpeechError> {
    let samples = [-1.0_f32, 0.25, 1.0];
    let pcm = BorrowedPcm16kMono::new(&samples)?;
    assert_eq!(pcm.samples().as_ptr(), samples.as_ptr());
    let bytes: Vec<u8> = samples.iter().flat_map(|x| x.to_le_bytes()).collect();
    for padding in 0..4 {
        let body = request(b"{}  ", &bytes);
        let mut storage = vec![0; padding];
        storage.extend_from_slice(&body);
        let input = &storage[padding..];
        let parsed = parse_transcribe_body(input, decode_empty_options)?;
        assert_eq!(parsed.options, "{}  ");
        assert_eq!(parsed.pcm().samples(), samples);
        let ptr = input[8..].as_ptr().cast::<f32>();
        if cfg!(target_endian = "little") && ptr.is_aligned() {
            assert_eq!(parsed.pcm().samples().as_ptr(), ptr);
        }
    }
    Ok(())
}

#[test]
fn rejects_invalid_transcribe_options_and_truncated_headers() {
    let pcm = 0.5_f32.to_le_bytes();
    for body in [
        vec![],
        vec![0; 3],
        vec![2, 0, 0, 0, 123],
        u32::MAX.to_le_bytes().to_vec(),
        request(&[], &pcm),
        request(&[0xff], &pcm),
        request(b"{", &pcm),
        request(&vec![b' '; MAX_OPTIONS_BYTES + 1], &pcm),
    ] {
        assert!(matches!(
            parse_transcribe_body(&body, decode_empty_options),
            Err(SpeechError::InvalidOptions)
        ));
    }
}

#[test]
fn checks_sample_range_finiteness_and_whole_words() {
    for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.01, 1.01] {
        let body = request(b"{}", &value.to_le_bytes());
        assert!(matches!(
            parse_transcribe_body(&body, decode_empty_options),
            Err(SpeechError::InvalidPcm)
        ));
    }
    for count in [0, 1, 2, 3, 5, 6, 7] {
        let body = request(b"{}", &vec![0; count]);
        assert!(matches!(
            parse_transcribe_body(&body, decode_empty_options),
            Err(SpeechError::InvalidPcm)
        ));
    }
}

#[test]
fn permits_exact_wire_limits_and_rejects_one_more_sample() -> Result<(), SpeechError> {
    let mut options = vec![b' '; MAX_OPTIONS_BYTES];
    options[..2].copy_from_slice(b"{}");
    let mut body = request(&options, &[]);
    body.resize(body.len() + MAX_SAMPLES * 4, 0);
    let parsed = parse_transcribe_body(&body, decode_empty_options)?;
    assert_eq!(parsed.pcm().samples().len(), MAX_SAMPLES);
    drop(parsed);
    body.extend_from_slice(&0.0_f32.to_le_bytes());
    assert!(matches!(
        parse_transcribe_body(&body, decode_empty_options),
        Err(SpeechError::InvalidPcm)
    ));
    Ok(())
}

#[test]
fn all_unload_tiers_and_default_are_stable() {
    use SpeechUnloadTimeout::*;
    assert_eq!(SpeechUnloadTimeout::default(), Min5);
    assert_eq!(
        [Never, Immediately, Min2, Min5, Min10, Min15, Hour1].map(SpeechUnloadTimeout::millis),
        [
            None,
            Some(0),
            Some(120_000),
            Some(300_000),
            Some(600_000),
            Some(900_000),
            Some(3_600_000)
        ]
    );
}

#[test]
fn retries_only_an_uncancelled_auto_gpu_failure_once() {
    use AccelerationPolicy::*;
    let mut auto = Auto;
    assert!(!auto.retry_after_failure(false, false));
    assert!(!auto.retry_after_failure(true, true));
    assert!(auto.retry_after_failure(true, false));
    assert_eq!(auto, Cpu);
    assert!(!auto.retry_after_failure(true, false));
    assert!(!GpuDevice("gpu:1".into()).retry_after_failure(true, false));
    assert!(!Cpu.retry_after_failure(true, false));
}

struct Probe(Arc<AtomicUsize>);

impl Drop for Probe {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn stale_generation_is_rejected_and_last_lease_releases_once() -> Result<(), SpeechError> {
    let drops = Arc::new(AtomicUsize::new(0));
    let owner = SpeechHandle::load(|_| Ok(Probe(drops.clone())))?;
    let id = owner.generation();
    let first = owner.lease(id)?;
    let second = owner.lease(id)?;
    assert_eq!(second.generation(), id);
    let borrowed = first.handle()?;
    drop(owner);
    assert_eq!(borrowed.0.load(Ordering::SeqCst), 0);
    assert!(first.is_cancelled());
    drop(first);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    let replacement = SpeechHandle::load(Ok)?;
    assert!(matches!(replacement.lease(id), Err(SpeechError::Cancelled)));
    drop(second);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    Ok(())
}

#[test]
fn shutdown_stops_admission_and_joins_worker_before_return() -> Result<(), SpeechError> {
    let drops = Arc::new(AtomicUsize::new(0));
    let model = SpeechHandle::load(|_| Ok(Probe(drops.clone())))?;
    let lease = model.lease(model.generation())?;
    model.cancel();
    assert!(matches!(
        model.lease(model.generation()),
        Err(SpeechError::Cancelled)
    ));
    std::thread::scope(|scope| {
        scope.spawn(move || {
            assert!(matches!(lease.handle(), Err(SpeechError::Cancelled)));
            drop(lease);
        });
        model.cancel_join_unload();
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    });
    Ok(())
}

#[test]
fn silero_filter_and_offline_hysteresis_have_distinct_boundaries() -> Result<(), SpeechError> {
    assert_eq!((FRAME_SAMPLES, FRAME_MS, FILTER_START_FRAMES), (512, 32, 2));
    assert_eq!(PRE_ROLL_FRAMES, 15);
    assert_eq!(STREAMING_POST_ROLL_FRAMES, 52);
    assert_eq!(OFFLINE_POST_ROLL_FRAMES, 15);
    assert!(!VadProbability::new(0.3)?.filter_speech());
    let quiet = VadProbability::new(0.3_f32.next_up())?;
    assert!(quiet.filter_speech() && quiet.offline_silence());
    assert!(!VadProbability::new(0.35)?.offline_silence());
    assert!(!VadProbability::new(0.5_f32.next_down())?.offline_start());
    assert!(VadProbability::new(0.5)?.offline_start());
    for score in [f32::NAN, f32::INFINITY, -0.01, 1.01] {
        assert!(VadProbability::new(score).is_err());
    }
    Ok(())
}

#[test]
fn in_place_transcribe_parser_borrows_zero_copy_for_every_misaligned_header()
-> Result<(), SpeechError> {
    let samples = [-1.0_f32, -0.5, 0.0, 0.25, 0.75, 1.0];
    let bytes: Vec<u8> = samples.iter().flat_map(|x| x.to_le_bytes()).collect();
    for json in [b"{}".as_slice(), b"{} ", b"{}  ", b"{}   "] {
        for base_pad in 0..4usize {
            let body = request(json, &bytes);
            let mut storage = vec![0u8; base_pad];
            storage.extend_from_slice(&body);
            let parsed = crate::pcm::parse_transcribe_body_mut(&mut storage[base_pad..], |s| {
                s.trim().eq("{}").then(|| s.to_owned()).ok_or(())
            })?;
            assert_eq!(parsed.pcm().samples(), samples);
            if cfg!(target_endian = "little") {
                assert!(parsed.is_borrowed(), "expected zero-copy borrow for len={}", json.len());
            }
        }
    }
    let aligned_wire =
        crate::pcm::encode_aligned_transcribe_body("{}", BorrowedPcm16kMono::new(&samples)?)?;
    let parsed = parse_transcribe_body(&aligned_wire, decode_empty_options)?;
    assert_eq!(parsed.pcm().samples(), samples);
    if cfg!(target_endian = "little") {
        assert!(parsed.is_borrowed());
    }
    Ok(())
}

#[test]
fn unload_timeout_preset_parses_contract_shorthand_and_seconds() -> Result<(), SpeechError> {
    use crate::lifecycle::{SpeechUnloadTimeout::*, UnloadTimeoutPreset};
    use std::time::Duration;

    assert_eq!(UnloadTimeoutPreset::parse("never")?, UnloadTimeoutPreset::Preset(Never));
    assert_eq!(UnloadTimeoutPreset::parse("OFF")?, UnloadTimeoutPreset::Preset(Never));
    assert_eq!(UnloadTimeoutPreset::parse("immediately")?, UnloadTimeoutPreset::Preset(Immediately));
    assert_eq!(UnloadTimeoutPreset::parse("0")?, UnloadTimeoutPreset::Preset(Immediately));
    assert_eq!(UnloadTimeoutPreset::parse("2m")?, UnloadTimeoutPreset::Preset(Min2));
    assert_eq!(UnloadTimeoutPreset::parse("min_5")?, UnloadTimeoutPreset::Preset(Min5));
    assert_eq!(UnloadTimeoutPreset::parse(" 5m ")?, UnloadTimeoutPreset::Preset(Min5));
    assert_eq!(UnloadTimeoutPreset::parse("10min")?, UnloadTimeoutPreset::Preset(Min10));
    assert_eq!(UnloadTimeoutPreset::parse("15m")?, UnloadTimeoutPreset::Preset(Min15));
    assert_eq!(UnloadTimeoutPreset::parse("900")?, UnloadTimeoutPreset::Preset(Min15));
    assert_eq!(UnloadTimeoutPreset::parse("1h")?, UnloadTimeoutPreset::Preset(Hour1));
    assert_eq!(UnloadTimeoutPreset::parse("hour_1")?, UnloadTimeoutPreset::Preset(Hour1));
    let custom = UnloadTimeoutPreset::parse("45s")?;
    assert_eq!(custom, UnloadTimeoutPreset::CustomSeconds(45));
    assert_eq!(custom.duration(), Some(Duration::from_secs(45)));
    assert_eq!(custom.to_speech_unload_timeout(), Min2);
    assert_eq!(UnloadTimeoutPreset::parse("45")?, custom);
    assert_eq!("15m".parse::<SpeechUnloadTimeout>()?, Min15);

    for bad in ["", "   ", "-5", "abc", "5x", "999999999", "25h"] {
        assert!(UnloadTimeoutPreset::parse(bad).is_err(), "should reject {bad:?}");
    }
    Ok(())
}

#[test]
fn silero_vad_is_send_and_sync_for_gateway_sharing() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<crate::vad::SileroVad>();
}
