//! @layer L1
//! @purpose Ownership, audio and VAD contracts for the native speech-engine C ABI
//! @invariants Depends only on L0 and the native C ABI; never coupled to coop-ffi-desktop-os or GUI libraries
//! @public-surface catalog, engine, lifecycle, pcm, vad, vad_contract, SpeechError, SpeechUnloadTimeout, UnloadTimeoutPreset, SileroVad, Segmenter

pub mod catalog;
pub mod engine;
pub mod lifecycle;
mod native;
pub mod pcm;
pub mod vad;
pub mod vad_contract;

pub use lifecycle::{SpeechUnloadTimeout, UnloadTimeoutPreset};
pub use vad::{Segmenter, SileroVad};

#[derive(Debug, thiserror::Error)]
pub enum SpeechError {
    #[error("speech ABI version mismatch: expected {expected}, found {found}")]
    AbiMismatch { expected: u32, found: u32 },
    #[error("invalid transcribe options")]
    InvalidOptions,
    #[error("invalid 16 kHz mono PCM")]
    InvalidPcm,
    #[error("invalid Silero probability")]
    InvalidProbability,
    #[error("speech handle cancelled or stale")]
    Cancelled,
    #[error("speech generation counter exhausted")]
    GenerationExhausted,
    #[error("native speech status {0}")]
    Native(i32),
    #[error("speech engine busy")]
    Busy,
    #[error("invalid model path")]
    InvalidPath,
}

#[cfg(test)]
mod tests;
