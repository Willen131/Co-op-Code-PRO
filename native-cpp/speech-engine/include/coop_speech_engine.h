#ifndef COOP_SPEECH_ENGINE_H
#define COOP_SPEECH_ENGINE_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
#define COOP_SPEECH_ENGINE_NOEXCEPT noexcept
extern "C" {
#else
#define COOP_SPEECH_ENGINE_NOEXCEPT
#endif

#ifndef COOP_FFI_STATUS
#define COOP_FFI_STATUS
typedef enum CoopFfiStatus {
  COOP_FFI_OK = 0,
  COOP_FFI_ERROR_INVALID_ARGUMENT = 1,
  COOP_FFI_ERROR_INTERNAL = 2
} CoopFfiStatus;
#endif

#define COOP_SPEECH_ENGINE_ABI_VERSION 1u
CoopFfiStatus coop_speech_abi_version(uint32_t* out_version) COOP_SPEECH_ENGINE_NOEXCEPT;

typedef enum CoopSpeechStatus {
  COOP_SPEECH_OK = 0,
  COOP_SPEECH_INVALID_ARG = 1,
  COOP_SPEECH_INVALID_PCM = 2,
  COOP_SPEECH_MODEL_NOT_FOUND = 3,
  COOP_SPEECH_BACKEND_UNAVAILABLE = 4,
  COOP_SPEECH_GPU_INIT_FAILED = 5,
  COOP_SPEECH_OUT_OF_MEMORY = 6,
  COOP_SPEECH_CANCELLED = 7,
  COOP_SPEECH_INTERNAL_EXCEPTION = 8
} CoopSpeechStatus;

typedef enum CoopSpeechAcceleration {
  COOP_SPEECH_AUTO = 0,
  COOP_SPEECH_CPU = 1,
  COOP_SPEECH_GPU_DEVICE = 2
} CoopSpeechAcceleration;

typedef struct CoopSpeechCapabilities {
  uint8_t supports_streaming;
  uint8_t supports_long_form;
  uint8_t supports_translation;
  uint8_t supports_vocabulary;
} CoopSpeechCapabilities;

typedef struct CoopSpeechModelHandle CoopSpeechModelHandle;
typedef struct CoopSpeechStreamHandle CoopSpeechStreamHandle;
typedef struct CoopSileroVadHandle CoopSileroVadHandle;

// Aligned, immutable mono f32 at 16000 Hz, finite in [-1,1]. Transcribe, stream
// feed and VAD score borrow samples ONLY during the synchronous call. No copy
// is required. No pointer is retained after return, including on failure.
typedef struct CoopBorrowedPcmF32 {
  const float* samples;
  size_t sample_count;
  uint32_t sample_rate_hz;
} CoopBorrowedPcmF32;

// Synchronous UTF-8 result. Strings live only through the callback. Do not
// unwind or re-enter the engine. Tentative is empty for final results.
typedef void (*CoopSpeechTextSink)(void* context, const char* committed, const char* tentative);

// Test adapter contract. The built-in CPU backend runs Whisper locally
// and buffers streaming PCM until finish.
// feed: non-null stream for streaming, null for one-shot. Calls borrow PCM
// and UTF-8 inputs synchronously. No exceptions may cross this boundary.
typedef struct CoopSpeechBackendV1 {
  uint32_t version;
  CoopSpeechStatus (*load)(const char*, CoopSpeechAcceleration, const char*, uint8_t vad, void**);
  void (*unload)(void*);
  CoopSpeechStatus (*feed)(void*, void* stream, CoopBorrowedPcmF32, const char*, CoopSpeechTextSink, void*);
  CoopSpeechStatus (*begin)(void*, const char*, void**);
  CoopSpeechStatus (*finish)(void*, CoopSpeechTextSink, void*);
  void (*destroy)(void*);
  CoopSpeechStatus (*reset)(void*);
  CoopSpeechStatus (*score)(void*, CoopBorrowedPcmF32, float*);
  CoopSpeechCapabilities capabilities;
} CoopSpeechBackendV1;

// Caller supplies a fresh nonzero generation per load. Streams inherit it.
// Unload revokes the model handle. Existing streams retain their model until destroyed.
// Cancel interrupts active decoding and open streams. The next operation reuses the model.
// All string inputs are borrowed NUL-terminated UTF-8. Only GPU_DEVICE needs device_id.
CoopSpeechStatus coop_speech_model_load(
    const char* path, CoopSpeechAcceleration acceleration, const char* device_id,
    uint64_t generation, CoopSpeechModelHandle** out_model,
    CoopSpeechCapabilities* out_caps) COOP_SPEECH_ENGINE_NOEXCEPT;
CoopSpeechStatus coop_speech_model_unload(
    CoopSpeechModelHandle* model, uint64_t generation) COOP_SPEECH_ENGINE_NOEXCEPT;
CoopSpeechStatus coop_speech_model_cancel(
    CoopSpeechModelHandle* model, uint64_t generation) COOP_SPEECH_ENGINE_NOEXCEPT;
// A serialized caller may enroll its next call before releasing its admission lock.
CoopSpeechStatus coop_speech_model_prepare_call(
    CoopSpeechModelHandle* model, uint64_t generation) COOP_SPEECH_ENGINE_NOEXCEPT;
CoopSpeechStatus coop_speech_transcribe_borrowed(
    CoopSpeechModelHandle* model, uint64_t generation, CoopBorrowedPcmF32 pcm,
    const char* options_json, CoopSpeechTextSink sink, void* context) COOP_SPEECH_ENGINE_NOEXCEPT;

CoopSpeechStatus coop_speech_stream_begin(
    CoopSpeechModelHandle* model, uint64_t generation, const char* options_json,
    CoopSpeechStreamHandle** out_stream) COOP_SPEECH_ENGINE_NOEXCEPT;
CoopSpeechStatus coop_speech_stream_feed_borrowed(
    CoopSpeechStreamHandle* stream, uint64_t generation, CoopBorrowedPcmF32 pcm,
    CoopSpeechTextSink sink, void* context) COOP_SPEECH_ENGINE_NOEXCEPT;
CoopSpeechStatus coop_speech_stream_finish(
    CoopSpeechStreamHandle* stream, uint64_t generation,
    CoopSpeechTextSink sink, void* context) COOP_SPEECH_ENGINE_NOEXCEPT;
// Reset discards accumulated audio without destroying the stream.
CoopSpeechStatus coop_speech_stream_reset(
    CoopSpeechStreamHandle* stream, uint64_t generation) COOP_SPEECH_ENGINE_NOEXCEPT;
CoopSpeechStatus coop_speech_stream_destroy(
    CoopSpeechStreamHandle* stream, uint64_t generation) COOP_SPEECH_ENGINE_NOEXCEPT;

CoopSpeechStatus coop_silero_vad_load(
    const char* path, uint64_t generation, CoopSileroVadHandle** out_vad) COOP_SPEECH_ENGINE_NOEXCEPT;
// Exactly one 512-sample frame per score. Reset between recordings.
CoopSpeechStatus coop_silero_vad_score_borrowed(
    CoopSileroVadHandle* vad, uint64_t generation, CoopBorrowedPcmF32 pcm,
    float* out_probability) COOP_SPEECH_ENGINE_NOEXCEPT;
CoopSpeechStatus coop_silero_vad_reset(
    CoopSileroVadHandle* vad, uint64_t generation) COOP_SPEECH_ENGINE_NOEXCEPT;
CoopSpeechStatus coop_silero_vad_unload(
    CoopSileroVadHandle* vad, uint64_t generation) COOP_SPEECH_ENGINE_NOEXCEPT;

// Test-only memory mapping telemetry probe used by coop-ffi-speech tests.
size_t coop_speech_mapped_bytes(uint64_t generation) COOP_SPEECH_ENGINE_NOEXCEPT;

// Thread-local static UTF-8 diagnostic for the latest status on this thread.
const char* coop_speech_last_error_message(void) COOP_SPEECH_ENGINE_NOEXCEPT;

#ifdef __cplusplus
}
#endif
#endif
