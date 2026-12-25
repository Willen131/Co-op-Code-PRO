#include "recorder.hpp"

#include <algorithm>
#include <cmath>
#include <stdexcept>
#include <string_view>

namespace recorder {
namespace {
void copy_label(const CoopOverlayInputEvent& event, Input& input) noexcept {
  if (!event.label_bytes || !event.label_utf8 || event.label_bytes >= input.label.size()) return;
  for (size_t i = 0; i < event.label_bytes; ++i) {
    auto c = event.label_utf8[i];
    if (c < 32 || c > 126 || c == '*') {
      input.label.fill(0);
      return;
    }
    input.label[i] = char(c >= 'a' && c <= 'z' ? c - 32 : c);
  }
  const std::string_view text(input.label.data());
  if (text.find("REDACT") != text.npos || text.find("PASSWORD") != text.npos ||
      text.find_first_not_of(" ") == text.npos)
    input.label.fill(0);
}

uint8_t clip(int n) { return uint8_t(std::clamp(n, 0, 255)); }
}  // namespace

CoopRecorderStatus OverlayQueue::push(const CoopOverlayInputEvent& e) noexcept try {
  Input input;
  input.kind = e.kind;
  input.pts = e.pts_us;
  if (e.kind <= COOP_OVERLAY_POINTER_CLICK) {
    if (!std::isfinite(e.x) || !std::isfinite(e.y)) return COOP_RECORDER_INVALID_ARGUMENT;
    input.x = int(std::clamp(e.x, -16384.f, 16384.f));
    input.y = int(std::clamp(e.y, -16384.f, 16384.f));
  } else if (e.kind == COOP_OVERLAY_KEYSTROKE) {
    if (e.held > 1 || (e.label_bytes && !e.label_utf8)) return COOP_RECORDER_INVALID_ARGUMENT;
    input.held = e.held != 0;
    copy_label(e, input);
  } else if (e.kind != COOP_OVERLAY_CLEAR) {
    return COOP_RECORDER_INVALID_ARGUMENT;
  }

  std::lock_guard lock(mutex);
  if (count == events.size()) return COOP_RECORDER_BUSY;
  auto at = [&](size_t i) -> Input& { return events[(head + i) % events.size()]; };
  size_t pos = count++;
  while (pos && at(pos - 1).pts > input.pts) {
    at(pos) = at(pos - 1);
    --pos;
  }
  at(pos) = input;
  return COOP_RECORDER_OK;
} catch (...) {
  return COOP_RECORDER_INTERNAL;
}

Overlay OverlayQueue::snapshot(uint64_t pts) {
  std::lock_guard lock(mutex);
  while (count && events[head].pts <= pts) {
    const auto& event = events[head];
    if (event.kind == COOP_OVERLAY_CLEAR) {
      state = {};
    } else if (event.kind == COOP_OVERLAY_KEYSTROKE) {
      state.key = event;
    } else {
      state.cursor = event;
      if (event.kind != COOP_OVERLAY_POINTER_MOVE)
        state.down = event.kind == COOP_OVERLAY_POINTER_DOWN;
      if (event.kind == COOP_OVERLAY_POINTER_CLICK) state.click = event;
    }
    head = (head + 1) % events.size();
    --count;
  }
  return state;
}

namespace {
using Glyph = std::array<uint8_t, 5>;
Glyph glyph(char c) {
  static constexpr Glyph letters[] = {
    {126,9,9,9,126},{127,73,73,73,54},{62,65,65,65,34},{127,65,65,34,28},
    {127,73,73,73,65},{127,9,9,9,1},{62,65,73,73,122},{127,8,8,8,127},
    {0,65,127,65,0},{32,64,65,63,1},{127,8,20,34,65},{127,64,64,64,64},
    {127,2,12,2,127},{127,4,8,16,127},{62,65,65,65,62},{127,9,9,9,6},
    {62,65,81,33,94},{127,9,25,41,70},{38,73,73,73,50},{1,1,127,1,1},
    {63,64,64,64,63},{31,32,64,32,31},{63,64,56,64,63},{99,20,8,20,99},
    {7,8,112,8,7},{97,81,73,69,67}
  };
  static constexpr Glyph digits[] = {
    {62,81,73,69,62},{0,66,127,64,0},{66,97,81,73,70},{33,65,69,75,49},
    {24,20,18,127,16},{39,69,69,69,57},{60,74,73,73,48},{1,113,9,5,3},
    {54,73,73,73,54},{6,73,73,41,30}
  };
  if (c >= 'A' && c <= 'Z') return letters[c - 'A'];
  if (c >= '0' && c <= '9') return digits[c - '0'];
  if (c == '+') return {8,8,62,8,8};
  if (c == '-') return {8,8,8,8,8};
  if (c == ' ') return {};
  return {2,1,81,9,6};
}
}  // namespace

void composite(const CoopRecorderConfig& config, Frame& frame) {
  size_t expected_bytes = 0;
  if (!checked_rgba_bytes(config.width, config.height, expected_bytes) ||
      frame.rgba.size() < expected_bytes)
    return;
  const int w = int(config.width), h = int(config.height);
  auto blend = [&](int x, int y, unsigned rgb, unsigned alpha) {
    if (x < 0 || x >= w || y < 0 || y >= h) return;
    auto p = &frame.rgba[4u * (size_t(y) * size_t(w) + size_t(x))];
    for (int i = 0; i < 3; ++i) {
      auto color = (rgb >> (16 - 8 * i)) & 255;
      p[i] = uint8_t((p[i] * (255 - alpha) + color * alpha + 127) / 255);
    }
    p[3] = uint8_t(alpha + p[3] * (255 - alpha) / 255);
  };
  auto& [cursor, click, key, down] = frame.overlay;
  if (click.kind == COOP_OVERLAY_POINTER_CLICK &&
      frame.pts >= click.pts && frame.pts - click.pts < 400000) {
    int age = int(frame.pts - click.pts);
    int r = 6 + age / 14000;
    for (int y = -r; y <= r; ++y)
      for (int x = -r; x <= r; ++x) {
        int d = x*x + y*y;
        if (d <= r*r && d >= (r-2)*(r-2))
          blend(click.x+x, click.y+y, 0x50bdff, 220 - age / 2000);
      }
  }
  if (cursor.kind != COOP_OVERLAY_CLEAR) {
    for (int y = 0; y < 17; ++y) {
      int width = y <= 11 ? y : 16-y;
      for (int x = 0; x <= width; ++x) {
        bool edge = !x || x == width || (y == 11 && x > 5);
        blend(cursor.x+x, cursor.y+y, edge ? 0x101012 : down ? 0x4ccaff : 0xffffff, 245);
      }
    }
  }
  if (!key.label[0] ||
      (!key.held && (frame.pts < key.pts || frame.pts - key.pts >= 1200000)))
    return;
  std::string_view label(key.label.data());
  const int scale = w >= 640 ? 3 : 1;
  int width = (int(label.size()) * 6 + 6) * scale;
  int left = std::max(0, (w - width) / 2);
  int top = std::max(0, h - 18 * scale);
  for (int y = 0; y < 13 * scale; ++y)
    for (int x = 0; x < width; ++x)
      blend(left+x, top+y, 0x151820, key.held ? 225 : 185);
  left += 3 * scale;
  for (char c : label) {
    const auto bits = glyph(c);
    for (int x = 0; x < 5 * scale; ++x)
      for (int y = 0; y < 7 * scale; ++y)
        if (bits[x/scale] & (1 << (y/scale)))
          blend(left+x, top+3*scale+y, 0xffffff, 255);
    left += 6 * scale;
  }
}

Bytes to_nv12(const CoopRecorderConfig& c, const Bytes& rgba) {
  size_t rgba_bytes = 0, nv12_bytes = 0;
  if (!checked_rgba_bytes(c.width, c.height, rgba_bytes) ||
      !checked_nv12_bytes(c.width, c.height, nv12_bytes) || rgba.size() < rgba_bytes)
    throw std::invalid_argument("Invalid RGBA input for NV12 conversion");
  const size_t w = size_t(c.width);
  const size_t pixels = w * size_t(c.height);
  Bytes out(nv12_bytes);
  for (size_t y = 0; y < c.height; y += 2) {
    for (size_t x = 0; x < c.width; x += 2) {
      int r = 0, g = 0, b = 0;
      for (size_t offset : {size_t(0), size_t(1), w, w + 1}) {
        const size_t i = y * w + x + offset;
        const auto* p = &rgba[i * 4u];
        out[i] = clip(16 + ((66*p[0] + 129*p[1] + 25*p[2] + 128) >> 8));
        r += p[0]; g += p[1]; b += p[2];
      }
      const size_t uv = pixels + (y / 2u) * w + x;
      out[uv] = clip(128 + ((-38*r -74*g +112*b +512) >> 10));
      out[uv+1] = clip(128 + ((112*r -94*g -18*b +512) >> 10));
    }
  }
  return out;
}

void from_nv12(const CoopRecorderConfig& c, const uint8_t* src, size_t stride, Bytes& out) {
  size_t rgba_bytes = 0;
  if (!src || !checked_rgba_bytes(c.width, c.height, rgba_bytes) ||
      stride < size_t(c.width) || out.size() < rgba_bytes)
    throw std::invalid_argument("Invalid NV12 input for RGBA conversion");
  const size_t total_rows = size_t(c.height) + size_t(c.height) / 2u;
  if (stride > std::numeric_limits<size_t>::max() / total_rows)
    throw std::overflow_error("NV12 stride overflow");
  const size_t w = size_t(c.width);
  for (size_t y = 0; y < c.height; ++y) {
    for (size_t x = 0; x < c.width; ++x) {
      const auto* uv = src + stride * (size_t(c.height) + y / 2u) + (x & ~size_t(1));
      int luma = 298 * (src[y * stride + x] - 16) + 128;
      int u = uv[0] - 128, v = uv[1] - 128;
      auto* p = &out[4u * (y * w + x)];
      p[0] = clip((luma + 409*v) >> 8);
      p[1] = clip((luma - 100*u - 208*v) >> 8);
      p[2] = clip((luma + 516*u) >> 8);
      p[3] = 255;
    }
  }
}
}  // namespace recorder
