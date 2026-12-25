#include "coop_speech_engine.h"
#include <array>
#include <cstdio>
#include <fstream>
#include <string>
#include <vector>
#include <thread>
#include <chrono>
#ifdef _WIN32
#define PSAPI_VERSION 2
#include <windows.h>
#include <psapi.h>
#endif

#define CHECK(expr) do { if (!(expr)) { std::fprintf(stderr, "%d: %s\n", __LINE__, #expr); return 1; } } while (false)

namespace {
#ifdef _WIN32
// Sum busy blocks across every CRT heap; allocator free blocks are retained and are not leaks.
bool busy_bytes(size_t& total) {
  const DWORD count = GetProcessHeaps(0, nullptr);
  if (count == 0) return false;
  std::vector<HANDLE> heaps(count);
  if (GetProcessHeaps(count, heaps.data()) != count) return false;
  total = 0;
  for (const auto heap : heaps) {
    if (!HeapLock(heap)) return false;
    PROCESS_HEAP_ENTRY entry{};
    size_t heap_total = 0;
    while (HeapWalk(heap, &entry)) {
      if (entry.wFlags & PROCESS_HEAP_ENTRY_BUSY) heap_total += entry.cbData;
    }
    const bool complete = GetLastError() == ERROR_NO_MORE_ITEMS;
    const bool unlocked = HeapUnlock(heap) != FALSE;
    if (!complete || !unlocked) return false;
    total += heap_total;
  }
  return true;
}
#endif
void receive(void* ctx, const char* committed, const char*) noexcept {
  *static_cast<bool*>(ctx) = *committed == '\0';
}
} // namespace

int main(int argc, char** argv) {
  CoopSpeechModelHandle* model{};
  CoopSpeechCapabilities caps{};
  constexpr uint64_t generation = 7;
  if (argc == 1) {
    CHECK(coop_speech_abi_version(nullptr) == COOP_FFI_ERROR_INVALID_ARGUMENT);
    CHECK(coop_speech_model_unload(nullptr, generation) == COOP_SPEECH_INVALID_ARG);
    CHECK(coop_speech_stream_destroy(nullptr, 0) == COOP_SPEECH_INVALID_ARG);
    CHECK(coop_silero_vad_unload(nullptr, generation) == COOP_SPEECH_INVALID_ARG);
    CHECK(coop_speech_last_error_message() != nullptr);
    constexpr char path[] = "truncated-whisper.bin";
    const std::array<uint32_t, 14> header{0x67676d6c, 51864, 1500, 384, 6, 4, 448, 384, 6, 4, 80, 1, 80, 201};
    std::ofstream(path, std::ios::binary).write(reinterpret_cast<const char*>(header.data()), sizeof(header));
    CHECK(coop_speech_model_load(path, COOP_SPEECH_CPU, nullptr, generation, &model, &caps)
          == COOP_SPEECH_INVALID_ARG);
    CHECK(!model && !coop_speech_mapped_bytes(generation));
    CHECK(std::remove(path) == 0);
    return 0;
  }

#ifdef _WIN32
  DWORD handles_before{};
  size_t busy_before{};
  PROCESS_MEMORY_COUNTERS_EX before{};
  auto sample = [](DWORD& handles, PROCESS_MEMORY_COUNTERS_EX& mem) {
    return GetProcessHandleCount(GetCurrentProcess(), &handles) &&
        GetProcessMemoryInfo(GetCurrentProcess(), reinterpret_cast<PROCESS_MEMORY_COUNTERS*>(&mem), sizeof(mem));
  };
  if (argc == 3) {
    std::jthread warm([] {});
    warm.join();
    CHECK(sample(handles_before, before));
    CHECK(busy_bytes(busy_before));
  }
#endif
  for (int round = 0; round < 3; ++round) {
    CHECK(coop_speech_model_load(argv[1], COOP_SPEECH_CPU, nullptr, generation, &model, &caps) ==
          COOP_SPEECH_OK);
    CHECK(caps.supports_streaming && coop_speech_mapped_bytes(generation) > 0);
    if (argc != 3) break;
    {
      std::ifstream wav(argv[2], std::ios::binary);
      std::string bytes((std::istreambuf_iterator<char>(wav)), {});
      auto pos = bytes.find("data");
      CHECK(pos != std::string::npos && bytes.size() == pos + 8 + 352000);
      std::vector<float> audio;
      for (size_t i = pos + 8; i < bytes.size(); i += 2)
        audio.push_back(
            static_cast<int16_t>(static_cast<uint8_t>(bytes[i]) | (static_cast<uint8_t>(bytes[i + 1]) << 8)) /
            32768.f);
      CoopBorrowedPcmF32 pcm{audio.data(), audio.size(), 16000};
      std::string text;
      auto decode = [&] {
        return coop_speech_transcribe_borrowed(
            model, generation, pcm,
            R"({"language":"en-US","threads":4,"prompt":"President Kennedy","speechTranslateToEnglish":false})",
            [](void* ctx, const char* s, const char*) { *static_cast<std::string*>(ctx) = s; }, &text);
      };
      CHECK(decode() == COOP_SPEECH_OK);
      std::puts(text.c_str());
      CHECK(text.find("country") != std::string::npos);
      text.clear();
      std::jthread cancel([&] {
        std::this_thread::sleep_for(std::chrono::milliseconds(150));
        coop_speech_model_cancel(model, generation);
      });
      auto status = decode();
      cancel.join();
      CHECK(status == COOP_SPEECH_CANCELLED && text.empty());
      CHECK(coop_speech_model_unload(model, generation) == COOP_SPEECH_OK);
      CHECK(!coop_speech_mapped_bytes(generation));
      std::puts("cancelled; unloaded; mapped bytes=0");
    }
    model = nullptr;
#ifdef _WIN32
    DWORD handles_after{};
    size_t busy_after{};
    PROCESS_MEMORY_COUNTERS_EX after{};
    CHECK(sample(handles_after, after));
    CHECK(busy_bytes(busy_after));
    std::printf("handles=%lu -> %lu; private bytes=%zu -> %zu\n", handles_before, handles_after,
                before.PrivateUsage, after.PrivateUsage);
    std::printf("busy heap bytes=%zu -> %zu\n", busy_before, busy_after);
    if (round == 0) {
      handles_before = handles_after;
      busy_before = busy_after;
      before = after;
    } else {
      CHECK(handles_after <= handles_before);
      CHECK(busy_after <= busy_before + 8192);
    }
#endif
  }
  if (argc == 3) return 0;
  float silent[512]{};
  CoopBorrowedPcmF32 short_pcm{silent, 512, 16000};
  bool received = false;
  for (auto options : {R"({"language":"fr"})", R"({"threads":0})", R"({"prompt":42})"})
    CHECK(coop_speech_transcribe_borrowed(model, generation, short_pcm, options, receive, &received)
          == COOP_SPEECH_INVALID_ARG);
  CHECK(coop_speech_transcribe_borrowed(model, generation, short_pcm,
        R"({"speechLanguage":"fr"})", receive, &received) == COOP_SPEECH_INVALID_ARG);
  CHECK(!received);
  CHECK(coop_speech_transcribe_borrowed(model, generation, short_pcm,
        R"({"language":"en-US","threads":2,"prompt":"Hello"})", receive, &received) == COOP_SPEECH_OK && received);
  CHECK(coop_speech_model_cancel(model, generation + 1) == COOP_SPEECH_INVALID_ARG);
  CHECK(coop_speech_model_cancel(model, generation) == COOP_SPEECH_OK);
  CHECK(coop_speech_transcribe_borrowed(model, generation, short_pcm, "{}", receive, &received)
        == COOP_SPEECH_CANCELLED);
  CHECK(coop_speech_model_unload(model, generation) == COOP_SPEECH_OK);
  CHECK(coop_speech_model_load(argv[1], COOP_SPEECH_CPU, nullptr, generation, &model, &caps)
        == COOP_SPEECH_OK);
  CoopSpeechStreamHandle* stream{};
  CHECK(coop_speech_stream_begin(model, generation, "{}", &stream) == COOP_SPEECH_OK);
  CoopSpeechStatus first{}, second{};
  std::thread worker([&] { first = coop_speech_model_unload(model, generation); });
  second = coop_speech_model_unload(model, generation);
  worker.join();
  CHECK((first == COOP_SPEECH_OK && second == COOP_SPEECH_INVALID_ARG) ||
        (second == COOP_SPEECH_OK && first == COOP_SPEECH_INVALID_ARG));
  std::vector<float> samples(4800000, 0.1f);
  CoopBorrowedPcmF32 pcm{samples.data(), samples.size(), 16000};
  bool empty = false;
  CHECK(coop_speech_stream_feed_borrowed(stream, generation, pcm, receive, &empty) == COOP_SPEECH_OK);
  CHECK(coop_speech_stream_feed_borrowed(stream, generation, pcm, receive, &empty) == COOP_SPEECH_INVALID_PCM);
  CHECK(coop_speech_stream_reset(stream, generation) == COOP_SPEECH_OK);
  empty = false;
  CHECK(coop_speech_stream_finish(stream, generation, receive, &empty) == COOP_SPEECH_OK && empty);
  CHECK(coop_speech_stream_destroy(stream, generation) == COOP_SPEECH_OK);
  // Concurrent stream create/destroy vs transcribe stress (verifies ~CoopSpeechStreamHandle locking).
  {
    CoopSpeechModelHandle* concurrent{};
    CHECK(coop_speech_model_load(argv[1], COOP_SPEECH_CPU, nullptr, generation, &concurrent, &caps)
          == COOP_SPEECH_OK);
    CHECK(coop_speech_mapped_bytes(generation) > 0);
    std::thread churn([&] {
      for (int i = 0; i < 8; ++i) {
        CoopSpeechStreamHandle* st{};
        if (coop_speech_stream_begin(concurrent, generation, "{}", &st) == COOP_SPEECH_OK) {
          (void)coop_speech_stream_destroy(st, generation);
        }
      }
    });
    for (int i = 0; i < 4; ++i) {
      bool ok = false;
      CHECK(coop_speech_transcribe_borrowed(concurrent, generation, short_pcm,
            R"({"language":"en-US","threads":1})", receive, &ok) == COOP_SPEECH_OK);
    }
    churn.join();
    CHECK(coop_speech_model_unload(concurrent, generation) == COOP_SPEECH_OK);
  }
  CHECK(coop_speech_model_unload(model, generation) == COOP_SPEECH_INVALID_ARG);
  CHECK(coop_speech_mapped_bytes(generation) == 0);
  return 0;
}
