//! Silero frame and decision parameters. Reset the scorer per recording.
use crate::{SpeechError, pcm::SAMPLE_RATE_HZ};

pub const FRAME_SAMPLES: usize = 512;
pub const FRAME_MS: usize = FRAME_SAMPLES * 1000 / SAMPLE_RATE_HZ as usize;
pub const FILTER_THRESHOLD: f32 = 0.3;
pub const FILTER_START_FRAMES: usize = 60_usize.div_ceil(FRAME_MS);
pub const PRE_ROLL_FRAMES: usize = 450_usize.div_ceil(FRAME_MS);
pub const STREAMING_POST_ROLL_FRAMES: usize = 1650_usize.div_ceil(FRAME_MS);
pub const OFFLINE_POST_ROLL_FRAMES: usize = PRE_ROLL_FRAMES;
pub const OFFLINE_START_THRESHOLD: f32 = 0.5;
pub const OFFLINE_SILENCE_THRESHOLD: f32 = 0.35;
pub const OFFLINE_MIN_SILENCE_MS: usize = 100;
pub const OFFLINE_MIN_SPEECH_MS_EXCLUSIVE: usize = 250;

#[derive(Debug, Clone, Copy)]
pub struct VadProbability(f32);

impl VadProbability {
    pub fn new(score: f32) -> Result<Self, SpeechError> {
        if !(0.0..=1.0).contains(&score) {
            return Err(SpeechError::InvalidProbability);
        }
        Ok(Self(score))
    }

    pub fn filter_speech(self) -> bool {
        self.0 > FILTER_THRESHOLD
    }

    pub fn offline_start(self) -> bool {
        self.0 >= OFFLINE_START_THRESHOLD
    }

    pub fn offline_silence(self) -> bool {
        self.0 < OFFLINE_SILENCE_THRESHOLD
    }
}
