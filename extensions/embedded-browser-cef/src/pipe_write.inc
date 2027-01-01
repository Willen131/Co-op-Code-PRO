bool write_bounded(std::uintptr_t output, std::string_view bytes,
                   PipeClock::time_point deadline) noexcept {
#ifdef _WIN32
  const HANDLE pipe = reinterpret_cast<HANDLE>(output);
  if (!pipe || pipe == INVALID_HANDLE_VALUE) return false;
#else
  const int fd = static_cast<int>(output);
  const int flags = fcntl(fd, F_GETFL);
  if (flags < 0 || (!(flags & O_NONBLOCK) && fcntl(fd, F_SETFL, flags | O_NONBLOCK) < 0))
    return false;
#endif
  while (!bytes.empty()) {
    if (PipeClock::now() >= deadline) return false;
#ifdef _WIN32
    DWORD written = 0;
    if (!WriteFile(pipe, bytes.data(), static_cast<DWORD>(bytes.size()), &written, nullptr)) {
      const DWORD err = GetLastError();
      if (err == ERROR_NO_DATA || err == ERROR_PIPE_BUSY) {
        if (!SwitchToThread()) Sleep(1);
        continue;
      }
      return false;
    }
    if (!written) {
      if (!SwitchToThread()) Sleep(1);
      continue;
    }
#else
    const auto written = write(fd, bytes.data(), bytes.size());
    if (written < 0 && errno == EINTR) continue;
    if (written < 0 && (errno == EAGAIN || errno == EWOULDBLOCK)) {
      pollfd writable{fd, POLLOUT, 0};
      const auto left = std::chrono::ceil<std::chrono::milliseconds>(deadline - PipeClock::now());
      if (left.count() <= 0) return false;
      const auto ready = poll(&writable, 1, static_cast<int>(left.count()));
      if (ready < 0 && errno == EINTR) continue;
      if (ready <= 0 || !(writable.revents & POLLOUT)) return false;
      continue;
    }
    if (written <= 0) return false;
#endif
    bytes.remove_prefix(written);
  }
  return true;
}
