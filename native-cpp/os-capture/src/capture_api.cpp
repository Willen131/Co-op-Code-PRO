#include "capture_internal.h"

#include <algorithm>
#include <cstdlib>

extern "C" CoopFfiStatus coop_os_capture_abi_version(uint32_t* out_version) noexcept {
  try {
    if (!out_version) return COOP_FFI_ERROR_INVALID_ARGUMENT;
    *out_version = COOP_OS_CAPTURE_ABI_VERSION;
    return COOP_FFI_OK;
  } catch (...) {
    return COOP_FFI_ERROR_INTERNAL;
  }
}

extern "C" CoopOsStatus coop_capture_fit_size(
    uint32_t width, uint32_t height, uint32_t* out_width, uint32_t* out_height) noexcept {
  try {
    if (!width || !height || !out_width || !out_height || out_width == out_height) {
      return COOP_OS_INVALID_ARGUMENT;
    }
    constexpr uint64_t max_width = COOP_CAPTURE_MAX_WIDTH;
    constexpr uint64_t max_height = COOP_CAPTURE_MAX_HEIGHT;
    if (width <= max_width && height <= max_height) {
      *out_width = width;
      *out_height = height;
    } else if (width * max_height >= height * max_width) {
      *out_width = COOP_CAPTURE_MAX_WIDTH;
      *out_height = static_cast<uint32_t>(
          std::max<uint64_t>(1, (height * max_width + width / 2) / width));
    } else {
      *out_height = COOP_CAPTURE_MAX_HEIGHT;
      *out_width = static_cast<uint32_t>(
          std::max<uint64_t>(1, (width * max_height + height / 2) / height));
    }
    return COOP_OS_OK;
  } catch (...) {
    return COOP_OS_INTERNAL;
  }
}

extern "C" CoopOsStatus coop_capture_foreground_window(
    CoopLinuxCaptureBackend backend, CoopWindowMetadata* out_window,
    CoopCapturedBuffer* out_png) noexcept {
  try {
    if (out_window) *out_window = {};
    if (out_png) *out_png = {};
    if (!out_window || !out_png || static_cast<unsigned>(backend) > COOP_LINUX_GNOME_EXTENSION) {
      return COOP_OS_INVALID_ARGUMENT;
    }
#ifdef _WIN32
    if (backend != COOP_LINUX_AUTO) return COOP_OS_UNSUPPORTED;
    return capture_windows(GetForegroundWindow(), *out_window, *out_png);
#elif defined(__linux__)
    return capture_linux(backend, *out_window, *out_png);
#else
    return COOP_OS_UNSUPPORTED;
#endif
  } catch (...) {
    return COOP_OS_INTERNAL;
  }
}

extern "C" CoopOsStatus coop_uia_extract_tree(
    const CoopWindowMetadata* window, CoopCapturedBuffer* out_json,
    uint32_t* out_nodes, uint8_t* out_truncated) noexcept {
  try {
    if (out_json) *out_json = {};
    if (out_nodes) *out_nodes = 0;
    if (out_truncated) *out_truncated = 0;
    if (!window || !window->window_id || !window->process_id ||
        !window->bounds.width || !window->bounds.height ||
        !window->image_width || window->image_width > COOP_CAPTURE_MAX_WIDTH ||
        !window->image_height || window->image_height > COOP_CAPTURE_MAX_HEIGHT ||
        !out_json || !out_nodes || !out_truncated) {
      return COOP_OS_INVALID_ARGUMENT;
    }
#ifdef _WIN32
    return inspect_windows(*window, *out_json, *out_nodes, *out_truncated);
#else
    return COOP_OS_UNSUPPORTED;
#endif
  } catch (...) {
    return COOP_OS_INTERNAL;
  }
}

extern "C" CoopOsStatus coop_capture_buffer_free(CoopCapturedBuffer* buffer) noexcept {
  try {
    if (!buffer) return COOP_OS_INVALID_ARGUMENT;
    std::free(buffer->data);
    *buffer = {};
    return COOP_OS_OK;
  } catch (...) {
    return COOP_OS_INTERNAL;
  }
}

extern "C" CoopOsStatus coop_capture_window(uintptr_t hwnd, CoopWindowMetadata* window,
                                             CoopCapturedBuffer* png) noexcept {
  try {
    if (window) *window = {};
    if (png) *png = {};
    if (!hwnd || !window || !png) return COOP_OS_INVALID_ARGUMENT;
#ifdef _WIN32
    return capture_windows(reinterpret_cast<HWND>(hwnd), *window, *png);
#else
    return COOP_OS_UNSUPPORTED;
#endif
  } catch (...) {
    return COOP_OS_INTERNAL;
  }
}
