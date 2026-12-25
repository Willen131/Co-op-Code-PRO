//! Audio on the wire is little-endian. The C ABI takes native aligned floats.
pub use crate::lifecycle::UnloadTimeoutPreset;
use crate::SpeechError;
use std::{borrow::Cow, marker::PhantomData};

pub const SAMPLE_RATE_HZ: u32 = 16_000;
pub const MAX_SAMPLES: usize = 4_800_000;
pub const MAX_OPTIONS_BYTES: usize = 128_000;

#[derive(Debug, Clone, Copy)]
pub struct BorrowedPcm16kMono<'a>(&'a [f32]);

/// Layout of CoopBorrowedPcmF32. Only pass to synchronous borrowed calls.
#[repr(C)]
pub struct CoopBorrowedPcmF32<'a> {
    samples: *const f32,
    sample_count: usize,
    sample_rate_hz: u32,
    lifetime: PhantomData<&'a [f32]>,
}

impl<'a> BorrowedPcm16kMono<'a> {
    pub fn new(samples: &'a [f32]) -> Result<Self, SpeechError> {
        if !(1..=MAX_SAMPLES).contains(&samples.len())
            || !samples.iter().all(|x| (-1.0..=1.0).contains(x))
        {
            return Err(SpeechError::InvalidPcm);
        }
        Ok(Self(samples))
    }

    pub fn samples(self) -> &'a [f32] {
        self.0
    }

    pub fn as_ffi(self) -> CoopBorrowedPcmF32<'a> {
        CoopBorrowedPcmF32 {
            samples: self.0.as_ptr(),
            sample_count: self.0.len(),
            sample_rate_hz: SAMPLE_RATE_HZ,
            lifetime: PhantomData,
        }
    }
}

#[derive(Debug)]
pub struct TranscribeBody<'a, Options> {
    pub options: Options,
    samples: Cow<'a, [f32]>,
}

impl<Options> TranscribeBody<'_, Options> {
    pub fn pcm(&self) -> BorrowedPcm16kMono<'_> {
        BorrowedPcm16kMono(&self.samples)
    }

    /// Returns true when the PCM samples are borrowed zero-copy without heap allocation.
    pub fn is_borrowed(&self) -> bool {
        matches!(self.samples, Cow::Borrowed(_))
    }
}

/// Parse /api/voice/transcribe. The caller supplies its JSON schema decoder
/// (e.g. serde_json::from_str) so options are validated exactly once.
pub fn parse_transcribe_body<'a, Options, E>(
    body: &'a [u8],
    decode_options: impl FnOnce(&'a str) -> Result<Options, E>,
) -> Result<TranscribeBody<'a, Options>, SpeechError> {
    let (header, payload) = body
        .split_first_chunk::<4>()
        .ok_or(SpeechError::InvalidOptions)?;
    let len = u32::from_le_bytes(*header) as usize;
    if !(1..=MAX_OPTIONS_BYTES).contains(&len) || len > payload.len() {
        return Err(SpeechError::InvalidOptions);
    }
    let (json, bytes) = payload.split_at(len);
    if !(4..=MAX_SAMPLES * 4).contains(&bytes.len()) || !bytes.len().is_multiple_of(4) {
        return Err(SpeechError::InvalidPcm);
    }
    let json = str::from_utf8(json).map_err(|_| SpeechError::InvalidOptions)?;
    let options = decode_options(json).map_err(|_| SpeechError::InvalidOptions)?;
    let samples = decode_pcm(bytes);
    BorrowedPcm16kMono::new(&samples)?;
    Ok(TranscribeBody { options, samples })
}

/// Zero-allocation parser for mutable `/api/voice/transcribe` buffers.
/// When the variable-length JSON header leaves PCM misaligned on a non-4-byte offset,
/// shifts the PCM payload down by 1..=3 bytes in place over the consumed header so
/// the returned `TranscribeBody` borrows aligned `&[f32]` without allocating.
pub fn parse_transcribe_body_mut<'a, Options, E>(
    body: &'a mut [u8],
    decode_options: impl FnOnce(&str) -> Result<Options, E>,
) -> Result<TranscribeBody<'a, Options>, SpeechError> {
    let (header, payload) = body
        .split_first_chunk::<4>()
        .ok_or(SpeechError::InvalidOptions)?;
    let len = u32::from_le_bytes(*header) as usize;
    if !(1..=MAX_OPTIONS_BYTES).contains(&len) || len > payload.len() {
        return Err(SpeechError::InvalidOptions);
    }
    let pcm_start = 4 + len;
    let pcm_len = body.len() - pcm_start;
    if !(4..=MAX_SAMPLES * 4).contains(&pcm_len) || !pcm_len.is_multiple_of(4) {
        return Err(SpeechError::InvalidPcm);
    }
    let json = str::from_utf8(&body[4..pcm_start]).map_err(|_| SpeechError::InvalidOptions)?;
    let options = decode_options(json).map_err(|_| SpeechError::InvalidOptions)?;

    #[cfg(target_endian = "little")]
    let aligned_slice: &'a [u8] = {
        let misalignment = (body[pcm_start..].as_ptr() as usize) & (align_of::<f32>() - 1);
        // pcm_start >= 5 guarantees misalignment (0..=3) fits inside the consumed header prefix.
        let aligned_start = pcm_start - misalignment;
        if misalignment != 0 {
            body.copy_within(pcm_start.., aligned_start);
        }
        &body[aligned_start..aligned_start + pcm_len]
    };
    #[cfg(not(target_endian = "little"))]
    let aligned_slice: &'a [u8] = &body[pcm_start..];

    let samples = decode_pcm(aligned_slice);
    BorrowedPcm16kMono::new(&samples)?;
    Ok(TranscribeBody { options, samples })
}

/// Encodes `/api/voice/transcribe` with trailing JSON whitespace padding so the PCM
/// payload starts on a 4-byte boundary and decodes zero-copy without shifting.
pub fn encode_aligned_transcribe_body(
    options_json: &str,
    pcm: BorrowedPcm16kMono<'_>,
) -> Result<Vec<u8>, SpeechError> {
    let raw_len = options_json.len();
    let pad = (4 - (raw_len & 3)) & 3;
    let padded_len = raw_len.checked_add(pad).ok_or(SpeechError::InvalidOptions)?;
    if !(1..=MAX_OPTIONS_BYTES).contains(&padded_len) {
        return Err(SpeechError::InvalidOptions);
    }
    let pcm_bytes_len = pcm
        .samples()
        .len()
        .checked_mul(4)
        .ok_or(SpeechError::InvalidPcm)?;
    let mut out = Vec::with_capacity(4 + padded_len + pcm_bytes_len);
    out.extend_from_slice(&(padded_len as u32).to_le_bytes());
    out.extend_from_slice(options_json.as_bytes());
    out.resize(4 + padded_len, b' ');
    for &sample in pcm.samples() {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    Ok(out)
}

/// Decodes and validates a little-endian f32 PCM byte slice, borrowing zero-copy when aligned.
pub fn decode_pcm_le_bytes(bytes: &[u8]) -> Result<Cow<'_, [f32]>, SpeechError> {
    if !(4..=MAX_SAMPLES * 4).contains(&bytes.len()) || !bytes.len().is_multiple_of(4) {
        return Err(SpeechError::InvalidPcm);
    }
    let samples = decode_pcm(bytes);
    BorrowedPcm16kMono::new(&samples)?;
    Ok(samples)
}

fn decode_pcm(bytes: &[u8]) -> Cow<'_, [f32]> {
    #[cfg(target_endian = "little")]
    {
        // SAFETY: Every f32 bit pattern is valid. align_to checks alignment
        // and the returned slice borrows the same immutable storage.
        let (prefix, samples, suffix) = unsafe { bytes.align_to::<f32>() };
        if prefix.is_empty() && suffix.is_empty() {
            return Cow::Borrowed(samples);
        }
        // Single vectorized memcpy for unaligned immutable little-endian slices.
        let count = bytes.len() / 4;
        let mut aligned = Vec::<f32>::with_capacity(count);
        // SAFETY: aligned has capacity for `count` f32s (count * 4 bytes), source is valid
        // for `count * 4` bytes, regions do not overlap, and every f32 bit pattern is valid.
        unsafe {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                aligned.as_mut_ptr().cast::<u8>(),
                count * 4,
            );
            aligned.set_len(count);
        }
        Cow::Owned(aligned)
    }
    #[cfg(not(target_endian = "little"))]
    {
        let (words, _) = bytes.as_chunks::<4>();
        Cow::Owned(words.iter().copied().map(f32::from_le_bytes).collect())
    }
}
