#include "../src/engine.hpp"
#include <cinttypes>
#include <cstdio>
#include <cstring>
#include <new>

namespace {
struct State {
  bool gpu;
  unsigned chunks;
};

CoopSpeechStatus load(const char*, CoopSpeechAcceleration accel, const char*, uint8_t, void** out) {
  if (accel == COOP_SPEECH_GPU_DEVICE) return COOP_SPEECH_GPU_INIT_FAILED;
  *out = new (std::nothrow) State{accel == COOP_SPEECH_AUTO, 0};
  return *out ? COOP_SPEECH_OK : COOP_SPEECH_OUT_OF_MEMORY;
}

void release(void* p) { delete static_cast<State*>(p); }

CoopSpeechStatus feed(void*, void* session, CoopBorrowedPcmF32 pcm, const char* options,
                      CoopSpeechTextSink sink, void* context) {
  char expected[80];
  std::snprintf(expected, sizeof(expected), "{\"address\":%" PRIuPTR "}",
                reinterpret_cast<uintptr_t>(pcm.samples));
  if (std::strcmp(options, expected) != 0) return COOP_SPEECH_INVALID_PCM;
  if (session) {
    auto& state = *static_cast<State*>(session);
    ++state.chunks;
    if (state.chunks == 2 && state.gpu) return COOP_SPEECH_GPU_INIT_FAILED;
    sink(context, "", state.gpu ? "GPU" : "CPU");
  } else {
    sink(context, "borrowed", "");
  }
  return COOP_SPEECH_OK;
}

CoopSpeechStatus begin(void* model, const char*, void** out) {
  *out = new (std::nothrow) State(*static_cast<State*>(model));
  return *out ? COOP_SPEECH_OK : COOP_SPEECH_OUT_OF_MEMORY;
}

CoopSpeechStatus finish(void* stream, CoopSpeechTextSink sink, void* context) {
  sink(context, static_cast<State*>(stream)->chunks == 3 ? "complete" : "missing", "");
  return COOP_SPEECH_OK;
}

CoopSpeechStatus reset(void* stream) {
  static_cast<State*>(stream)->chunks = 0;
  return COOP_SPEECH_OK;
}
} // namespace

extern "C" bool coop_speech_test_adapter(bool enabled) noexcept try {
  static const CoopSpeechBackendV1 backend{1, load, release, feed, begin, finish, release,
                                           reset, nullptr, {1, 0, 0, 0}};
  speech::Backend::test_override = enabled ? &backend : nullptr;
  return true;
} catch (...) {
  return false;
}
