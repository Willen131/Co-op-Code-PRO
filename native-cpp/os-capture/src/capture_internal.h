#pragma once
#ifdef _WIN32
#ifndef NOMINMAX
#define NOMINMAX
#endif
#ifndef _WIN32_WINNT
#define _WIN32_WINNT 0x0A00
#endif
#ifndef NTDDI_VERSION
#define NTDDI_VERSION 0x0A000004
#endif
#endif
#include "coop_os_capture.h"
#include <cstdlib>
#include <cstring>
#include <string_view>

inline bool copy_bytes(CoopCapturedBuffer& buffer, std::string_view bytes) noexcept {
  if (bytes.empty()) return true;
  auto* data = static_cast<uint8_t*>(std::malloc(bytes.size()));
  if (!data) return false;
  std::memcpy(data, bytes.data(), bytes.size());
  buffer = {data, bytes.size()};
  return true;
}

#ifdef _WIN32
#include <windows.h>
CoopOsStatus capture_windows(HWND, CoopWindowMetadata&, CoopCapturedBuffer&);
CoopOsStatus inspect_windows(const CoopWindowMetadata&, CoopCapturedBuffer&, uint32_t&, uint8_t&);
#elif defined(__linux__)
CoopOsStatus capture_linux(CoopLinuxCaptureBackend, CoopWindowMetadata&, CoopCapturedBuffer&);
#endif
