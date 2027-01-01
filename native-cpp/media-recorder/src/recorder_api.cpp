#include "recorder.hpp"

#include <algorithm>
#include <condition_variable>
#include <cstdio>
#include <limits>
#include <shared_mutex>
#include <thread>

using namespace recorder;

namespace {
thread_local char diagnostic[256]{};

CoopRecorderStatus error(CoopRecorderStatus status, const char* message) noexcept {
  std::snprintf(diagnostic, sizeof diagnostic, "%s", message);
  return status;
}

template<class Fn>
CoopRecorderStatus checked(Fn fn) noexcept {
  diagnostic[0] = '\0';
  try {
    auto status = fn();
    if (status != COOP_RECORDER_OK && !diagnostic[0])
      return error(status, "Invalid recorder argument or unsupported texture");
    return status;
  } catch (const std::exception& ex) {
    return error(COOP_RECORDER_INTERNAL, ex.what());
  } catch (...) {
    return error(COOP_RECORDER_INTERNAL, "Unknown recorder failure");
  }
}

bool budget_fits(size_t queued, size_t worker, size_t frame_bytes) noexcept {
  if (queued > kMaxQueuedBytes || worker > kMaxQueuedBytes - queued) return false;
  return frame_bytes <= kMaxQueuedBytes - (queued + worker);
}
}  // namespace

struct CoopRecorderHandle {
  const CoopRecorderConfig config;
  OverlayQueue inputs;
  std::shared_mutex submissions;
  std::mutex reader_mutex;
  TextureReader reader;
  std::mutex mutex;
  std::condition_variable ready;
  std::array<Frame, 4> frames;
  size_t head = 0, count = 0;
  size_t queued_bytes = 0, worker_bytes = 0;
  uint64_t submitted = 0, last_input = 0, next_pts = 0;
  bool stopped = false, cancelled = false;
  char failure[256]{};
  Bytes data;
  std::thread worker;

  explicit CoopRecorderHandle(CoopRecorderConfig c) : config(c), worker([this] { run(); }) {}

  // Keep the handle alive on join failure so checked() can report an error
  // without destroying a joinable thread or detaching it from its storage.
  void cancel_and_join() {
    // Wait for admitted submissions, including their queue recheck and notification.
    // The owner must prevent new calls once destruction starts.
    std::unique_lock exclusive(submissions);
    if (!worker.joinable()) return;
    {
      std::lock_guard lock(mutex);
      cancelled = true;
    }
    ready.notify_all();
    worker.join();
  }

  void encode() {
    std::unique_ptr<Output> output;
    std::unique_ptr<Encoder> encoder;
    bool first = true;
    for (;;) {
      Frame frame;
      size_t bytes = 0;
      {
        std::unique_lock lock(mutex);
        ready.wait(lock, [&] { return count || stopped || cancelled; });
        if (cancelled) return;
        if (!count) break;
        frame = std::move(frames[head]);
        bytes = frame.rgba.size();
        head = (head + 1) % frames.size();
        --count;
        queued_bytes -= std::min(queued_bytes, bytes);
        worker_bytes += bytes;
      }
      struct WorkerBudgetGuard {
        CoopRecorderHandle* self;
        size_t bytes;
        ~WorkerBudgetGuard() noexcept {
          try {
            std::lock_guard lock(self->mutex);
            self->worker_bytes -= std::min(self->worker_bytes, bytes);
          } catch (...) {
          }
        }
      } guard{this, bytes};
      composite(config, frame);
      auto nv12 = to_nv12(config, frame.rgba);
      if (first) {
        output = std::make_unique<Output>();
        try {
          encoder = make_platform_encoder(config, output->pending());
          if (encoder) encoder->write(frame, nv12);
        } catch (...) {
          encoder.reset();
          std::error_code ec;
          std::filesystem::remove(output->pending(), ec);
        }
        first = false;
        if (encoder) continue;
        encoder = make_fallback(config, output->pending());
      }
      if (!encoder) throw std::runtime_error("Encoder unavailable");
      encoder->write(frame, nv12);
    }
    if (!encoder) throw std::runtime_error("No frames submitted");
    encoder->finish();
    encoder.reset();
    data = output->publish();
  }

  void run() noexcept {
    try {
      encode();
    } catch (const std::exception& ex) {
      try {
        std::lock_guard lock(mutex);
        std::snprintf(failure, sizeof failure, "%s", ex.what());
      } catch (...) {
      }
    } catch (...) {
      try {
        std::lock_guard lock(mutex);
        std::snprintf(failure, sizeof failure, "Unknown encoding failure");
      } catch (...) {
      }
    }
  }
};

extern "C" CoopFfiStatus coop_recorder_abi_version(uint32_t* version) noexcept try {
  if (!version) return COOP_FFI_ERROR_INVALID_ARGUMENT;
  *version = COOP_MEDIA_RECORDER_ABI_VERSION;
  return COOP_FFI_OK;
} catch (...) {
  error(COOP_RECORDER_INTERNAL, "Unknown recorder failure");
  return COOP_FFI_ERROR_INTERNAL;
}

extern "C" CoopRecorderStatus coop_recorder_normalize_config(CoopRecorderConfig* c) noexcept {
  return checked([&] {
    size_t frame_bytes = 0, nv12_bytes = 0;
    if (!c || !checked_rgba_bytes(c->width, c->height, frame_bytes) ||
        !checked_nv12_bytes(c->width, c->height, nv12_bytes) ||
        frame_bytes > kMaxQueuedBytes || (c->fps != 30 && c->fps != 60) ||
        c->codec > COOP_RECORDER_VP9_WEBM || c->hw_accel > 1)
      return error(COOP_RECORDER_INVALID_ARGUMENT, "Expected even dimensions up to 8192 and 30/60 fps");
    uint64_t rate = c->bitrate_bps;
    if (!rate) rate = (uint64_t(c->width) * uint64_t(c->height) * uint64_t(c->fps) + 10u) / 20u;
    c->bitrate_bps = static_cast<uint32_t>(
        std::clamp<uint64_t>(rate, COOP_RECORDER_MIN_BITRATE_BPS, COOP_RECORDER_MAX_BITRATE_BPS));
    return COOP_RECORDER_OK;
  });
}

extern "C" CoopRecorderStatus coop_recorder_start(
    const CoopRecorderConfig* config, CoopRecorderHandle** out) noexcept {
  return checked([&] {
    if (out) *out = nullptr;
    if (!config || !out) return COOP_RECORDER_INVALID_ARGUMENT;
    auto c = *config;
    auto status = coop_recorder_normalize_config(&c);
    if (status != COOP_RECORDER_OK) return status;
#ifndef COOP_HAS_LIBAV
    if (c.codec == COOP_RECORDER_VP9_WEBM)
      return error(COOP_RECORDER_UNSUPPORTED, "VP9/WebM encoder unavailable");
#endif
    *out = std::make_unique<CoopRecorderHandle>(c).release();
    return COOP_RECORDER_OK;
  });
}

extern "C" CoopRecorderStatus coop_recorder_submit_texture(
    CoopRecorderHandle* h, void* texture, uint64_t pts) noexcept {
  return checked([&] {
    if (!h || !texture) return COOP_RECORDER_INVALID_ARGUMENT;
    std::shared_lock submission(h->submissions);
    size_t frame_bytes = 0;
    if (!checked_rgba_bytes(h->config.width, h->config.height, frame_bytes))
      return error(COOP_RECORDER_INVALID_ARGUMENT, "Invalid recorder dimensions");
    std::unique_lock lock(h->mutex);
    if (h->stopped || h->cancelled) return error(COOP_RECORDER_INVALID_STATE, "Recorder stopped");
    if (h->failure[0]) return error(COOP_RECORDER_ENCODE_FAILED, h->failure);
    if (h->count == h->frames.size()) return error(COOP_RECORDER_BUSY, "Frame queue full");
    if (!budget_fits(h->queued_bytes, h->worker_bytes, frame_bytes))
      return error(COOP_RECORDER_BUSY, "Frame byte budget full");
    if ((h->submitted && pts <= h->last_input) ||
        std::max(pts, h->next_pts) > uint64_t(INT64_MAX) / 10 - 1000000)
      return error(COOP_RECORDER_INVALID_ARGUMENT, "Expected increasing microsecond timestamps");
    Frame frame;
    lock.unlock();
    {
      // Serialize staging and immediate-context access without blocking the encoder.
      std::lock_guard reader_lock(h->reader_mutex);
      auto status = h->reader.read(h->config, texture, frame.rgba);
      if (status != COOP_RECORDER_OK) return status;
    }
    if (frame.rgba.size() != frame_bytes)
      return error(COOP_RECORDER_ENCODE_FAILED, "Unexpected decoded frame size");
    lock.lock();
    if (h->stopped || h->cancelled) return error(COOP_RECORDER_INVALID_STATE, "Recorder stopped");
    if (h->failure[0]) return error(COOP_RECORDER_ENCODE_FAILED, h->failure);
    if (h->count >= h->frames.size()) return error(COOP_RECORDER_BUSY, "Frame queue full");
    if (!budget_fits(h->queued_bytes, h->worker_bytes, frame.rgba.size()))
      return error(COOP_RECORDER_BUSY, "Frame byte budget full");
    if (h->submitted && pts <= h->last_input)
      return error(COOP_RECORDER_INVALID_ARGUMENT, "Expected increasing microsecond timestamps");
    if (std::max(pts, h->next_pts) > uint64_t(INT64_MAX) / 10 - 1000000)
      return error(COOP_RECORDER_INVALID_ARGUMENT, "Timestamp exceeds encoder limits");
    const auto fps = h->config.fps;
    const auto phase = h->submitted % fps;
    frame.pts = std::max(pts, h->next_pts);
    frame.duration = (phase + 1) * 1000000 / fps - phase * 1000000 / fps;
    frame.overlay = h->inputs.snapshot(pts);
    h->next_pts = frame.pts + frame.duration;
    h->last_input = pts;
    ++h->submitted;
    h->queued_bytes += frame.rgba.size();
    h->frames[(h->head + h->count) % h->frames.size()] = std::move(frame);
    ++h->count;
    lock.unlock();
    h->ready.notify_one();
    return COOP_RECORDER_OK;
  });
}

extern "C" CoopRecorderStatus coop_recorder_push_input(
    CoopRecorderHandle* h, const CoopOverlayInputEvent* input) noexcept {
  return checked([&] {
    if (!h || !input) return COOP_RECORDER_INVALID_ARGUMENT;
    std::lock_guard lock(h->mutex);
    if (h->stopped || h->cancelled) return error(COOP_RECORDER_INVALID_STATE, "Recorder stopped");
    if (h->failure[0]) return error(COOP_RECORDER_ENCODE_FAILED, h->failure);
    return h->inputs.push(*input);
  });
}

extern "C" CoopRecorderStatus coop_recorder_stop_and_drain(
    CoopRecorderHandle* h, const uint8_t** bytes, size_t* size) noexcept {
  return checked([&] {
    if (bytes) *bytes = nullptr;
    if (size) *size = 0;
    if (!h || !bytes || !size) return COOP_RECORDER_INVALID_ARGUMENT;
    {
      std::lock_guard lock(h->mutex);
      if (h->stopped || h->cancelled) return error(COOP_RECORDER_INVALID_STATE, "Recorder stopped");
      h->stopped = true;
    }
    h->ready.notify_one();
    if (h->worker.joinable()) h->worker.join();
    if (h->failure[0]) return error(COOP_RECORDER_ENCODE_FAILED, h->failure);
    if (h->data.empty()) return error(COOP_RECORDER_ENCODE_FAILED, "Empty recording");
    *bytes = h->data.data();
    *size = h->data.size();
    return COOP_RECORDER_OK;
  });
}

extern "C" CoopRecorderStatus coop_recorder_destroy(CoopRecorderHandle* h) noexcept {
  return checked([&] {
    if (h) h->cancel_and_join();
    delete h;
    return COOP_RECORDER_OK;
  });
}
