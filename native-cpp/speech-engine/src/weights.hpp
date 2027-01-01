#pragma once
#include <array>
#include <bit>
#include <cstdint>
#include <cstring>
#include <string_view>
#include <vector>

namespace speech {
constexpr uint32_t ggml_magic = 0x67676d6c;
struct Invalid {};
constexpr uint32_t whisper_layers(uint32_t width) {
  switch (width) {
    case 384: return 4;
    case 512: return 6;
    case 768: return 12;
    case 1024: return 24;
    case 1280: return 32;
    default: throw Invalid{};
  }
}
struct Reader {
  const std::byte* data;
  uint64_t size, at{};
  const std::byte* take(uint64_t n) {
    if (n > size - at) throw Invalid{};
    auto p = data + at;
    at += n;
    return p;
  }
  template<typename T> T read() {
    static_assert(std::endian::native == std::endian::little);
    T value;
    std::memcpy(&value, take(sizeof(T)), sizeof(T));
    return value;
  }
  std::string_view str() {
    auto len = read<uint64_t>();
    return {reinterpret_cast<const char*>(take(len)), static_cast<size_t>(len)};
  }
};

struct Tensor {
  std::string_view name;
  std::array<uint64_t, 4> dims;
  uint32_t rank, type;
  uint64_t offset, length;
};

struct Gguf {
  bool whisper{};
  std::vector<std::string_view> tokens;
  std::vector<Tensor> tensors;
  const std::byte* data{};
};
Gguf read_gguf(Reader r);
std::vector<std::byte> convert_whisper(const Gguf& model);
} // namespace speech
