#ifndef COOP_MEDIA_RECORDER_H
#define COOP_MEDIA_RECORDER_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
#define COOP_MEDIA_RECORDER_NOEXCEPT noexcept
extern "C" {
#else
#define COOP_MEDIA_RECORDER_NOEXCEPT
#endif

#ifndef COOP_FFI_STATUS
#define COOP_FFI_STATUS
typedef enum CoopFfiStatus {
  COOP_FFI_OK = 0,
  COOP_FFI_ERROR_INVALID_ARGUMENT = 1,
  COOP_FFI_ERROR_INTERNAL = 2
} CoopFfiStatus;
#endif

#define COOP_MEDIA_RECORDER_ABI_VERSION 1u
CoopFfiStatus coop_recorder_abi_version(uint32_t* out_version) COOP_MEDIA_RECORDER_NOEXCEPT;

#define COOP_RECORDER_MIN_BITRATE_BPS 2500000u
#define COOP_RECORDER_MAX_BITRATE_BPS 50000000u

typedef enum CoopRecorderStatus {
  COOP_RECORDER_OK = 0,
  COOP_RECORDER_INVALID_ARGUMENT = 1,
  COOP_RECORDER_INTERNAL = 2,
  COOP_RECORDER_UNSUPPORTED = 3,
  COOP_RECORDER_INVALID_STATE = 4,
  COOP_RECORDER_BUSY = 5,
  COOP_RECORDER_ENCODE_FAILED = 6
} CoopRecorderStatus;

typedef enum CoopRecorderCodec {
  COOP_RECORDER_H264_MP4 = 0,
  COOP_RECORDER_VP9_WEBM = 1
} CoopRecorderCodec;

typedef struct CoopRecorderConfig {
  uint32_t width, height;
  uint32_t fps;  // 30 or 60
  uint32_t bitrate_bps;  // Clamped to [2500000, 50000000].
  uint32_t codec;  // CoopRecorderCodec
  uint8_t hw_accel;  // 1 prefers hardware, 0 uses software.
} CoopRecorderConfig;

typedef enum CoopOverlayInputKind {
  COOP_OVERLAY_POINTER_MOVE = 0,
  COOP_OVERLAY_POINTER_DOWN = 1,
  COOP_OVERLAY_POINTER_UP = 2,
  COOP_OVERLAY_POINTER_CLICK = 3,
  COOP_OVERLAY_KEYSTROKE = 4,
  COOP_OVERLAY_CLEAR = 5
} CoopOverlayInputKind;

typedef struct CoopOverlayInputEvent {
  uint64_t pts_us;  // Same monotonic timeline as submitted textures.
  uint32_t kind;  // CoopOverlayInputKind
  float x, y;  // Pointer position in output pixels.
  const uint8_t* label_utf8;  // Optional key label, borrowed until push returns.
  size_t label_bytes;
  uint8_t held;
} CoopOverlayInputEvent;

typedef struct CoopRecorderHandle CoopRecorderHandle;

// Validate and clamp in place without starting an encoder.
CoopRecorderStatus coop_recorder_normalize_config(
    CoopRecorderConfig* config) COOP_MEDIA_RECORDER_NOEXCEPT;

// On success the caller exclusively owns the handle. Serialize all calls on it.
// Borrow config for start only. Failure leaves *out_handle null.
CoopRecorderStatus coop_recorder_start(
    const CoopRecorderConfig* config, CoopRecorderHandle** out_handle) COOP_MEDIA_RECORDER_NOEXCEPT;

// Borrow a native texture (ID3D11Texture2D on Windows) matching config for this call.
// PTS is session-relative in microseconds. BUSY leaves the frame unconsumed.
CoopRecorderStatus coop_recorder_submit_texture(
    CoopRecorderHandle* handle, void* texture, uint64_t pts_us) COOP_MEDIA_RECORDER_NOEXCEPT;
CoopRecorderStatus coop_recorder_push_input(
    CoopRecorderHandle* handle, const CoopOverlayInputEvent* input) COOP_MEDIA_RECORDER_NOEXCEPT;

// Stop once. The finalized MP4/WebM bytes remain borrowed until destroy. Failure
// returns null and zero bytes. Destroy is required even after drain failure.
CoopRecorderStatus coop_recorder_stop_and_drain(
    CoopRecorderHandle* handle, const uint8_t** out_data,
    size_t* out_size_bytes) COOP_MEDIA_RECORDER_NOEXCEPT;
// Destroying a running handle cancels without draining. Null is a no-op.
CoopRecorderStatus coop_recorder_destroy(CoopRecorderHandle* handle) COOP_MEDIA_RECORDER_NOEXCEPT;

#ifdef __cplusplus
}
#endif
#endif
