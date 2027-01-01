#pragma once
#include <cstdint>
#include <string_view>

inline bool parse_png_ihdr(std::string_view data, uint32_t& width, uint32_t& height) noexcept {
  using namespace std::string_view_literals;
  if (data.size() < 33 || !data.starts_with("\x89PNG\r\n\x1a\n\0\0\0\rIHDR"sv)) return false;
  auto be32 = [&](size_t pos) noexcept {
    uint32_t v = 0;
    for (size_t i = 0; i < 4; ++i) v = (v << 8) | static_cast<unsigned char>(data[pos + i]);
    return v;
  };
  width = be32(16);
  height = be32(20);
  if (!width || !height || uint64_t(width) * height > 67108864u) return false;
  size_t off = 8;
  while (off + 12 <= data.size()) {
    const uint32_t len = be32(off);
    if (len > data.size() - off - 12) return false;
    const auto kind = data.substr(off + 4, 4);
    off += size_t(len) + 12;
    if (kind == "IEND") return off == data.size();
  }
  return false;
}
