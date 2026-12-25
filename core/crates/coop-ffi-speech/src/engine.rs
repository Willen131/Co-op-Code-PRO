pub use crate::native::{Capabilities, Text};
use crate::{
    SpeechError,
    lifecycle::{
        AccelerationPolicy, InFlightLease, SpeechHandle, SpeechUnloadTimeout, UnloadTimeoutPreset,
    },
    native::Model,
    pcm::{BorrowedPcm16kMono, MAX_OPTIONS_BYTES, MAX_SAMPLES},
};
use parking_lot::{Condvar, Mutex};
use std::{
    ffi::CString,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelKey {
    pub model_id: String,
    pub acceleration: AccelerationPolicy,
    pub path: PathBuf,
}

impl ModelKey {
    pub fn new(
        id: impl Into<String>,
        path: impl AsRef<Path>,
        acceleration: AccelerationPolicy,
    ) -> Self {
        Self {
            model_id: id.into(),
            path: path.as_ref().into(),
            acceleration,
        }
    }
}

#[derive(Debug)]
pub struct Update {
    pub revision: u64,
    pub text: Text,
}

struct Loaded {
    key: ModelKey,
    gpu: bool,
    handle: SpeechHandle<Model>,
}

#[derive(Default)]
struct State {
    loaded: Option<Loaded>,
    idle_since: Option<Instant>,
    timeout: Option<Duration>,
    busy: bool,
    stop: bool,
    seq: u64,
}

impl State {
    fn take_loaded(&mut self) -> Option<Loaded> {
        self.idle_since = None;
        self.seq = self.seq.wrapping_add(1);
        self.loaded.take()
    }
}

fn load_handle(key: &ModelKey, cpu: bool) -> Result<Loaded, SpeechError> {
    let policy = if cpu {
        &AccelerationPolicy::Cpu
    } else {
        &key.acceleration
    };
    let handle = SpeechHandle::load(|generation| Model::load(&key.path, policy, generation))?;
    Ok(Loaded {
        gpu: *policy != AccelerationPolicy::Cpu,
        key: key.clone(),
        handle,
    })
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn install_or_drop(&self, seq: u64, loaded: Loaded) -> Result<(), SpeechError> {
        let stale = {
            let mut state = self.state.lock();
            if state.stop || state.seq != seq {
                Some(loaded)
            } else {
                state.loaded = Some(loaded);
                None
            }
        };
        if let Some(model) = stale {
            model.handle.cancel_join_unload();
            return Err(SpeechError::Cancelled);
        }
        Ok(())
    }

    fn unload_now(&self) {
        let old = self.state.lock().take_loaded();
        if let Some(model) = old {
            model.handle.cancel_with(Model::cancel);
            model.handle.cancel_join_unload();
        }
        self.changed.notify_all();
    }

    fn timer(&self) {
        let mut state = self.state.lock();
        while !state.stop {
            if let (Some(start), Some(delay)) = (state.idle_since, state.timeout) {
                let left = delay.saturating_sub(start.elapsed());
                if left.is_zero() {
                    let old = state.take_loaded();
                    drop(state);
                    if let Some(model) = old {
                        model.handle.cancel_join_unload();
                    }
                    self.changed.notify_all();
                    state = self.state.lock();
                    continue;
                }
                self.changed.wait_for(&mut state, left);
            } else {
                self.changed.wait(&mut state);
            }
        }
    }
}

pub struct SpeechEngine {
    shared: Arc<Shared>,
    timer: Option<thread::JoinHandle<()>>,
}

fn retryable(e: &SpeechError) -> bool {
    matches!(e, SpeechError::Native(4 | 5 | 6 | 8))
}

impl SpeechEngine {
    pub fn new(timeout: SpeechUnloadTimeout) -> std::io::Result<Self> {
        Self::new_with_preset(UnloadTimeoutPreset::from(timeout))
    }

    pub fn new_with_preset(preset: UnloadTimeoutPreset) -> std::io::Result<Self> {
        let shared = Arc::new(Shared::default());
        shared.state.lock().timeout = preset.duration();
        let worker = Arc::clone(&shared);
        let timer = thread::Builder::new()
            .name("speech-idle".into())
            .spawn(move || worker.timer())?;
        Ok(Self {
            shared,
            timer: Some(timer),
        })
    }

    pub fn set_timeout(&self, timeout: SpeechUnloadTimeout) {
        self.set_timeout_preset(UnloadTimeoutPreset::from(timeout));
    }

    pub fn set_timeout_preset(&self, preset: UnloadTimeoutPreset) {
        let duration = preset.duration();
        let old = {
            let mut state = self.shared.state.lock();
            state.timeout = duration;
            if !state.busy && duration == Some(Duration::ZERO) {
                state.take_loaded()
            } else {
                None
            }
        };
        if let Some(model) = old {
            model.handle.cancel_join_unload();
        }
        self.shared.changed.notify_all();
    }

    pub fn generation(&self) -> Option<u64> {
        self.shared
            .state
            .lock()
            .loaded
            .as_ref()
            .map(|s| s.handle.generation())
    }

    pub fn unload(&self) {
        self.shared.unload_now();
    }

    fn begin(&self, key: &ModelKey) -> Result<Operation<'_>, SpeechError> {
        let (old, seq) = {
            let mut state = self.shared.state.lock();
            if state.stop {
                return Err(SpeechError::Cancelled);
            }
            if state.busy {
                return Err(SpeechError::Busy);
            }
            if state.loaded.as_ref().is_some_and(|m| m.key == *key) {
                state.idle_since = None;
                state.busy = true;
                self.shared.changed.notify_all();
                return Ok(Operation {
                    shared: &self.shared,
                });
            }
            let old = state.take_loaded();
            state.busy = true;
            (old, state.seq)
        };
        let op = Operation {
            shared: &self.shared,
        };
        self.shared.changed.notify_all();
        if let Some(model) = old {
            model.handle.cancel_join_unload();
        }
        let loaded = match load_handle(key, false) {
            Ok(loaded) => loaded,
            Err(e) if key.acceleration == AccelerationPolicy::Auto && retryable(&e) => {
                load_handle(key, true)?
            }
            Err(e) => return Err(e),
        };
        self.shared.install_or_drop(seq, loaded)?;
        Ok(op)
    }

    pub fn capabilities(&self, key: &ModelKey) -> Result<Capabilities, SpeechError> {
        self.begin(key)?.run(|lease| Ok(lease.handle()?.caps))
    }

    pub fn transcribe(
        &self,
        key: &ModelKey,
        pcm: BorrowedPcm16kMono<'_>,
        options: &str,
    ) -> Result<Text, SpeechError> {
        let options = options_json(options)?;
        self.begin(key)?
            .run(|lease| lease.handle()?.transcribe(pcm, &options))
    }

    /// The caller owns all chunks through finish, including any CPU replay.
    pub fn transcribe_chunks(
        &self,
        key: &ModelKey,
        chunks: &[BorrowedPcm16kMono<'_>],
        options: &str,
    ) -> Result<Vec<Update>, SpeechError> {
        if chunks.len() > MAX_SAMPLES {
            return Err(SpeechError::InvalidPcm);
        }
        let mut count = 0usize;
        for chunk in chunks {
            count = count
                .checked_add(chunk.samples().len())
                .ok_or(SpeechError::InvalidPcm)?;
            if count > MAX_SAMPLES {
                return Err(SpeechError::InvalidPcm);
            }
        }
        if count == 0 {
            return Err(SpeechError::InvalidPcm);
        }
        let options = options_json(options)?;
        let mut updates = Vec::new();
        self.begin(key)?.run(|lease| {
            let revision_base = updates.last().map_or(0, |u: &Update| u.revision);
            let mut stream = lease.handle()?.begin(&options)?;

            for (index, chunk) in chunks.iter().enumerate() {
                if lease.is_cancelled() {
                    return Err(SpeechError::Cancelled);
                }
                let text = stream.feed(*chunk)?;
                let update = Update {
                    revision: revision_base + index as u64 + 1,
                    text,
                };
                if index >= updates.len() {
                    updates.push(update);
                }
            }
            if lease.is_cancelled() {
                return Err(SpeechError::Cancelled);
            }
            let text = stream.finish()?;
            updates.push(Update {
                revision: revision_base + chunks.len() as u64 + 1,
                text,
            });
            Ok(())
        })?;
        Ok(updates)
    }
}

fn options_json(value: &str) -> Result<CString, SpeechError> {
    if value.len() > MAX_OPTIONS_BYTES
        || !matches!(
            serde_json::from_str(value),
            Ok(serde_json::Value::Object(_))
        )
    {
        return Err(SpeechError::InvalidOptions);
    }
    CString::new(value).map_err(|_| SpeechError::InvalidOptions)
}

struct Operation<'a> {
    shared: &'a Shared,
}
impl Operation<'_> {
    fn run<T>(
        &self,
        mut call: impl FnMut(&InFlightLease<Model>) -> Result<T, SpeechError>,
    ) -> Result<T, SpeechError> {
        loop {
            let lease = {
                let state = self.shared.state.lock();
                let owner = &state.loaded.as_ref().ok_or(SpeechError::Cancelled)?.handle;
                owner.lease(owner.generation())?
            };
            let result = call(&lease);
            let cancelled = lease.is_cancelled();
            // A concurrent unload may already be joining us under the state lock.
            drop(lease);
            if cancelled {
                return Err(SpeechError::Cancelled);
            }
            if !matches!(&result, Err(e) if retryable(e)) {
                return result;
            }
            let (old, key, seq) = {
                let mut state = self.shared.state.lock();
                let model = state.loaded.as_ref().ok_or(SpeechError::Cancelled)?;
                if !model.gpu || model.key.acceleration != AccelerationPolicy::Auto {
                    return result;
                }
                let key = model.key.clone();
                let old = state.take_loaded();
                (old, key, state.seq)
            };
            if let Some(model) = old {
                model.handle.cancel_join_unload();
            }
            let loaded = load_handle(&key, true)?;
            self.shared.install_or_drop(seq, loaded)?;
        }
    }
}

impl Drop for Operation<'_> {
    fn drop(&mut self) {
        let old = {
            let mut state = self.shared.state.lock();
            state.busy = false;
            if state.timeout == Some(Duration::ZERO) {
                state.take_loaded()
            } else {
                if state.loaded.is_some() {
                    state.idle_since = Some(Instant::now());
                }
                None
            }
        };
        if let Some(model) = old {
            model.handle.cancel_join_unload();
        }
        self.shared.changed.notify_all();
    }
}

impl Drop for SpeechEngine {
    fn drop(&mut self) {
        {
            let mut state = self.shared.state.lock();
            state.stop = true;
            state.seq = state.seq.wrapping_add(1);
        }
        self.shared.changed.notify_all();
        if let Some(worker) = self.timer.take()
            && worker.join().is_err()
        {
            let mut stderr = std::io::stderr().lock();
            if std::io::Write::write_fmt(
                &mut stderr,
                format_args!("coop-ffi-speech: idle timer thread panicked during shutdown\n"),
            )
            .is_err()
            {}
        }
        self.unload();
    }
}

#[cfg(test)]
#[path = "engine_tests.rs"]
mod tests;
