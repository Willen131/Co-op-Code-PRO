#include "engine.hpp"
#include "weights.hpp"
#include <algorithm>
#include <bit>
#include <cstring>
#include <limits>
#include <string_view>
#include <unordered_set>
#include <vector>
#ifdef _WIN32
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>
#else
#include <fcntl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>
#endif

namespace speech {
namespace {
Mapping map_file(const std::filesystem::path& path) {
#ifdef _WIN32
  auto file = CreateFileW(path.c_str(), GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_DELETE,
                          nullptr, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, nullptr);
  if (file == INVALID_HANDLE_VALUE) return {};
  LARGE_INTEGER size{};
  auto mapping = GetFileSizeEx(file, &size) && size.QuadPart > 0 &&
          static_cast<uint64_t>(size.QuadPart) <= static_cast<uint64_t>(std::numeric_limits<size_t>::max())
      ? CreateFileMappingW(file, nullptr, PAGE_READONLY, 0, 0, nullptr) : nullptr;
  CloseHandle(file);
  if (!mapping) return {};
  auto data = static_cast<const std::byte*>(MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0));
  CloseHandle(mapping);
  if (!data) return {};
  return {{data, [](const void* p){ UnmapViewOfFile(p); }}, static_cast<size_t>(size.QuadPart)};
#else
  int fd = open(path.c_str(), O_RDONLY | O_CLOEXEC);
  if (fd < 0) return {};
  struct stat st{};
  if (fstat(fd, &st) != 0 || st.st_size <= 0 ||
      static_cast<uint64_t>(st.st_size) > static_cast<uint64_t>(std::numeric_limits<size_t>::max())) {
    close(fd);
    return {};
  }
  size_t size = static_cast<size_t>(st.st_size);
  auto data = mmap(nullptr, size, PROT_READ, MAP_PRIVATE, fd, 0);
  close(fd);
  if (data == MAP_FAILED) return {};
  return {{static_cast<std::byte*>(data), [size](const void* p){
    munmap(const_cast<void*>(p), size);
  }}, size};
#endif
}

struct GgufReader : Reader {
  void skip(uint32_t type, uint64_t count = 1, bool array = false) {
    constexpr uint64_t widths[] = {1,1,2,2,4,4,4,1,0,0,8,8,8};
    if (type >= std::size(widths)) throw Invalid{};
    if (type == 9) {
      if (array) throw Invalid{};
      auto element = read<uint32_t>();
      skip(element, read<uint64_t>(), true);
    } else if (type == 8) {
      if (count > (size - at) / 8) throw Invalid{};
      while (count-- > 0) str();
    } else {
      if (count > (size - at) / widths[type]) throw Invalid{};
      take(count * widths[type]);
    }
  }
};

uint64_t product(uint64_t x, uint64_t y) {
  if (!y || x > std::numeric_limits<uint64_t>::max() / y) throw Invalid{};
  return x * y;
}

struct Layout { uint32_t block, bytes; };
Layout layout(uint32_t type) {
  switch (type) {
    case 0: return {1,4};
    case 1: case 25: case 30: return {1,2};
    case 2: return {32,18};
    case 3: return {32,20};
    case 6: return {32,22};
    case 7: return {32,24};
    case 8: return {32,34};
    case 9: return {32,36};
    case 10: return {256,84};
    case 11: return {256,110};
    case 12: return {256,144};
    case 13: return {256,176};
    case 14: return {256,210};
    case 15: return {256,292};
    case 24: return {1,1};
    case 26: return {1,4};
    case 27: case 28: return {1,8};
    default: throw Invalid{};
  }
}

void verify(GgufReader r, Gguf* model) {
  if (r.read<uint32_t>() != 0x46554747) throw Invalid{};
  auto version = r.read<uint32_t>();
  if (version != 2 && version != 3) throw Invalid{};
  auto tensors = r.read<uint64_t>();
  auto keys = r.read<uint64_t>();
  if (!tensors || tensors > 65536 || keys > 65536) throw Invalid{};
  uint32_t alignment = 32;
  while (keys-- > 0) {
    auto name = r.str();
    auto type = r.read<uint32_t>();
    if (name == "general.alignment") {
      if (type != 4) throw Invalid{};
      alignment = r.read<uint32_t>();
      if (!std::has_single_bit(alignment) || alignment < 8) throw Invalid{};
    } else if (model && name == "general.architecture") {
      if (type != 8 || r.str() != "whisper") throw Invalid{};
      model->whisper = true;
    } else if (model && name == "tokenizer.ggml.tokens") {
      if (type != 9 || r.read<uint32_t>() != 8) throw Invalid{};
      auto n = r.read<uint64_t>();
      if (n < 51864 || n > 51866) throw Invalid{};
      if (!model->tokens.empty()) throw Invalid{};
      while (n--) model->tokens.push_back(r.str());
    } else {
      r.skip(type);
    }
  }
  std::unordered_set<std::string_view> names;
  std::vector<std::pair<uint64_t,uint64_t>> extents;
  while (tensors-- > 0) {
    auto name = r.str();
    if (name.empty() || name.size() > 64 || !names.insert(name).second) throw Invalid{};
    auto rank = r.read<uint32_t>();
    if (rank == 0 || rank > 4) throw Invalid{};
    auto width = r.read<uint64_t>();
    uint64_t rows = 1;
    std::array<uint64_t, 4> dims{width,1,1,1};
    for (uint32_t i = 1; i < rank; ++i) rows = product(rows, dims[i] = r.read<uint64_t>());
    auto type = r.read<uint32_t>();
    auto [block, bytes] = layout(type);
    auto offset = r.read<uint64_t>();
    if (offset % alignment || !width || width % block) throw Invalid{};
    extents.emplace_back(offset, product(product(rows, width / block), bytes));
    if (model) model->tensors.push_back({name, dims, rank, type, offset, extents.back().second});
  }
  r.take((alignment - r.at % alignment) % alignment);
  if (model) model->data = r.data + r.at;
  std::sort(extents.begin(), extents.end());
  uint64_t end = 0;
  for (auto [offset, length] : extents) {
    if (offset < end || offset > r.size - r.at || length > r.size - r.at - offset)
      throw Invalid{};
    end = offset + length;
  }
}
} // namespace

Gguf read_gguf(Reader r) {
  Gguf model{};
  verify({r}, &model);
  return model;
}

Mapping open_weights(const std::filesystem::path& path, bool vad) {
  auto mapping = map_file(path);
  if (mapping.bytes) {
    try {
      Reader r{mapping.bytes.get(), mapping.size};
      auto magic = r.read<uint32_t>();
      if (vad || magic != ggml_magic) verify({{mapping.bytes.get(), mapping.size}}, nullptr);
    } catch (const Invalid&) {
      return {};
    }
  }
  return mapping;
}
} // namespace speech
