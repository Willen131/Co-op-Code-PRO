#include "llamafile/sgemm.h"
#include <cstdlib>
#ifdef _MSC_VER
#include <intrin.h>
#else
#include <cpuid.h>
#endif

namespace {
bool supported() noexcept {
  if (std::getenv("COOP_SPEECH_FORCE_SCALAR")) return false;
  constexpr unsigned required = (1u << 12) | (1u << 27) | (1u << 28) | (1u << 29);
#ifdef _MSC_VER
  int regs[4];
  __cpuid(regs, 0);
  if (regs[0] < 7) return false;
  __cpuid(regs, 1);
  if ((regs[2] & required) != required || (_xgetbv(0) & 6) != 6) return false;
  __cpuidex(regs, 7, 0);
  return (regs[1] & (1 << 5)) != 0;
#else
  unsigned a, b, c, d;
  if (!__get_cpuid(1, &a, &b, &c, &d) || (c & required) != required) return false;
  __asm__("xgetbv" : "=a"(a), "=d"(d) : "c"(0));
  if ((a & 6) != 6) return false;
  return __get_cpuid_count(7, 0, &a, &b, &c, &d) && (b & bit_AVX2);
#endif
}

// The CPU capabilities are process-wide. Resolve them before GGML starts
// concurrent graph workers so their first matrix call never waits on a local static.
const bool simd = supported();
} // namespace

extern "C" decltype(llamafile_sgemm) coop_sgemm_avx2;

bool llamafile_sgemm(const ggml_compute_params* params, int64_t m, int64_t n, int64_t k,
                     const void* a, int64_t lda, const void* b, int64_t ldb, void* c,
                     int64_t ldc, int ta, int tb, int tc) try {
  return simd && coop_sgemm_avx2(params, m, n, k, a, lda, b, ldb, c, ldc, ta, tb, tc);
} catch (...) {
  return false;
}
