#pragma once
#include <ggml-cpu.h>

namespace speech {
// Whisper submits CPU graphs synchronously on the calling thread. Nested and
// concurrent decodes must never share the same set of workers or abort state.
class DecodeWorkers {
 public:
  DecodeWorkers(int threads, ggml_abort_callback abort, void* context) noexcept;
  ~DecodeWorkers() noexcept;
  DecodeWorkers(const DecodeWorkers&) = delete;
  DecodeWorkers& operator=(const DecodeWorkers&) = delete;
  static ggml_status compute(ggml_cgraph* graph, ggml_cplan* plan);

 private:
  DecodeWorkers* previous_;
  int threads_;
  ggml_abort_callback abort_;
  void* context_;
  ggml_threadpool_t pool_{};
};
} // namespace speech
