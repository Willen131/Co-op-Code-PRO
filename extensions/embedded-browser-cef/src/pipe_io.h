#pragma once

#include "cef_sidecar_protocol.h"
#include "json.h"
#include "pipe_write.h"

#include <algorithm>
#include <array>
#include <atomic>
#include <chrono>
#include <condition_variable>
#include <deque>
#include <mutex>
#include <string>
#include <thread>

#ifdef _WIN32
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>
#else
#include <cerrno>
#include <fcntl.h>
#include <poll.h>
#include <unistd.h>
#endif

namespace coop::cef {

// Asynchronous blocking writer: never sets PIPE_NOWAIT or sleeps on TID_UI,
// and never permanently poisons the channel on transient backpressure.
class PipeOutput {
 public:
  static constexpr std::size_t kMaxQueuedBytes = 16u * 1024u * 1024u;
  static constexpr std::size_t kMaxQueuedMessages = 512u;

  explicit PipeOutput(std::uintptr_t handle) : handle_(handle) {
#ifdef _WIN32
    const HANDLE pipe = reinterpret_cast<HANDLE>(handle_);
    configured_ = pipe != nullptr && pipe != INVALID_HANDLE_VALUE;
#else
    const int fd = static_cast<int>(handle_);
    const int flags = fcntl(fd, F_GETFL);
    configured_ = flags >= 0 && ((flags & O_NONBLOCK) || fcntl(fd, F_SETFL, flags | O_NONBLOCK) == 0);
#endif
    if (configured_) {
      writer_ = std::thread([this] { writer_loop(); });
    } else {
      exited_ = true;
      writer_done_.store(true, std::memory_order_release);
      failed_.store(true, std::memory_order_release);
    }
  }

  ~PipeOutput() noexcept { finish(std::chrono::milliseconds(1500)); }
  PipeOutput(const PipeOutput&) = delete;
  PipeOutput& operator=(const PipeOutput&) = delete;

  bool send(const Json& message) {
    if (failed_.load(std::memory_order_acquire)) return false;
    auto bytes = message.dump();
    if (bytes.size() > kMaxFrameBytes) return false;
    bytes.push_back('\0');
    std::lock_guard lock(mutex_);
    if (!configured_ || closing_ || exited_ || failed_.load(std::memory_order_relaxed))
      return false;
    if (queued_bytes_ > 0 &&
        (queued_bytes_ + bytes.size() > kMaxQueuedBytes || queue_.size() >= kMaxQueuedMessages)) {
      // Transient backpressure: drop this send without poisoning the stream.
      return false;
    }
    queued_bytes_ += bytes.size();
    queue_.push_back(std::move(bytes));
    cv_.notify_one();
    return true;
  }

  void finish(std::chrono::milliseconds drain_timeout = std::chrono::milliseconds(1500)) noexcept {
    try {
      const auto deadline = PipeClock::now() + drain_timeout;
      {
        std::unique_lock lock(mutex_);
        closing_ = true;
        cv_.notify_one();
        cv_drained_.wait_until(lock, deadline, [this] { return exited_; });
        if (!exited_) {
          failed_.store(true, std::memory_order_release);
          abort_.store(true, std::memory_order_release);
          cv_.notify_all();
        }
      }
#ifdef _WIN32
      while (!writer_done_.load(std::memory_order_acquire) && writer_.joinable()) {
        if (HANDLE h = writer_thread_.load(std::memory_order_acquire)) {
          CancelSynchronousIo(h);
        }
        Sleep(1);
      }
#endif
      if (writer_.joinable()) writer_.join();
#ifdef _WIN32
      if (HANDLE h = writer_thread_.exchange(nullptr, std::memory_order_acq_rel)) {
        CloseHandle(h);
      }
#endif
    } catch (...) {
      failed_.store(true, std::memory_order_release);
    }
  }

  bool failed() const noexcept { return failed_.load(std::memory_order_acquire); }

 private:
  bool write_record(std::string_view bytes) noexcept {
#ifdef _WIN32
    const HANDLE pipe = reinterpret_cast<HANDLE>(handle_);
    while (!bytes.empty()) {
      if (abort_.load(std::memory_order_acquire)) return false;
      const DWORD chunk = static_cast<DWORD>(std::min<std::size_t>(bytes.size(), 64u * 1024u));
      DWORD written = 0;
      if (!WriteFile(pipe, bytes.data(), chunk, &written, nullptr) || written == 0) return false;
      bytes.remove_prefix(written);
    }
    return true;
#else
    const int fd = static_cast<int>(handle_);
    while (!bytes.empty()) {
      if (abort_.load(std::memory_order_acquire)) return false;
      const auto written = write(fd, bytes.data(), bytes.size());
      if (written < 0 && errno == EINTR) continue;
      if (written < 0 && (errno == EAGAIN || errno == EWOULDBLOCK)) {
        pollfd writable{fd, POLLOUT, 0};
        const auto ready = poll(&writable, 1, 100);
        if (ready < 0 && errno == EINTR) continue;
        if (ready < 0 || (ready > 0 && !(writable.revents & POLLOUT))) return false;
        continue;
      }
      if (written <= 0) return false;
      bytes.remove_prefix(static_cast<std::size_t>(written));
    }
    return true;
#endif
  }

  void writer_loop() noexcept {
#ifdef _WIN32
    HANDLE self = nullptr;
    if (DuplicateHandle(GetCurrentProcess(), GetCurrentThread(), GetCurrentProcess(),
                        &self, 0, FALSE, DUPLICATE_SAME_ACCESS)) {
      writer_thread_.store(self, std::memory_order_release);
    }
#endif
    try {
      for (;;) {
        std::string next;
        {
          std::unique_lock lock(mutex_);
          cv_.wait(lock, [this] {
            return !queue_.empty() || closing_ || abort_.load(std::memory_order_acquire);
          });
          if (abort_.load(std::memory_order_acquire) ||
              failed_.load(std::memory_order_acquire)) break;
          if (queue_.empty()) {
            if (closing_) break;
            continue;
          }
          next = std::move(queue_.front());
          queue_.pop_front();
          queued_bytes_ -= next.size();
        }
        if (!write_record(next)) {
          failed_.store(true, std::memory_order_release);
          break;
        }
      }
    } catch (...) {
      failed_.store(true, std::memory_order_release);
    }
    writer_done_.store(true, std::memory_order_release);
    std::lock_guard lock(mutex_);
    queue_.clear();
    queued_bytes_ = 0;
    exited_ = true;
    cv_drained_.notify_all();
  }

  std::uintptr_t handle_;
  std::mutex mutex_;
  std::condition_variable cv_;
  std::condition_variable cv_drained_;
  std::deque<std::string> queue_;
  std::size_t queued_bytes_ = 0;
  std::atomic_bool failed_{false};
  std::atomic_bool abort_{false};
  std::atomic_bool writer_done_{false};
#ifdef _WIN32
  std::atomic<HANDLE> writer_thread_{nullptr};
#endif
  bool configured_ = false;
  bool closing_ = false;
  bool exited_ = false;
  std::thread writer_;
};

#ifdef _WIN32
// Blocking control-pipe monitor: 0 Hz idle wakeups, cancels main ReadFile on parent EOF.
class Win32ControlWatcher {
 public:
  explicit Win32ControlWatcher(std::optional<std::uintptr_t> control) noexcept {
    if (!control) return;
    parent_ = reinterpret_cast<HANDLE>(*control);
    if (!parent_ || parent_ == INVALID_HANDLE_VALUE) return;
    if (!DuplicateHandle(GetCurrentProcess(), GetCurrentThread(), GetCurrentProcess(),
                         &main_thread_, 0, FALSE, DUPLICATE_SAME_ACCESS)) {
      main_thread_ = nullptr;
      return;
    }
    try {
      watcher_ = std::thread([this] { watch_loop(); });
    } catch (...) {
      CloseHandle(main_thread_);
      main_thread_ = nullptr;
      watcher_done_.store(true, std::memory_order_release);
    }
  }

  ~Win32ControlWatcher() noexcept { stop(); }
  Win32ControlWatcher(const Win32ControlWatcher&) = delete;
  Win32ControlWatcher& operator=(const Win32ControlWatcher&) = delete;

  bool control_closed() const noexcept { return closed_.load(std::memory_order_acquire); }

  void stop() noexcept {
    stop_.store(true, std::memory_order_release);
    if (watcher_.joinable()) {
      while (!watcher_done_.load(std::memory_order_acquire)) {
        if (HANDLE h = watcher_thread_.load(std::memory_order_acquire)) {
          CancelSynchronousIo(h);
        }
        Sleep(1);
      }
      watcher_.join();
    }
    if (HANDLE h = watcher_thread_.exchange(nullptr, std::memory_order_acq_rel)) {
      CloseHandle(h);
    }
    if (main_thread_) {
      CloseHandle(main_thread_);
      main_thread_ = nullptr;
    }
  }

 private:
  void watch_loop() noexcept {
    HANDLE self = nullptr;
    if (DuplicateHandle(GetCurrentProcess(), GetCurrentThread(), GetCurrentProcess(),
                        &self, 0, FALSE, DUPLICATE_SAME_ACCESS)) {
      watcher_thread_.store(self, std::memory_order_release);
    }
    std::array<char, 256> sink{};
    while (!stop_.load(std::memory_order_acquire)) {
      DWORD n = 0;
      if (!ReadFile(parent_, sink.data(), static_cast<DWORD>(sink.size()), &n, nullptr) || n == 0) {
        if (!stop_.load(std::memory_order_acquire)) {
          closed_.store(true, std::memory_order_release);
          while (!stop_.load(std::memory_order_acquire)) {
            if (CancelSynchronousIo(main_thread_)) break;
            if (GetLastError() != ERROR_NOT_FOUND) break;
            Sleep(1);
          }
        }
        break;
      }
    }
    watcher_done_.store(true, std::memory_order_release);
  }

  HANDLE parent_ = nullptr;
  HANDLE main_thread_ = nullptr;
  std::atomic_bool stop_{false};
  std::atomic_bool closed_{false};
  std::atomic_bool watcher_done_{false};
  std::atomic<HANDLE> watcher_thread_{nullptr};
  std::thread watcher_;
};
#endif

}  // namespace coop::cef
