#pragma once

#include <chrono>
#include <cstdint>
#include <string_view>

namespace coop::cef {

using PipeClock = std::chrono::steady_clock;

bool write_bounded(std::uintptr_t output, std::string_view bytes,
                   PipeClock::time_point deadline) noexcept;

}  // namespace coop::cef
