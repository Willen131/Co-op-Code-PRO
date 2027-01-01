#include "engine.hpp"
#include <algorithm>
#include <cmath>
#include <limits>

static_assert(sizeof(float) == 4 && std::numeric_limits<float>::is_iec559);

namespace speech {
bool valid(CoopBorrowedPcmF32 pcm) noexcept {
  if (!pcm.samples || reinterpret_cast<uintptr_t>(pcm.samples) % alignof(float) != 0 ||
      pcm.sample_rate_hz != 16000 || pcm.sample_count == 0 || pcm.sample_count > 4800000)
    return false;
  for (float x : Samples(pcm.samples, pcm.sample_count))
    if (!(x >= -1 && x <= 1)) return false;
  return true;
}

// Frame-local fallback. DC removal and first-difference power suppress
// constant offsets and high-frequency hiss without storing sample history.
float score(Samples pcm) noexcept {
  double sum = 0, power = 0, high = 0;
  double previous = pcm.front();
  for (double x : pcm) {
    sum += x;
    power += x * x;
    high += (x - previous) * (x - previous);
    previous = x;
  }
  const double energy = std::max(0., power - sum * sum / pcm.size());
  const double rms = std::sqrt(energy / pcm.size());
  const double band = std::clamp(1. - high / (2.5 * energy + 1e-12), 0., 1.);
  return static_cast<float>(band * rms / (rms + 0.012));
}
} // namespace speech
