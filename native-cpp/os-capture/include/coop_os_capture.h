#ifndef COOP_OS_CAPTURE_H
#define COOP_OS_CAPTURE_H

#include <stddef.h>
#include <stdint.h>
#ifndef __cplusplus
#include <stdbool.h>
#endif

#ifdef __cplusplus
#define COOP_OS_CAPTURE_NOEXCEPT noexcept
extern "C" {
#else
#define COOP_OS_CAPTURE_NOEXCEPT
#endif

#ifndef COOP_FFI_STATUS
#define COOP_FFI_STATUS
typedef enum CoopFfiStatus {
  COOP_FFI_OK = 0,
  COOP_FFI_ERROR_INVALID_ARGUMENT = 1,
  COOP_FFI_ERROR_INTERNAL = 2
} CoopFfiStatus;
#endif

#define COOP_OS_CAPTURE_ABI_VERSION 1u
CoopFfiStatus coop_os_capture_abi_version(uint32_t* out_version) COOP_OS_CAPTURE_NOEXCEPT;

typedef enum CoopOsStatus {
  COOP_OS_OK = 0,
  COOP_OS_INVALID_ARGUMENT = 1,
  COOP_OS_INTERNAL = 2,
  COOP_OS_UNSUPPORTED = 3,
  COOP_OS_PERMISSION_DENIED = 4,
  COOP_OS_WINDOW_CHANGED = 5,
  COOP_OS_TIMEOUT = 6,
  COOP_OS_CANCELLED = 7
} CoopOsStatus;

#define COOP_TITLEBAR_HEIGHT_DIP 38u
#define COOP_CAPTURE_MAX_WIDTH 2560u
#define COOP_CAPTURE_MAX_HEIGHT 1600u
#define COOP_UIA_MAX_NODES 10000u
#define COOP_UIA_MAX_UTF8_BYTES 32000u

typedef struct CoopTitlebarMetrics {
  uint32_t height_dip;  // Default 38.
  uint32_t caption_buttons_width_dip;  // Total width of minimize, maximize, close.
  uint32_t bg_argb;
  uint32_t symbol_rgb;  // WCAG luminance < 0.179 ? 0xf1f1f3 : 0x18181b.
} CoopTitlebarMetrics;

// UI thread only. HWND is borrowed until detach or WM_NCDESTROY. Metrics are copied.
// WM_NCCALCSIZE preserves resize borders. Extend the top via DwmExtendFrameIntoClientArea.
// WM_NCHITTEST uses physical pixels at window DPI, resize edges first. Return HTMAXBUTTON
// over the enabled middle caption button for Win11 Snap Layouts. The host paints controls.
CoopOsStatus coop_titlebar_attach_subclass(
    void* hwnd, const CoopTitlebarMetrics* metrics) COOP_OS_CAPTURE_NOEXCEPT;
CoopOsStatus coop_titlebar_update_metrics(
    void* hwnd, const CoopTitlebarMetrics* metrics) COOP_OS_CAPTURE_NOEXCEPT;
CoopOsStatus coop_titlebar_set_zoom(void* hwnd, double zoom) COOP_OS_CAPTURE_NOEXCEPT;
CoopOsStatus coop_titlebar_detach_subclass(void* hwnd) COOP_OS_CAPTURE_NOEXCEPT;

#ifdef _WIN32
// UI thread only. An empty PNG clears the overlay.
int32_t coop_taskbar_overlay(uintptr_t hwnd, uint8_t* png, size_t size,
                             const wchar_t* description) COOP_OS_CAPTURE_NOEXCEPT;
#endif

typedef enum CoopLinuxCaptureBackend {
  COOP_LINUX_AUTO = 0,
  COOP_LINUX_X11 = 1,
  COOP_LINUX_WAYLAND_PORTAL = 2,
  COOP_LINUX_HYPRLAND = 3,
  COOP_LINUX_KDE_SCREEN_SHOT_2 = 4,
  COOP_LINUX_NIRI = 5,
  COOP_LINUX_GNOME_EXTENSION = 6
} CoopLinuxCaptureBackend;

typedef struct CoopCaptureRect {
  int32_t x, y;  // Signed desktop coordinates in physical pixels.
  uint32_t width, height;
} CoopCaptureRect;

// Client-relative DIP exclusions, copied on the owning thread.
CoopOsStatus coop_titlebar_set_controls(void* hwnd, const CoopCaptureRect* controls,
    size_t count) COOP_OS_CAPTURE_NOEXCEPT;
CoopOsStatus coop_detect_linux_backend(CoopLinuxCaptureBackend* backend) COOP_OS_CAPTURE_NOEXCEPT;
// Poll every 50 ms. Pair index: Shift, Control, Alt, Meta.
CoopOsStatus coop_modifier_pair_down(uint32_t pair, uint8_t* down) COOP_OS_CAPTURE_NOEXCEPT;

// Caller supplies zeroed output slots. Each successful nonempty buffer owns its bytes.
// No shallow copies. Free exactly once with coop_capture_buffer_free, which resets the slot.
typedef struct CoopCapturedBuffer {
  uint8_t* data;
  size_t size_bytes;
} CoopCapturedBuffer;

typedef struct CoopWindowMetadata {
  uintptr_t window_id;  // Borrowed identity, zero if unavailable.
  uint32_t process_id;
  CoopCaptureRect bounds;
  uint32_t image_width, image_height;
  CoopCapturedBuffer title_utf8;  // Also released with coop_capture_buffer_free.
} CoopWindowMetadata;

// Fit the raw image to 2560x1600 without enlarging. Round to nearest pixel, minimum 1.
CoopOsStatus coop_capture_fit_size(
    uint32_t width, uint32_t height, uint32_t* out_width, uint32_t* out_height)
    COOP_OS_CAPTURE_NOEXCEPT;

// PrintWindow on Windows (pass AUTO), selected backend on Linux. On failure no output owns memory.
CoopOsStatus coop_capture_foreground_window(
    CoopLinuxCaptureBackend backend, CoopWindowMetadata* out_window,
    CoopCapturedBuffer* out_png) COOP_OS_CAPTURE_NOEXCEPT;
CoopOsStatus coop_capture_window(uintptr_t hwnd, CoopWindowMetadata* out_window,
    CoopCapturedBuffer* out_png) COOP_OS_CAPTURE_NOEXCEPT;

// Borrow the captured window for this call. Recheck HWND/PID, omit passwords, map to
// image pixels. Return complete UTF-8 JSON within both UIA limits, no trailing NUL.
CoopOsStatus coop_uia_extract_tree(
    const CoopWindowMetadata* window, CoopCapturedBuffer* out_json,
    uint32_t* out_nodes, uint8_t* out_truncated) COOP_OS_CAPTURE_NOEXCEPT;
CoopOsStatus coop_capture_buffer_free(CoopCapturedBuffer* buffer) COOP_OS_CAPTURE_NOEXCEPT;

#ifdef _WIN32
// Private desktop resource bridge. Resolve calls emit once synchronously. All buffers
// and ctx are borrowed only for their call. UTF-16 lengths exclude NUL, absent Range
// is NULL/0, headers are CRLF-separated, and body_len counts bytes.
typedef bool (*CoopWebResourceEmit)(void* ctx, uint16_t status,
    const uint16_t* headers, size_t headers_len, const uint8_t* body, size_t body_len)
    COOP_OS_CAPTURE_NOEXCEPT;
typedef bool (*CoopWebResourceResolve)(const void* store, const uint16_t* url, size_t url_len,
    const uint16_t* range, size_t range_len, void* ctx, CoopWebResourceEmit emit)
    COOP_OS_CAPTURE_NOEXCEPT;

// WebView2 calls and callbacks run on the creating STA. The context is borrowed
// until replaced or destroyed. Copy JSON before returning. Null callbacks unsubscribe.
typedef void (*CoopWebMessageCb)(const void* ctx, const uint8_t* utf8_json, size_t len);
typedef void (*CoopProcessFailedCb)(const void* ctx, int32_t kind);
int32_t coop_webview_set_callbacks(void* host, const void* ctx, CoopWebMessageCb on_msg,
                                   CoopProcessFailedCb on_failed) COOP_OS_CAPTURE_NOEXCEPT;
int32_t coop_webview_post_message(void* host, const uint8_t* utf8_json,
                                 size_t len) COOP_OS_CAPTURE_NOEXCEPT;
int32_t coop_webview_navigate(void* host, const uint16_t* url) COOP_OS_CAPTURE_NOEXCEPT;
void coop_webview_suspend(void* host) COOP_OS_CAPTURE_NOEXCEPT;
#endif

// Private desktop host boundary. Input pointers are borrowed for one synchronous call.
typedef struct CoopAuthInput {
  uintptr_t hwnd;
  const uint16_t *rp, *rp_name, *name, *display;
  CoopCapturedBuffer client, user;
  const CoopCapturedBuffer* credentials;
  const int32_t* algorithms;
  uint32_t credential_count, algorithm_count, timeout_ms, require_uv;
} CoopAuthInput;

typedef struct CoopAuthOutput {
  CoopCapturedBuffer id, payload, signature, user;
} CoopAuthOutput;

CoopOsStatus coop_webauthn_version(uint32_t* version) COOP_OS_CAPTURE_NOEXCEPT;
CoopOsStatus coop_webauthn_request(const CoopAuthInput* input, CoopAuthOutput* output)
    COOP_OS_CAPTURE_NOEXCEPT;

#ifdef __cplusplus
}
#endif
#endif
