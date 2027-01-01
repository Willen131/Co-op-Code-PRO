use crate::{
    SpeechError,
    lifecycle::AccelerationPolicy,
    pcm::{BorrowedPcm16kMono, CoopBorrowedPcmF32},
    vad_contract::VadProbability,
};
use std::{
    ffi::{CStr, CString, c_char, c_void},
    path::Path,
    ptr,
};

type Handle = *mut c_void;
type Sink = unsafe extern "C" fn(Handle, *const c_char, *const c_char);

#[repr(C)]
#[derive(Default, Debug, Clone, Copy)]
pub struct Capabilities {
    pub streaming: u8,
    pub long_form: u8,
    pub translation: u8,
    pub vocabulary: u8,
}

unsafe extern "C" {
    fn coop_speech_abi_version(version: *mut u32) -> i32;
    fn coop_speech_model_load(
        path: *const c_char,
        accel: i32,
        device: *const c_char,
        gen_id: u64,
        out: *mut Handle,
        caps: *mut Capabilities,
    ) -> i32;
    fn coop_speech_model_unload(model: Handle, gen_id: u64) -> i32;
    fn coop_speech_model_cancel(model: Handle, gen_id: u64) -> i32;
    fn coop_speech_model_prepare_call(model: Handle, gen_id: u64) -> i32;
    fn coop_speech_transcribe_borrowed(
        model: Handle,
        gen_id: u64,
        pcm: CoopBorrowedPcmF32<'_>,
        options: *const c_char,
        sink: Sink,
        context: Handle,
    ) -> i32;
    fn coop_speech_stream_begin(
        model: Handle,
        gen_id: u64,
        options: *const c_char,
        out: *mut Handle,
    ) -> i32;
    fn coop_speech_stream_feed_borrowed(
        stream: Handle,
        gen_id: u64,
        pcm: CoopBorrowedPcmF32<'_>,
        sink: Sink,
        context: Handle,
    ) -> i32;
    fn coop_speech_stream_finish(stream: Handle, gen_id: u64, sink: Sink, context: Handle) -> i32;
    fn coop_speech_stream_destroy(stream: Handle, gen_id: u64) -> i32;
    fn coop_silero_vad_load(path: *const c_char, gen_id: u64, out: *mut Handle) -> i32;
    fn coop_silero_vad_score_borrowed(
        vad: Handle,
        gen_id: u64,
        pcm: CoopBorrowedPcmF32<'_>,
        score: *mut f32,
    ) -> i32;
    fn coop_silero_vad_reset(vad: Handle, gen_id: u64) -> i32;
    fn coop_silero_vad_unload(vad: Handle, gen_id: u64) -> i32;
}

fn status(code: i32) -> Result<(), SpeechError> {
    match code {
        0 => Ok(()),
        2 => Err(SpeechError::InvalidPcm),
        7 => Err(SpeechError::Cancelled),
        _ => Err(SpeechError::Native(code)),
    }
}

fn model_path(path: &Path) -> Result<CString, SpeechError> {
    let mut found = 0;
    // SAFETY: writable version slot.
    status(unsafe { coop_speech_abi_version(&mut found) })?;
    if found != 1 {
        return Err(SpeechError::AbiMismatch { expected: 1, found });
    }
    CString::new(path.to_str().ok_or(SpeechError::InvalidPath)?)
        .map_err(|_| SpeechError::InvalidPath)
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Text {
    pub committed: String,
    pub tentative: String,
}

const MAX_TEXT_BYTES: usize = 16 * 1024 * 1024;
const INTERNAL_ERROR: i32 = 8;

struct SinkState {
    text: Text,
    error: Option<SpeechError>,
}

fn read_callback_text(ptr: *const c_char) -> Result<String, SpeechError> {
    if ptr.is_null() {
        return Err(SpeechError::Native(INTERNAL_ERROR));
    }
    // SAFETY: pointer is non-null and NUL-terminated for the duration of the synchronous callback.
    let bytes = unsafe { CStr::from_ptr(ptr) }.to_bytes();
    if bytes.len() > MAX_TEXT_BYTES {
        return Err(SpeechError::Native(INTERNAL_ERROR));
    }
    Ok(String::from_utf8_lossy(bytes).into_owned())
}

unsafe extern "C" fn sink(ctx: Handle, committed: *const c_char, tentative: *const c_char) {
    if ctx.is_null() {
        return;
    }
    // SAFETY: only called synchronously with a unique SinkState pointer.
    let state = unsafe { &mut *ctx.cast::<SinkState>() };
    match (read_callback_text(committed), read_callback_text(tentative)) {
        (Ok(committed), Ok(tentative)) => {
            state.text.committed = committed;
            state.text.tentative = tentative;
        }
        (Err(err), _) | (_, Err(err)) => {
            state.error = Some(err);
        }
    }
}

fn receive(call: impl FnOnce(Handle) -> i32) -> Result<Text, SpeechError> {
    let mut state = SinkState {
        text: Text::default(),
        error: None,
    };
    status(call(ptr::from_mut(&mut state).cast()))?;
    if let Some(err) = state.error {
        return Err(err);
    }
    Ok(state.text)
}

fn log_drop_failure(resource: &str, code: i32) {
    if code != 0 {
        let mut stderr = std::io::stderr().lock();
        if std::io::Write::write_fmt(
            &mut stderr,
            format_args!("coop-ffi-speech: {resource} teardown failed with status {code}\n"),
        )
        .is_err()
        {}
    }
}

pub(crate) struct Model {
    raw: Handle,
    generation: u64,
    pub caps: Capabilities,
}

// SAFETY: the native registry serializes each model and its children. The
// Rust owner outlives synchronous calls and all borrowed streams.
unsafe impl Send for Model {}
unsafe impl Sync for Model {}

impl Model {
    pub(crate) fn prepare_call(&self) -> Result<(), SpeechError> {
        // SAFETY: the engine serializes admission and keeps this generation leased.
        status(unsafe { coop_speech_model_prepare_call(self.raw, self.generation) })
    }

    pub fn cancel(&self) {
        // SAFETY: the lease keeps this generation registered until the atomic cancellation completes.
        unsafe { coop_speech_model_cancel(self.raw, self.generation) };
    }

    pub fn load(
        path: &Path,
        policy: &AccelerationPolicy,
        generation: u64,
    ) -> Result<Self, SpeechError> {
        let path = model_path(path)?;
        let (accel, device) = match policy {
            AccelerationPolicy::Auto => (0, ""),
            AccelerationPolicy::GpuDevice(id) => (2, id.as_str()),
            AccelerationPolicy::Cpu => (1, ""),
        };
        let device = CString::new(device).map_err(|_| SpeechError::InvalidOptions)?;
        let mut raw = ptr::null_mut();
        let mut caps = Capabilities::default();
        // SAFETY: input C strings and both output slots live for the call.
        status(unsafe {
            coop_speech_model_load(
                path.as_ptr(),
                accel,
                device.as_ptr(),
                generation,
                &mut raw,
                &mut caps,
            )
        })?;
        if raw.is_null() {
            return Err(SpeechError::Native(INTERNAL_ERROR));
        }
        Ok(Self {
            raw,
            generation,
            caps,
        })
    }

    pub fn transcribe(
        &self,
        pcm: BorrowedPcm16kMono<'_>,
        options: &CStr,
    ) -> Result<Text, SpeechError> {
        // SAFETY: the native call borrows the slice and output only until return.
        receive(|ctx| unsafe {
            coop_speech_transcribe_borrowed(
                self.raw,
                self.generation,
                pcm.as_ffi(),
                options.as_ptr(),
                sink,
                ctx,
            )
        })
    }

    pub fn begin(&self, options: &CStr) -> Result<Stream<'_>, SpeechError> {
        let mut raw = ptr::null_mut();
        // SAFETY: the returned stream borrows this model.
        status(unsafe {
            coop_speech_stream_begin(self.raw, self.generation, options.as_ptr(), &mut raw)
        })?;
        if raw.is_null() {
            return Err(SpeechError::Native(INTERNAL_ERROR));
        }
        Ok(Stream { model: self, raw })
    }
}

impl Drop for Model {
    fn drop(&mut self) {
        if self.raw.is_null() {
            return;
        }
        let raw = std::mem::replace(&mut self.raw, ptr::null_mut());
        // SAFETY: sole owner, no live calls or streams.
        let code = unsafe { coop_speech_model_unload(raw, self.generation) };
        log_drop_failure("model", code);
    }
}

pub(crate) struct Stream<'a> {
    model: &'a Model,
    raw: Handle,
}

impl Stream<'_> {
    pub fn feed(&mut self, pcm: BorrowedPcm16kMono<'_>) -> Result<Text, SpeechError> {
        // SAFETY: the stream is live, PCM and callback context are borrowed synchronously.
        receive(|ctx| unsafe {
            coop_speech_stream_feed_borrowed(
                self.raw,
                self.model.generation,
                pcm.as_ffi(),
                sink,
                ctx,
            )
        })
    }

    pub fn finish(&mut self) -> Result<Text, SpeechError> {
        // SAFETY: exclusively borrowed live stream.
        receive(|ctx| unsafe {
            coop_speech_stream_finish(self.raw, self.model.generation, sink, ctx)
        })
    }
}

impl Drop for Stream<'_> {
    fn drop(&mut self) {
        if self.raw.is_null() {
            return;
        }
        let raw = std::mem::replace(&mut self.raw, ptr::null_mut());
        // SAFETY: model still alive, stream no longer in use.
        let code = unsafe { coop_speech_stream_destroy(raw, self.model.generation) };
        log_drop_failure("stream", code);
    }
}

pub(crate) struct Vad {
    raw: Handle,
    generation: u64,
}

// SAFETY: exclusive owner, no thread-affine state.
unsafe impl Send for Vad {}

impl Vad {
    pub fn load(path: &Path, generation: u64) -> Result<Self, SpeechError> {
        let path = model_path(path)?;
        let mut raw = ptr::null_mut();
        // SAFETY: valid path and unique output slot.
        status(unsafe { coop_silero_vad_load(path.as_ptr(), generation, &mut raw) })?;
        if raw.is_null() {
            return Err(SpeechError::Native(INTERNAL_ERROR));
        }
        Ok(Self { raw, generation })
    }

    pub fn score(&mut self, frame: BorrowedPcm16kMono<'_>) -> Result<VadProbability, SpeechError> {
        let mut score = 0.;
        // SAFETY: immutable frame and writable output live until return.
        status(unsafe {
            coop_silero_vad_score_borrowed(self.raw, self.generation, frame.as_ffi(), &mut score)
        })?;
        VadProbability::new(score)
    }

    pub fn reset(&mut self) -> Result<(), SpeechError> {
        // SAFETY: exclusive access to a live handle.
        status(unsafe { coop_silero_vad_reset(self.raw, self.generation) })
    }
}

impl Drop for Vad {
    fn drop(&mut self) {
        if self.raw.is_null() {
            return;
        }
        let raw = std::mem::replace(&mut self.raw, ptr::null_mut());
        // SAFETY: sole owner.
        let code = unsafe { coop_silero_vad_unload(raw, self.generation) };
        log_drop_failure("vad", code);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sink_rejects_null_callback_strings_without_ub() {
        let mut state = SinkState {
            text: Text::default(),
            error: None,
        };
        let valid = c"ok";
        // SAFETY: state is valid and uniquely borrowed; null pointers are guarded inside sink.
        unsafe {
            sink(ptr::null_mut(), ptr::null(), ptr::null());
            sink(ptr::from_mut(&mut state).cast(), ptr::null(), valid.as_ptr());
        }
        assert!(matches!(state.error, Some(SpeechError::Native(INTERNAL_ERROR))));
        state.error = None;
        // SAFETY: valid C strings and state pointer.
        unsafe {
            sink(ptr::from_mut(&mut state).cast(), valid.as_ptr(), c"".as_ptr());
        }
        assert!(state.error.is_none());
        assert_eq!(state.text.committed, "ok");
    }
}
