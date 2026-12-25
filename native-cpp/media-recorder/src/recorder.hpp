#pragma once

#include "coop_media_recorder.h"

#include <array>
#include <cstdint>
#include <filesystem>
#include <limits>
#include <memory>
#include <mutex>
#include <vector>

namespace recorder {
using Bytes = std::vector<uint8_t>;

inline constexpr uint32_t kMaxDimension = 8192u;
inline constexpr size_t kMaxQueuedBytes = 512u * 1024u * 1024u;
inline constexpr uint64_t kMaxOutputBytes = 512ull * 1024u * 1024u;
inline constexpr uint64_t kDefaultFallbackMaxBytes = 64ull * 1024u * 1024u;
inline constexpr size_t kMaxFallbackSamples = 65536u;

inline bool is_valid_dimensions(uint32_t width, uint32_t height) noexcept {
  return width >= 2u && height >= 2u && width <= kMaxDimension && height <= kMaxDimension &&
         ((width | height) & 1u) == 0u;
}

inline bool checked_rgba_bytes(uint32_t width, uint32_t height, size_t& out_bytes) noexcept {
  if (!is_valid_dimensions(width, height)) return false;
  const uint64_t pixels = uint64_t(width) * uint64_t(height);
  if (pixels > std::numeric_limits<uint64_t>::max() / 4u) return false;
  const uint64_t total = pixels * 4u;
  if (total > std::numeric_limits<size_t>::max()) return false;
  out_bytes = static_cast<size_t>(total);
  return true;
}

inline bool checked_nv12_bytes(uint32_t width, uint32_t height, size_t& out_bytes) noexcept {
  if (!is_valid_dimensions(width, height)) return false;
  const uint64_t pixels = uint64_t(width) * uint64_t(height);
  const uint64_t chroma = pixels / 2u;
  if (pixels > std::numeric_limits<uint64_t>::max() - chroma) return false;
  const uint64_t total = pixels + chroma;
  if (total > std::numeric_limits<size_t>::max()) return false;
  out_bytes = static_cast<size_t>(total);
  return true;
}

struct Input {
  uint64_t pts = 0;
  uint32_t kind = COOP_OVERLAY_CLEAR;
  int x = 0, y = 0;
  bool held = false;
  std::array<char, 33> label{};
};

struct Overlay {
  Input cursor, click, key;
  bool down = false;
};

class OverlayQueue {
 public:
  CoopRecorderStatus push(const CoopOverlayInputEvent& input) noexcept;
  Overlay snapshot(uint64_t pts);
 private:
  std::mutex mutex;
  std::array<Input, 256> events{};
  size_t head = 0, count = 0;
  Overlay state;
};

struct Frame {
  uint64_t pts = 0, duration = 0;
  Bytes rgba;
  Overlay overlay;
};

struct TextureReader {
  CoopRecorderStatus read(const CoopRecorderConfig&, void*, Bytes&) noexcept;
#ifdef _WIN32
  struct Cache;
  std::shared_ptr<Cache> cache;
#endif
};
void composite(const CoopRecorderConfig&, Frame&);
Bytes to_nv12(const CoopRecorderConfig&, const Bytes&);
void from_nv12(const CoopRecorderConfig&, const uint8_t*, size_t stride, Bytes&);

struct Encoder {
  virtual ~Encoder() = default;
  virtual void write(const Frame&, const Bytes& nv12) = 0;
  virtual void finish() = 0;
};

using Path = std::filesystem::path;
std::unique_ptr<Encoder> make_platform_encoder(const CoopRecorderConfig&, const Path&);
std::unique_ptr<Encoder> make_fallback(
    const CoopRecorderConfig&, const Path&, uint64_t max_bytes = kDefaultFallbackMaxBytes);
#ifdef COOP_HAS_LIBAV
std::unique_ptr<Encoder> make_av_encoder(const CoopRecorderConfig&, const Path&, bool vaapi, bool v4l2);
#endif

class Output {
 public:
  Output();
  ~Output();
  Output(const Output&) = delete;
  Output& operator=(const Output&) = delete;
  Path pending() const { return directory / "pending.mp4"; }
  Bytes publish();
 private:
  Path directory;
};
}  // namespace recorder
