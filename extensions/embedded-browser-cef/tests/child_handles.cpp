#include <windows.h>
#include "cef_sidecar_protocol.h"

#include <array>
#include <cstdio>
#include <span>

namespace coop::cef {
std::span<HANDLE> unique_child_handles(std::span<HANDLE> candidates) noexcept;
}

int main() noexcept try {
  using coop::cef::unique_child_handles;
  std::array<HANDLE, 3> missing{nullptr, INVALID_HANDLE_VALUE, nullptr};
  if (!unique_child_handles(missing).empty() || !unique_child_handles({}).empty()) {
    std::fputs("Empty handle lists must disable inheritance\n", stderr);
    return 1;
  }

  // Opaque identities only. Filtering must not open, duplicate or close a handle.
  int input{}, output{}, texture{};
  std::array<HANDLE, 6> shared{&input, &output, INVALID_HANDLE_VALUE, &input, &output, &texture};
  auto handles = unique_child_handles(shared);
  if (handles.size() != 3 || handles[0] != &input || handles[1] != &output ||
      handles[2] != &texture) {
    std::fputs("Standard streams and CDP aliases must be inherited once\n", stderr);
    return 1;
  }
  std::array<HANDLE, 6> repeated{nullptr, &input, &input, nullptr, &input, INVALID_HANDLE_VALUE};
  handles = unique_child_handles(repeated);
  if (handles.size() != 1 || handles.front() != &input) return 1;

  // A supplied but unusable watchdog must fail before reading CDP. Keep the
  // writer open so an accidental fallback to an unmonitored read times out.
  HANDLE reader = nullptr, writer = nullptr;
  if (!CreatePipe(&reader, &writer, nullptr, 0)) return 1;
  const auto result = coop::cef::run_pipe(reinterpret_cast<std::uintptr_t>(reader),
      reinterpret_cast<std::uintptr_t>(writer), std::uintptr_t{0});
  CloseHandle(writer);
  CloseHandle(reader);
  if (result != 3) return 1;
  return 0;
} catch (...) {
  return 1;
}
