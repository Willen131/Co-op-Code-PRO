// Native POSIX/X11/Wayland process and PNG validation helpers (zero Python runtime).
struct Child {
  int fd = -1;
  pid_t pid = -1;
  int wait() noexcept {
    if (pid <= 0) return -1;
    int status{};
    pid_t result;
    do { result = waitpid(pid, &status, 0); } while (result < 0 && errno == EINTR);
    pid = -1;
    return result > 0 && WIFEXITED(status) ? WEXITSTATUS(status) : -1;
  }
  ~Child() {
    if (fd >= 0) close(fd);
    if (pid > 0) {
      kill(pid, SIGKILL);
      wait();
    }
  }
};

struct TempDir {
  std::string path;
  explicit TempDir() {
    char tpl[] = "/tmp/coop-shot-XXXXXX";
    if (mkdtemp(tpl)) path = tpl;
  }
  ~TempDir() {
    if (!path.empty()) {
      unlink((path + "/capture.png").c_str());
      rmdir(path.c_str());
    }
  }
};

CoopOsStatus run_native(const char* program, std::vector<std::string>& argv,
                        int timeout_sec, bool search_path, std::string& output) {
  std::vector<char*> args;
  args.reserve(argv.size() + 1);
  for (auto& item : argv) args.push_back(item.data());
  args.push_back(nullptr);
  int pipefd[2]{-1, -1};
  if (pipe2(pipefd, O_CLOEXEC) != 0) return COOP_OS_INTERNAL;
  Child child{pipefd[0], -1};
  posix_spawn_file_actions_t actions{};
  int err = posix_spawn_file_actions_init(&actions);
  if (!err) {
    err = posix_spawn_file_actions_adddup2(&actions, pipefd[1], STDOUT_FILENO);
    pid_t pid{};
    if (!err) {
      err = search_path
                ? posix_spawnp(&pid, program, &actions, nullptr, args.data(), environ)
                : posix_spawn(&pid, program, &actions, nullptr, args.data(), environ);
    }
    if (!err) child.pid = pid;
    posix_spawn_file_actions_destroy(&actions);
  }
  close(pipefd[1]);
  if (err) {
    if (err == ENOENT) return COOP_OS_UNSUPPORTED;
    if (err == EACCES || err == EPERM) return COOP_OS_PERMISSION_DENIED;
    return COOP_OS_INTERNAL;
  }
  using namespace std::chrono;
  const auto deadline = steady_clock::now() + seconds(timeout_sec);
  pollfd input{child.fd, POLLIN, 0};
  char bytes[65536];
  for (;;) {
    const auto ms = duration_cast<milliseconds>(deadline - steady_clock::now()).count();
    if (ms <= 0) return COOP_OS_TIMEOUT;
    const int ready = poll(&input, 1, static_cast<int>(ms));
    if (ready < 0 && errno == EINTR) continue;
    if (ready < 0) return COOP_OS_INTERNAL;
    if (!ready) return COOP_OS_TIMEOUT;
    const auto n = read(child.fd, bytes, sizeof(bytes));
    if (n < 0 && errno == EINTR) continue;
    if (n < 0 || output.size() > 33u * 1024u * 1024u) return COOP_OS_INTERNAL;
    if (!n) break;
    output.append(bytes, static_cast<size_t>(n));
  }
  const int code = child.wait();
  if (code == 0) return COOP_OS_OK;
  if (code == 127) return COOP_OS_UNSUPPORTED;
  if (code >= 3 && code <= 7) return static_cast<CoopOsStatus>(code);
  return COOP_OS_INTERNAL;
}

bool read_png_file(const std::string& path, std::string& out) {
  const int fd = open(path.c_str(), O_RDONLY | O_CLOEXEC);
  if (fd < 0) return false;
  char buf[65536];
  constexpr size_t limit = 32u * 1024u * 1024u;
  for (;;) {
    const auto n = read(fd, buf, sizeof(buf));
    if (n < 0 && errno == EINTR) continue;
    if (n < 0 || out.size() + static_cast<size_t>(n) > limit) { close(fd); return false; }
    if (!n) break;
    out.append(buf, static_cast<size_t>(n));
  }
  close(fd);
  return true;
}

bool parse_png_ihdr(std::string_view data, uint32_t& width, uint32_t& height) noexcept {
  if (data.size() < 33 || !data.starts_with("\x89PNG\r\n\x1a\n\0\0\0\rIHDR")) return false;
  auto be32 = [&](size_t pos) noexcept {
    uint32_t v = 0;
    for (size_t i = 0; i < 4; ++i) v = (v << 8) | static_cast<unsigned char>(data[pos + i]);
    return v;
  };
  width = be32(16);
  height = be32(20);
  if (!width || !height || uint64_t(width) * height > 67108864u) return false;
  size_t off = 8;
  while (off + 12 <= data.size()) {
    const uint32_t len = be32(off);
    if (len > data.size() - off - 12) return false;
    const auto kind = data.substr(off + 4, 4);
    off += size_t(len) + 12;
    if (kind == "IEND") return off == data.size();
  }
  return false;
}
