#pragma once

#include <algorithm>
#include <cstdint>

namespace coop::cef {

// Round outward in DIP so either Chromium pixel rounding covers the requested crop.
inline int view_dip(int pixels, std::uint32_t scale) {
  const auto dip = (std::int64_t{pixels} * 1000 + scale - 1) / scale;
  return static_cast<int>(std::clamp<std::int64_t>(dip, 1, INT32_MAX));
}

inline bool paint_covers(int pixels, int actual, std::uint32_t scale) {
  if (pixels == actual) return true;
  const auto scaled = std::int64_t{view_dip(pixels, scale)} * scale;
  return actual >= pixels && (actual == scaled / 1000 || actual == (scaled + 999) / 1000);
}

}  // namespace coop::cef
