#include "engine.hpp"

namespace speech {
thread_local const CoopSpeechBackendV1* Backend::test_override = nullptr;

Backend::~Backend() noexcept {
  if (instance && api && api->unload) {
    try {
      api->unload(instance);
    } catch (...) {
    }
    instance = nullptr;
  }
}

CoopSpeechStatus Backend::load(const char* path, CoopSpeechAcceleration acceleration,
                               const char* device, bool vad) {
  api = test_override;
  if (!api)
    return acceleration == COOP_SPEECH_GPU_DEVICE ? COOP_SPEECH_GPU_INIT_FAILED : COOP_SPEECH_OK;
  if (api->version != 1 || !api->load || !api->unload ||
      (vad && (!api->score || !api->reset)) || (!vad && !api->feed) ||
      (api->capabilities.supports_streaming &&
       (!api->begin || !api->finish || !api->reset || !api->destroy)))
    return COOP_SPEECH_BACKEND_UNAVAILABLE;
  auto status = api->load(path, acceleration, device, vad, &instance);
  if (status != COOP_SPEECH_OK) {
    instance = nullptr;
    return status;
  }
  if (!instance) return COOP_SPEECH_BACKEND_UNAVAILABLE;
  return status;
}
} // namespace speech
