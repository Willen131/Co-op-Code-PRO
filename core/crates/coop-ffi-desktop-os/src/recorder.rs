use crate::DesktopOsError;
use std::num::NonZeroU32;

pub const MIN_BITRATE_BPS: u32 = 2_500_000;
pub const MAX_BITRATE_BPS: u32 = 50_000_000;

/// Round pixels/sec * 0.05 exactly, including half-way values and large dimensions.
pub fn calculate_bitrate(width: u32, height: u32, fps: u32) -> u32 {
    let pixels = u128::from(width) * u128::from(height) * u128::from(fps);
    ((pixels + 10) / 20).clamp(u128::from(MIN_BITRATE_BPS), u128::from(MAX_BITRATE_BPS)) as u32
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum RecorderCodec {
    H264Mp4 = 0,
    Vp9Webm = 1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum RecorderFps {
    Fps30 = 30,
    Fps60 = 60,
}

impl TryFrom<u32> for RecorderFps {
    type Error = DesktopOsError;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        match value {
            30 => Ok(Self::Fps30),
            60 => Ok(Self::Fps60),
            _ => Err(DesktopOsError::InvalidArgument("fps")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecorderConfig {
    pub width: NonZeroU32,
    pub height: NonZeroU32,
    pub fps: RecorderFps,
    pub codec: RecorderCodec,
    pub hw_accel: bool,
}

impl RecorderConfig {
    pub fn bitrate_bps(&self) -> u32 {
        calculate_bitrate(self.width.get(), self.height.get(), self.fps as u32)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerPhase {
    Move,
    Down,
    Up,
    Click,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum OverlayInputEvent<'a> {
    Pointer { phase: PointerPhase, x: f32, y: f32 },
    Keystroke { label: Option<&'a str>, held: bool },
    Clear,
}

/// One session per handle. Drop cancels an undrained recording and destroys the handle.
pub trait MediaRecorderContract: Sized {
    type Texture: ?Sized;

    fn start(config: RecorderConfig) -> Result<Self, DesktopOsError>;

    /// Texture and overlay timestamps use the same monotonic clock in microseconds.
    fn submit_texture(
        &mut self,
        texture: &Self::Texture,
        pts_us: u64,
    ) -> Result<(), DesktopOsError>;

    fn push_input(
        &mut self,
        input: OverlayInputEvent<'_>,
        pts_us: u64,
    ) -> Result<(), DesktopOsError>;

    /// Transfer the finalized container into owned bytes before destroying the handle.
    fn stop_and_drain(self) -> Result<Vec<u8>, DesktopOsError>;
}
