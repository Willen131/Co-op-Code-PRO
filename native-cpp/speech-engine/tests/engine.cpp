#include "coop_speech_engine.h"
#include <array>
#include <atomic>
#include <barrier>
#include <cstdio>
#include <filesystem>
#include <fstream>
#include <random>
#include <string>
#include <vector>
#include <thread>
#ifdef _WIN32
#define PSAPI_VERSION 2
#include <windows.h>
#include <psapi.h>
#endif

#define CHECK(expr) do { if (!(expr)) { std::fprintf(stderr, "%d: %s\n", __LINE__, #expr); return 1; } } while (false)

namespace speech {
extern std::atomic<void (*)() noexcept> on_decode_check;
extern thread_local unsigned pools_started, pools_joined, pooled_graphs, aborted_graphs;
}

namespace {
#ifdef _WIN32
// Exercise the ABI's thread-local error isolation under concurrent registration.
// A common start does not guarantee contention inside winpthreads.
bool check_concurrent_callers() {
  constexpr unsigned callers = 4;
  std::barrier start(callers);
  std::array<bool, callers> passed{};
  std::array<std::jthread, callers> sessions;
  for (unsigned i = 0; i < callers; ++i) {
    sessions[i] = std::jthread([&, i] {
      uint32_t version{};
      bool ok = coop_speech_abi_version(&version) == COOP_FFI_OK &&
                version == COOP_SPEECH_ENGINE_ABI_VERSION;
      for (unsigned round = 0; round < 8; ++round) {
        start.arrive_and_wait();
        std::jthread worker([&] {
          if (coop_speech_abi_version(nullptr) != COOP_FFI_ERROR_INVALID_ARGUMENT ||
              !*coop_speech_last_error_message()) ok = false;
        });
        worker.join();
        if (*coop_speech_last_error_message()) ok = false;
      }
      passed[i] = ok;
    });
  }
  for (auto& session : sessions) session.join();
  for (bool ok : passed) if (!ok) return false;
  return true;
}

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
void mark_received(void* ctx, const char*, const char*) noexcept {
  *static_cast<bool*>(ctx) = true;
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
    namespace fs = std::filesystem;
    const auto dir = fs::temp_directory_path() / ("coop-speech-" + std::to_string(std::random_device{}()));
    CHECK(fs::create_directory(dir));
    const auto path = dir / "truncated-whisper.bin";
    const auto utf8 = path.u8string();
    const std::array<uint32_t, 14> header{0x67676d6c, 51864, 1500, 384, 6, 4, 448, 384, 6, 4, 80, 1, 80, 201};
    std::ofstream(path, std::ios::binary).write(reinterpret_cast<const char*>(header.data()), sizeof(header));
    CHECK(coop_speech_model_load(reinterpret_cast<const char*>(utf8.c_str()), COOP_SPEECH_CPU,
                                 nullptr, generation, &model, &caps)
          == COOP_SPEECH_INVALID_ARG);
    CHECK(!model && !coop_speech_mapped_bytes(generation));
    CHECK(fs::remove(path));
    CHECK(fs::remove(dir));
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
    CHECK(check_concurrent_callers());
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
      // Run cancellation at Whisper's first abort check, after it enters decoding.
      static std::atomic<CoopSpeechModelHandle*> decoding{};
      decoding.store(model);
      speech::on_decode_check.store([]() noexcept {
        coop_speech_model_cancel(decoding.exchange(nullptr), generation);
      });
      const auto aborted = speech::aborted_graphs;
      CHECK(decode() == COOP_SPEECH_CANCELLED && !decoding.load() && text.empty());
      CHECK(speech::aborted_graphs == aborted + 1);
      CHECK(speech::pools_started == speech::pools_joined);
      CoopSpeechStreamHandle* stream{};
      CHECK(coop_speech_stream_begin(model, generation, "{}", &stream) == COOP_SPEECH_OK);
      bool received = false;
      CHECK(coop_speech_stream_feed_borrowed(stream, generation, pcm, receive, &received)
            == COOP_SPEECH_OK && received);
      CHECK(coop_speech_model_cancel(model, generation) == COOP_SPEECH_OK);
      received = false;
      CHECK(coop_speech_stream_finish(stream, generation, mark_received, &received)
            == COOP_SPEECH_CANCELLED && !received);
      CHECK(coop_speech_stream_destroy(stream, generation) == COOP_SPEECH_OK);
      const auto pools = speech::pools_started;
      const auto graphs = speech::pooled_graphs;
      CHECK(decode() == COOP_SPEECH_OK && text.find("country") != std::string::npos);
      CHECK(speech::pools_started == pools + 1 && speech::pools_joined == speech::pools_started);
      CHECK(speech::pooled_graphs - graphs > 1);
      std::printf("joined one CPU pool for %u graphs\n", speech::pooled_graphs - graphs);
      std::puts(text.c_str());
#ifdef __MINGW32__
      // A non-silent 32 ms clip runs the mel transform but is too short for
      // encoding. It must replace the previous spectrogram and transcript.
      const std::array<float, 512> impulse{0.5f};
      const CoopBorrowedPcmF32 clip{impulse.data(), impulse.size(), 16000};
      const auto pools_before_clip = speech::pools_started;
      DWORD handles_before_clip{}, handles_after_clip{};
      CHECK(GetProcessHandleCount(GetCurrentProcess(), &handles_before_clip));
      bool empty = false;
      CHECK(coop_speech_transcribe_borrowed(model, generation, clip, R"({"threads":4,"language":"en"})",
                                            receive, &empty) == COOP_SPEECH_OK && empty);
      CHECK(speech::pools_started == pools_before_clip);
      CHECK(GetProcessHandleCount(GetCurrentProcess(), &handles_after_clip));
      CHECK(handles_after_clip <= handles_before_clip);
#endif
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
  received = false;
  CHECK(coop_speech_transcribe_borrowed(model, generation, short_pcm, "{}", receive, &received)
        == COOP_SPEECH_OK && received);
  CoopSpeechStreamHandle* first_stream{};
  CoopSpeechStreamHandle* second_stream{};
  CHECK(coop_speech_stream_begin(model, generation, "{}", &first_stream) == COOP_SPEECH_OK);
  CHECK(coop_speech_stream_begin(model, generation, "{}", &second_stream) == COOP_SPEECH_OK);
  CHECK(coop_speech_model_cancel(model, generation) == COOP_SPEECH_OK);
  received = false;
  CHECK(coop_speech_stream_finish(first_stream, generation, mark_received, &received)
        == COOP_SPEECH_CANCELLED && !received);
  CoopSpeechStreamHandle* stream{};
  CHECK(coop_speech_stream_begin(model, generation, "{}", &stream) == COOP_SPEECH_OK);
  CHECK(coop_speech_stream_feed_borrowed(second_stream, generation, short_pcm, mark_received, &received)
        == COOP_SPEECH_CANCELLED && !received);
  CHECK(coop_speech_stream_finish(second_stream, generation, mark_received, &received)
        == COOP_SPEECH_CANCELLED && !received);
  CHECK(coop_speech_stream_destroy(first_stream, generation) == COOP_SPEECH_OK);
  CHECK(coop_speech_stream_destroy(second_stream, generation) == COOP_SPEECH_OK);
  CHECK(coop_speech_stream_feed_borrowed(stream, generation, short_pcm, receive, &received)
        == COOP_SPEECH_OK && received);
  received = false;
  CHECK(coop_speech_stream_finish(stream, generation, receive, &received)
        == COOP_SPEECH_OK && received);
  CHECK(coop_speech_stream_reset(stream, generation) == COOP_SPEECH_OK);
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
