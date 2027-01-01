#include "engine.hpp"
#include <mutex>
#include <string>
#include <unordered_map>

struct Context {
  uint64_t generation{};
  std::mutex calls;
  speech::Mapping weights;
  size_t loaded_bytes{};
  speech::Backend backend;
  speech::Whisper whisper{nullptr, whisper_free};
};
struct CoopSpeechModelHandle : Context {
  std::atomic_bool cancelled{false};
  uint64_t cancel_epoch{};
  bool prepared{};

  // Under calls, retire the cancelled epoch before reusing Whisper's abort flag.
  // Streams opened before cancellation must stay cancelled across later starts.
  void reset_cancellation() noexcept {
    if (cancelled.exchange(false)) ++cancel_epoch;
  }
  void start_operation() noexcept {
    if (!prepared) reset_cancellation();
    prepared = false;
  }
};
struct CoopSileroVadHandle : Context {};
struct CoopSpeechStreamHandle {
  uint64_t generation{};
  uint64_t cancel_epoch{};
  std::shared_ptr<CoopSpeechModelHandle> model;
  std::string options;
  std::vector<float> samples;
  void* session{};

  bool cancelled() const noexcept {
    return cancel_epoch != model->cancel_epoch || model->cancelled.load();
  }

  ~CoopSpeechStreamHandle() noexcept {
    if (session && model) {
      try {
        std::lock_guard lock(model->calls);
        if (model->backend.api && model->backend.api->destroy) {
          model->backend.api->destroy(session);
        }
      } catch (...) {
      }
      session = nullptr;
    }
  }
};

namespace {
thread_local CoopSpeechStatus last_status = COOP_SPEECH_OK;
template<typename Op> CoopSpeechStatus boundary(Op op) noexcept {
  try {
    last_status = op();
  } catch (const std::bad_alloc&) {
    last_status = COOP_SPEECH_OUT_OF_MEMORY;
  } catch (...) {
    last_status = COOP_SPEECH_INTERNAL_EXCEPTION;
  }
  return last_status;
}

std::mutex registry;
template<class T> std::unordered_map<T*, std::shared_ptr<T>> handles;
template<class T> void publish(const std::shared_ptr<T>& item, T** out) {
  std::lock_guard lock(registry);
  handles<T>.emplace(item.get(), item);
  *out = item.get();
}

template<class T> std::shared_ptr<T> acquire(T* ptr, uint64_t generation) {
  if (!ptr || !generation) return {};
  std::lock_guard lock(registry);
  auto it = handles<T>.find(ptr);
  if (it == handles<T>.end() || it->second->generation != generation) return {};
  return it->second;
}

template<class T> CoopSpeechStatus release(T* ptr, uint64_t generation) noexcept {
  if (!ptr || !generation) return last_status = COOP_SPEECH_INVALID_ARG;
  return boundary([&] {
    std::shared_ptr<T> owner;
    std::lock_guard lock(registry);
    auto it = handles<T>.find(ptr);
    if (it == handles<T>.end() || it->second->generation != generation)
      return COOP_SPEECH_INVALID_ARG;
    owner = std::move(it->second);
    handles<T>.erase(it);
    return COOP_SPEECH_OK;
  });
}

template<class T>
CoopSpeechStatus load(const char* path, uint64_t generation, T** out,
                      CoopSpeechAcceleration accel, const char* device, CoopSpeechCapabilities* caps) {
  if (!out) return COOP_SPEECH_INVALID_ARG;
  *out = nullptr;
  if (!path || !*path || !generation || (accel == COOP_SPEECH_GPU_DEVICE && (!device || !*device)) ||
      (accel != COOP_SPEECH_GPU_DEVICE && accel != COOP_SPEECH_CPU && accel != COOP_SPEECH_AUTO))
    return COOP_SPEECH_INVALID_ARG;
  std::string_view name(path);
  std::filesystem::path file(std::u8string(name.begin(), name.end()));
  std::error_code ec;
  if (!std::filesystem::is_regular_file(file, ec)) return COOP_SPEECH_MODEL_NOT_FOUND;
  if (!speech::Backend::test_override && accel == COOP_SPEECH_GPU_DEVICE)
    return COOP_SPEECH_GPU_INIT_FAILED;
  auto item = std::make_shared<T>();
  item->generation = generation;
  item->weights = speech::open_weights(file, !caps);
  if (!item->weights.bytes) return COOP_SPEECH_INVALID_ARG;
  item->loaded_bytes = item->weights.size;
  auto status = item->backend.load(path, accel, device, caps == nullptr);
  if (status != COOP_SPEECH_OK) return status;
  if (!caps && !item->backend.api) {
    item->weights = {};
    item->loaded_bytes = 0;
  }
  if (caps && !item->backend.api) {
    item->whisper = speech::load_whisper(item->weights);
    if (!item->whisper) return COOP_SPEECH_INVALID_ARG;
    // Whisper copies weights into GGML buffers; unmap the source file immediately.
    item->weights = {};
    *caps = {1,1,0,0};
  } else if (caps) {
    *caps = item->backend.api->capabilities;
  }
  publish(item, out);
  return COOP_SPEECH_OK;
}

} // namespace

extern "C" {
CoopFfiStatus coop_speech_abi_version(uint32_t* version) noexcept try {
  last_status = version ? COOP_SPEECH_OK : COOP_SPEECH_INVALID_ARG;
  if (!version) return COOP_FFI_ERROR_INVALID_ARGUMENT;
  *version = COOP_SPEECH_ENGINE_ABI_VERSION;
  return COOP_FFI_OK;
} catch (...) {
  last_status = COOP_SPEECH_INTERNAL_EXCEPTION;
  return COOP_FFI_ERROR_INTERNAL;
}

CoopSpeechStatus coop_speech_model_load(const char* path, CoopSpeechAcceleration accel,
    const char* device, uint64_t gen, CoopSpeechModelHandle** out, CoopSpeechCapabilities* caps) noexcept {
  return boundary([&] {
    if (out) *out = nullptr;
    if (!caps) return COOP_SPEECH_INVALID_ARG;
    *caps = {};
    return load(path, gen, out, accel, device, caps);
  });
}

CoopSpeechStatus coop_speech_model_unload(CoopSpeechModelHandle* ptr, uint64_t gen) noexcept {
  return release(ptr, gen);
}

CoopSpeechStatus coop_speech_model_prepare_call(CoopSpeechModelHandle* ptr, uint64_t gen) noexcept {
  return boundary([&] {
    auto model = acquire(ptr, gen);
    if (!model) return COOP_SPEECH_INVALID_ARG;
    std::lock_guard lock(model->calls);
    model->reset_cancellation();
    model->prepared = true;
    return COOP_SPEECH_OK;
  });
}

CoopSpeechStatus coop_speech_model_cancel(CoopSpeechModelHandle* ptr, uint64_t gen) noexcept {
  return boundary([&] {
    auto model = acquire(ptr, gen);
    if (!model) return COOP_SPEECH_INVALID_ARG;
    model->cancelled = true;
    return COOP_SPEECH_OK;
  });
}

CoopSpeechStatus coop_speech_transcribe_borrowed(CoopSpeechModelHandle* ptr, uint64_t gen,
    CoopBorrowedPcmF32 pcm, const char* options, CoopSpeechTextSink sink, void* ctx) noexcept {
  return boundary([&] {
    auto model = acquire(ptr, gen);
    if (!model || !options || !*options || !sink) return COOP_SPEECH_INVALID_ARG;
    std::lock_guard lock(model->calls);
    model->start_operation();
    if (!speech::valid(pcm)) return COOP_SPEECH_INVALID_PCM;
    if (model->cancelled.load()) return COOP_SPEECH_CANCELLED;
    auto& b = model->backend;
    if (b.api) return b.api->feed ? b.api->feed(b.instance, nullptr, pcm, options, sink, ctx)
                                  : COOP_SPEECH_BACKEND_UNAVAILABLE;
    if (!model->whisper) return COOP_SPEECH_BACKEND_UNAVAILABLE;
    return speech::decode(model->whisper.get(), {pcm.samples, pcm.sample_count}, sink, ctx,
                          options, model->cancelled);
  });
}

CoopSpeechStatus coop_speech_stream_begin(CoopSpeechModelHandle* ptr, uint64_t gen,
    const char* options, CoopSpeechStreamHandle** out) noexcept {
  return boundary([&] {
    if (!out) return COOP_SPEECH_INVALID_ARG;
    *out = nullptr;
    auto model = acquire(ptr, gen);
    if (!model || !options || !*options) return COOP_SPEECH_INVALID_ARG;
    auto stream = std::make_shared<CoopSpeechStreamHandle>();
    stream->generation = gen;
    stream->model = model;
    {
      std::lock_guard lock(model->calls);
      model->start_operation();
      if (model->cancelled.load()) return COOP_SPEECH_CANCELLED;
      stream->cancel_epoch = model->cancel_epoch;
      stream->options = options;
      auto& b = model->backend;
      if (b.api) {
        if (!b.api->capabilities.supports_streaming || !b.api->begin)
          return COOP_SPEECH_BACKEND_UNAVAILABLE;
        auto status = b.api->begin(b.instance, options, &stream->session);
        if (status != COOP_SPEECH_OK) return status;
        if (!stream->session) return COOP_SPEECH_BACKEND_UNAVAILABLE;
      }
    }
    publish(stream, out);
    return COOP_SPEECH_OK;
  });
}

CoopSpeechStatus coop_speech_stream_feed_borrowed(CoopSpeechStreamHandle* ptr, uint64_t gen,
    CoopBorrowedPcmF32 pcm, CoopSpeechTextSink sink, void* ctx) noexcept {
  return boundary([&] {
    auto s = acquire(ptr, gen);
    if (!s || !sink) return COOP_SPEECH_INVALID_ARG;
    if (!speech::valid(pcm)) return COOP_SPEECH_INVALID_PCM;
    std::lock_guard lock(s->model->calls);
    if (s->cancelled()) return COOP_SPEECH_CANCELLED;
    auto& b = s->model->backend;
    if (b.api) return b.api->feed ? b.api->feed(b.instance, s->session, pcm, s->options.c_str(), sink, ctx)
                                  : COOP_SPEECH_BACKEND_UNAVAILABLE;
    if (pcm.sample_count > 4800000 - s->samples.size()) return COOP_SPEECH_INVALID_PCM;
    s->samples.insert(s->samples.end(), pcm.samples, pcm.samples + pcm.sample_count);
    sink(ctx, "", "");
    return COOP_SPEECH_OK;
  });
}

CoopSpeechStatus coop_speech_stream_finish(CoopSpeechStreamHandle* ptr, uint64_t gen,
    CoopSpeechTextSink sink, void* ctx) noexcept {
  return boundary([&] {
    auto s = acquire(ptr, gen);
    if (!s || !sink) return COOP_SPEECH_INVALID_ARG;
    std::lock_guard lock(s->model->calls);
    if (s->cancelled()) return COOP_SPEECH_CANCELLED;
    auto& b = s->model->backend;
    if (b.api) return b.api->finish ? b.api->finish(s->session, sink, ctx)
                                    : COOP_SPEECH_BACKEND_UNAVAILABLE;
    if (!s->model->whisper) return COOP_SPEECH_BACKEND_UNAVAILABLE;
    return speech::decode(s->model->whisper.get(), s->samples, sink, ctx,
                          s->options.c_str(), s->model->cancelled);
  });
}

CoopSpeechStatus coop_speech_stream_reset(CoopSpeechStreamHandle* ptr, uint64_t gen) noexcept {
  return boundary([&] {
    auto s = acquire(ptr, gen);
    if (!s) return COOP_SPEECH_INVALID_ARG;
    std::lock_guard lock(s->model->calls);
    s->samples.clear();
    auto& b = s->model->backend;
    if (b.api) return b.api->reset ? b.api->reset(s->session) : COOP_SPEECH_BACKEND_UNAVAILABLE;
    return COOP_SPEECH_OK;
  });
}

CoopSpeechStatus coop_speech_stream_destroy(CoopSpeechStreamHandle* ptr, uint64_t gen) noexcept {
  return release(ptr, gen);
}

CoopSpeechStatus coop_silero_vad_load(const char* path, uint64_t gen, CoopSileroVadHandle** out) noexcept {
  return boundary([&] { return load(path, gen, out, COOP_SPEECH_CPU, nullptr, nullptr); });
}

CoopSpeechStatus coop_silero_vad_score_borrowed(CoopSileroVadHandle* ptr, uint64_t gen,
    CoopBorrowedPcmF32 pcm, float* probability) noexcept {
  return boundary([&] {
    auto vad = acquire(ptr, gen);
    if (!vad || !probability) return COOP_SPEECH_INVALID_ARG;
    *probability = 0;
    if (pcm.sample_count != 512 || !speech::valid(pcm)) return COOP_SPEECH_INVALID_PCM;
    std::lock_guard lock(vad->calls);
    auto& b = vad->backend;
    if (b.api) {
      if (!b.api->score) return COOP_SPEECH_BACKEND_UNAVAILABLE;
      auto status = b.api->score(b.instance, pcm, probability);
      if (status != COOP_SPEECH_OK) return status;
      if (!(*probability >= 0 && *probability <= 1)) return COOP_SPEECH_INTERNAL_EXCEPTION;
    } else {
      *probability = speech::score({pcm.samples, pcm.sample_count});
    }
    return COOP_SPEECH_OK;
  });
}

CoopSpeechStatus coop_silero_vad_reset(CoopSileroVadHandle* ptr, uint64_t gen) noexcept {
  return boundary([&] {
    auto vad = acquire(ptr, gen);
    if (!vad) return COOP_SPEECH_INVALID_ARG;
    std::lock_guard lock(vad->calls);
    auto& b = vad->backend;
    if (b.api) return b.api->reset ? b.api->reset(b.instance) : COOP_SPEECH_BACKEND_UNAVAILABLE;
    return COOP_SPEECH_OK;
  });
}

CoopSpeechStatus coop_silero_vad_unload(CoopSileroVadHandle* ptr, uint64_t gen) noexcept {
  return release(ptr, gen);
}

// Test-only memory mapping telemetry probe used by coop-ffi-speech tests.
size_t coop_speech_mapped_bytes(uint64_t generation) noexcept {
  size_t bytes = 0;
  const auto status = boundary([&] {
    std::lock_guard lock(registry);
    for (const auto& [_, model] : handles<CoopSpeechModelHandle>)
      if (model->generation == generation) bytes += model->loaded_bytes;
    for (const auto& [_, vad] : handles<CoopSileroVadHandle>)
      if (vad->generation == generation) bytes += vad->loaded_bytes;
    return COOP_SPEECH_OK;
  });
  return status == COOP_SPEECH_OK ? bytes : 0;
}

const char* coop_speech_last_error_message(void) noexcept try {
  switch (last_status) {
    case COOP_SPEECH_OK: return "";
    case COOP_SPEECH_INVALID_ARG: return "invalid speech argument or handle generation";
    case COOP_SPEECH_INVALID_PCM: return "invalid 16 kHz mono PCM";
    case COOP_SPEECH_MODEL_NOT_FOUND: return "speech model file not found";
    case COOP_SPEECH_BACKEND_UNAVAILABLE: return "speech backend unavailable";
    case COOP_SPEECH_GPU_INIT_FAILED: return "GPU initialization failed";
    case COOP_SPEECH_OUT_OF_MEMORY: return "speech engine out of memory";
    case COOP_SPEECH_CANCELLED: return "speech operation cancelled";
    case COOP_SPEECH_INTERNAL_EXCEPTION: return "internal speech exception";
  }
  return "unknown speech error";
} catch (...) {
  return "internal speech exception";
}
}  // extern "C"
