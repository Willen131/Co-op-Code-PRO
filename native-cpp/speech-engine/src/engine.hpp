#pragma once
#include "coop_speech_engine.h"
#include <atomic>
#include <filesystem>
#include <memory>
#include <span>
#include <vector>
#include <whisper.h>

namespace speech {
using Samples = std::span<const float>;
bool valid(CoopBorrowedPcmF32 pcm) noexcept;
float score(Samples pcm) noexcept;
struct Mapping {
  std::shared_ptr<const std::byte> bytes;
  size_t size{};
};
using Whisper = std::unique_ptr<whisper_context, decltype(&whisper_free)>;
Mapping open_weights(const std::filesystem::path& path, bool vad);
Whisper load_whisper(const Mapping& weights);
CoopSpeechStatus decode(whisper_context* model, Samples pcm, CoopSpeechTextSink sink, void* ctx,
                        const char* options, std::atomic_bool& cancelled);

struct Backend {
  static thread_local const CoopSpeechBackendV1* test_override;
  const CoopSpeechBackendV1* api{};
  void* instance{};
  ~Backend() noexcept;
  CoopSpeechStatus load(const char* path, CoopSpeechAcceleration acceleration, const char* device, bool vad);
};
} // namespace speech
