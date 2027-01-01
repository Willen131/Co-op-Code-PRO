#include "decode_workers.hpp"

namespace speech {
namespace {
thread_local DecodeWorkers* current{};
}

#ifdef COOP_SPEECH_TEST_HOOKS
thread_local unsigned pools_started{}, pools_joined{}, pooled_graphs{}, aborted_graphs{};
#endif

DecodeWorkers::DecodeWorkers(int threads, ggml_abort_callback abort, void* context) noexcept
    : previous_(current), threads_(threads), abort_(abort), context_(context) {
  current = this;
}

DecodeWorkers::~DecodeWorkers() noexcept {
  current = previous_;
  if (!pool_) return;
  ggml_threadpool_free(pool_);
#ifdef COOP_SPEECH_TEST_HOOKS
  ++pools_joined;
#endif
}

ggml_status DecodeWorkers::compute(ggml_cgraph* graph, ggml_cplan* plan) {
  if (!current) return ggml_graph_compute(graph, plan);
  // Whisper's scheduler checks cancellation only after the entire encoder.
  // Borrow its callback for this invocation without mutating a cached plan.
  auto local = *plan;
  if (!local.abort_callback) {
    local.abort_callback = current->abort_;
    local.abort_callback_data = current->context_;
  }
  const bool borrow = !local.threadpool && local.n_threads > 1 && local.n_threads <= current->threads_;
  if (borrow && !current->pool_) {
    auto params = ggml_threadpool_params_default(current->threads_);
    params.poll = 0;
    current->pool_ = ggml_threadpool_new(&params);
    if (!current->pool_) return GGML_STATUS_ALLOC_FAILED;
#ifdef COOP_SPEECH_TEST_HOOKS
    ++pools_started;
#endif
  }
  if (borrow) local.threadpool = current->pool_;
  const auto status = ggml_graph_compute(graph, &local);
#ifdef COOP_SPEECH_TEST_HOOKS
  if (borrow) ++pooled_graphs;
  if (status == GGML_STATUS_ABORTED) ++aborted_graphs;
#endif
  return status;
}
} // namespace speech

extern "C" ggml_status coop_speech_graph_compute(ggml_cgraph* graph, ggml_cplan* plan) noexcept try {
  return speech::DecodeWorkers::compute(graph, plan);
} catch (...) {
  return GGML_STATUS_FAILED;
}
