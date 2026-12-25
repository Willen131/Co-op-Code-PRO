use crate::SpeechError;
use parking_lot::Mutex;
use std::str::FromStr;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc,
};
use std::time::Duration;

pub const MAX_UNLOAD_TIMEOUT_SECS: u64 = 86_400;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SpeechUnloadTimeout {
    Never,
    Immediately,
    Min2,
    #[default]
    Min5,
    Min10,
    Min15,
    Hour1,
}

impl SpeechUnloadTimeout {
    pub const fn millis(self) -> Option<u64> {
        match self {
            Self::Never => None,
            Self::Immediately => Some(0),
            Self::Min2 => Some(120_000),
            Self::Min5 => Some(300_000),
            Self::Min10 => Some(600_000),
            Self::Min15 => Some(900_000),
            Self::Hour1 => Some(3_600_000),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Never => "never",
            Self::Immediately => "immediately",
            Self::Min2 => "min_2",
            Self::Min5 => "min_5",
            Self::Min10 => "min_10",
            Self::Min15 => "min_15",
            Self::Hour1 => "hour_1",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, SpeechError> {
        UnloadTimeoutPreset::parse(raw).map(UnloadTimeoutPreset::to_speech_unload_timeout)
    }
}

impl FromStr for SpeechUnloadTimeout {
    type Err = SpeechError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// Parsed speech model unload timeout supporting contract tier keys (`"min_5"`, `"min_15"`,
/// `"never"`), shorthand strings (`"5m"`, `"15m"`, `"1h"`), and integer seconds (`"300"`, `"45s"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnloadTimeoutPreset {
    Preset(SpeechUnloadTimeout),
    CustomSeconds(u64),
}

impl Default for UnloadTimeoutPreset {
    fn default() -> Self {
        Self::Preset(SpeechUnloadTimeout::default())
    }
}

impl From<SpeechUnloadTimeout> for UnloadTimeoutPreset {
    fn from(value: SpeechUnloadTimeout) -> Self {
        Self::Preset(value)
    }
}

impl UnloadTimeoutPreset {
    fn from_seconds(secs: u64) -> Result<Self, SpeechError> {
        if secs > MAX_UNLOAD_TIMEOUT_SECS {
            return Err(SpeechError::InvalidOptions);
        }
        Ok(match secs {
            0 => Self::Preset(SpeechUnloadTimeout::Immediately),
            120 => Self::Preset(SpeechUnloadTimeout::Min2),
            300 => Self::Preset(SpeechUnloadTimeout::Min5),
            600 => Self::Preset(SpeechUnloadTimeout::Min10),
            900 => Self::Preset(SpeechUnloadTimeout::Min15),
            3_600 => Self::Preset(SpeechUnloadTimeout::Hour1),
            other => Self::CustomSeconds(other),
        })
    }

    pub fn parse(raw: &str) -> Result<Self, SpeechError> {
        let norm = raw.trim().to_ascii_lowercase();
        if norm.is_empty() {
            return Err(SpeechError::InvalidOptions);
        }
        match norm.as_str() {
            "never" | "off" | "none" => return Ok(Self::Preset(SpeechUnloadTimeout::Never)),
            "immediately" | "immediate" => {
                return Ok(Self::Preset(SpeechUnloadTimeout::Immediately));
            }
            "min_2" => return Ok(Self::Preset(SpeechUnloadTimeout::Min2)),
            "min_5" => return Ok(Self::Preset(SpeechUnloadTimeout::Min5)),
            "min_10" => return Ok(Self::Preset(SpeechUnloadTimeout::Min10)),
            "min_15" => return Ok(Self::Preset(SpeechUnloadTimeout::Min15)),
            "hour_1" => return Ok(Self::Preset(SpeechUnloadTimeout::Hour1)),
            _ => {}
        }
        let (digits, mult) = if let Some(v) = norm.strip_suffix("min") {
            (v, 60u64)
        } else if let Some(v) = norm.strip_suffix("hr") {
            (v, 3_600u64)
        } else if let Some(v) = norm.strip_suffix('m') {
            (v, 60u64)
        } else if let Some(v) = norm.strip_suffix('h') {
            (v, 3_600u64)
        } else if let Some(v) = norm.strip_suffix('s') {
            (v, 1u64)
        } else {
            (norm.as_str(), 1u64)
        };
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(SpeechError::InvalidOptions);
        }
        let count = digits
            .parse::<u64>()
            .map_err(|_| SpeechError::InvalidOptions)?;
        let secs = count
            .checked_mul(mult)
            .ok_or(SpeechError::InvalidOptions)?;
        Self::from_seconds(secs)
    }

    pub const fn millis(self) -> Option<u64> {
        match self {
            Self::Preset(tier) => tier.millis(),
            Self::CustomSeconds(secs) => Some(secs.saturating_mul(1_000)),
        }
    }

    pub const fn duration(self) -> Option<Duration> {
        match self.millis() {
            Some(ms) => Some(Duration::from_millis(ms)),
            None => None,
        }
    }

    pub const fn to_speech_unload_timeout(self) -> SpeechUnloadTimeout {
        match self {
            Self::Preset(tier) => tier,
            Self::CustomSeconds(0) => SpeechUnloadTimeout::Immediately,
            Self::CustomSeconds(1..=120) => SpeechUnloadTimeout::Min2,
            Self::CustomSeconds(121..=300) => SpeechUnloadTimeout::Min5,
            Self::CustomSeconds(301..=600) => SpeechUnloadTimeout::Min10,
            Self::CustomSeconds(601..=900) => SpeechUnloadTimeout::Min15,
            Self::CustomSeconds(_) => SpeechUnloadTimeout::Hour1,
        }
    }

    pub const fn as_contract_str(self) -> Option<&'static str> {
        match self {
            Self::Preset(tier) => Some(tier.as_str()),
            Self::CustomSeconds(_) => None,
        }
    }
}

impl FromStr for UnloadTimeoutPreset {
    type Err = SpeechError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// One policy per load/inference sequence. Explicit device choices are sticky.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum AccelerationPolicy {
    #[default]
    Auto,
    Cpu,
    GpuDevice(String),
}

impl AccelerationPolicy {
    /// Call only after a failed attempt. A successful transition consumes the retry.
    pub fn retry_after_failure(&mut self, attempted_gpu: bool, cancelled: bool) -> bool {
        if *self == Self::Auto && attempted_gpu && !cancelled {
            *self = Self::Cpu;
            return true;
        }
        false
    }
}

static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

struct Generation<T> {
    id: u64,
    cancelled: AtomicBool,
    handle: T,
}

/// T owns one native handle and unloads it in Drop. Serialize native calls
/// through T if it is shared across workers. Owner drop cancels immediately,
/// deferring destruction until the last lease exits.
pub struct SpeechHandle<T> {
    shared: Arc<Generation<T>>,
    admission: Mutex<Option<mpsc::Sender<()>>>,
    drained: Mutex<mpsc::Receiver<()>>,
}

/// Hold for the entire synchronous call, or for a stream until its destruction.
pub struct InFlightLease<T> {
    shared: Arc<Generation<T>>,
    // Fields drop in declaration order. Disconnect only after releasing the Arc.
    _in_flight: mpsc::Sender<()>,
}

impl<T> SpeechHandle<T> {
    pub fn load(load: impl FnOnce(u64) -> Result<T, SpeechError>) -> Result<Self, SpeechError> {
        let id = NEXT_GENERATION
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| SpeechError::GenerationExhausted)?;
        let handle = load(id)?;
        let (admission, drained) = mpsc::channel();
        Ok(Self {
            shared: Arc::new(Generation {
                id,
                handle,
                cancelled: AtomicBool::new(false),
            }),
            admission: Mutex::new(Some(admission)),
            drained: Mutex::new(drained),
        })
    }

    pub fn generation(&self) -> u64 {
        self.shared.id
    }

    pub fn lease(&self, generation: u64) -> Result<InFlightLease<T>, SpeechError> {
        if generation != self.generation() || self.shared.cancelled.load(Ordering::Acquire) {
            return Err(SpeechError::Cancelled);
        }
        let sender = self
            .admission
            .lock()
            .clone()
            .ok_or(SpeechError::Cancelled)?;
        Ok(InFlightLease {
            shared: Arc::clone(&self.shared),
            _in_flight: sender,
        })
    }

    pub fn cancel(&self) {
        self.shared.cancelled.store(true, Ordering::Release);
    }

    pub(crate) fn cancel_with(&self, interrupt: impl FnOnce(&T)) {
        self.cancel();
        interrupt(&self.shared.handle);
    }

    /// Blocking shutdown for the control thread. Do not hold a lease here.
    pub fn cancel_join_unload(self) {
        self.cancel();
        drop(self.admission.lock().take());
        // No values are sent. Disconnection joins all outstanding leases.
        let _ = self.drained.lock().recv();
    }
}

impl<T> Drop for SpeechHandle<T> {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl<T> InFlightLease<T> {
    pub fn generation(&self) -> u64 {
        self.shared.id
    }

    pub fn is_cancelled(&self) -> bool {
        self.shared.cancelled.load(Ordering::Acquire)
    }

    pub fn handle(&self) -> Result<&T, SpeechError> {
        if self.is_cancelled() {
            return Err(SpeechError::Cancelled);
        }
        Ok(&self.shared.handle)
    }
}
