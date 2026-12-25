#include "capture_internal.h"
#ifdef __linux__
#include <cerrno>
#include <charconv>
#include <chrono>
#include <cstdlib>
#include <cstring>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <spawn.h>
#include <string>
#include <strings.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <unistd.h>
#include <vector>

namespace {
std::string_view env(const char* name) noexcept {
  const auto* value = std::getenv(name);
  return value ? value : "";
}

bool desktop(std::string_view name) noexcept {
  auto names = env("XDG_CURRENT_DESKTOP");
  while (!names.empty()) {
    const auto end = names.find(':');
    const auto item = names.substr(0, end);
    if (item.size() == name.size() && !strncasecmp(item.data(), name.data(), item.size()))
      return true;
    if (end == names.npos) break;
    names.remove_prefix(end + 1);
  }
  return false;
}

CoopLinuxCaptureBackend detect() noexcept {
  const auto session = env("XDG_SESSION_TYPE");
  if (session == "x11") return COOP_LINUX_X11;
  if (!env("FLATPAK_ID").empty() || !env("SNAP").empty()) return COOP_LINUX_WAYLAND_PORTAL;
  if (!env("HYPRLAND_INSTANCE_SIGNATURE").empty() || desktop("hyprland"))
    return COOP_LINUX_HYPRLAND;
  if (!env("NIRI_SOCKET").empty() || desktop("niri")) return COOP_LINUX_NIRI;
  if (session == "wayland" || !env("WAYLAND_DISPLAY").empty()) {
    if (desktop("KDE") || !env("KDE_FULL_SESSION").empty()) return COOP_LINUX_KDE_SCREEN_SHOT_2;
    if (desktop("GNOME")) return COOP_LINUX_GNOME_EXTENSION;
    return COOP_LINUX_WAYLAND_PORTAL;
  }
  return env("DISPLAY").empty() ? COOP_LINUX_AUTO : COOP_LINUX_X11;
}

#include "linux_helper.inc"

std::string_view trim_ascii(std::string_view s) noexcept {
  while (!s.empty() &&
         (s.front() == ' ' || s.front() == '\t' || s.front() == '\r' || s.front() == '\n'))
    s.remove_prefix(1);
  while (!s.empty() &&
         (s.back() == ' ' || s.back() == '\t' || s.back() == '\r' || s.back() == '\n'))
    s.remove_suffix(1);
  return s;
}

template <typename Int>
bool parse_int(std::string_view text, Int& out) noexcept {
  text = trim_ascii(text);
  if (text.empty()) return false;
  const auto [ptr, ec] = std::from_chars(text.data(), text.data() + text.size(), out);
  return ec == std::errc{} && ptr == text.data() + text.size();
}

CoopOsStatus finish_png(std::string_view png_bytes, std::string_view title,
                        CoopWindowMetadata meta, CoopWindowMetadata& window,
                        CoopCapturedBuffer& png) {
  uint32_t w = 0, h = 0;
  if (!parse_png_ihdr(png_bytes, w, h)) return COOP_OS_INTERNAL;
  if (!meta.bounds.width) meta.bounds.width = w;
  if (!meta.bounds.height) meta.bounds.height = h;
  if (coop_capture_fit_size(w, h, &meta.image_width, &meta.image_height) != COOP_OS_OK)
    return COOP_OS_INTERNAL;
  if (w != meta.image_width || h != meta.image_height) return COOP_OS_UNSUPPORTED;
  if (!copy_bytes(png, png_bytes)) return COOP_OS_INTERNAL;
  if (title.size() > 4096) title = title.substr(0, 4096);
  if (!copy_bytes(meta.title_utf8, title)) {
    coop_capture_buffer_free(&png);
    return COOP_OS_INTERNAL;
  }
  window = meta;
  return COOP_OS_OK;
}

CoopOsStatus capture_x11(CoopWindowMetadata& window, CoopCapturedBuffer& png) {
  auto xdo = [](std::vector<std::string> args, std::string& out) {
    out.clear();
    return run_native("xdotool", args, 3, true, out);
  };
  std::string wid_out;
  auto status = xdo({"xdotool", "getactivewindow"}, wid_out);
  if (status != COOP_OS_OK) return status;
  uint64_t wid = 0;
  if (!parse_int(wid_out, wid) || !wid) return COOP_OS_WINDOW_CHANGED;
  const std::string wid_str = std::to_string(wid);
  std::string title, pid_out, geom_out;
  if (xdo({"xdotool", "getwindowname", wid_str}, title) != COOP_OS_OK) title.clear();
  uint32_t pid = 0;
  if (xdo({"xdotool", "getwindowpid", wid_str}, pid_out) == COOP_OS_OK) parse_int(pid_out, pid);
  status = xdo({"xdotool", "getwindowgeometry", "--shell", wid_str}, geom_out);
  if (status != COOP_OS_OK) return status;
  CoopWindowMetadata meta{};
  meta.window_id = static_cast<uintptr_t>(wid);
  meta.process_id = pid;
  size_t pos = 0;
  while (pos < geom_out.size()) {
    const auto end = geom_out.find('\n', pos);
    const auto line =
        std::string_view(geom_out).substr(pos, end == std::string::npos ? end : end - pos);
    if (const auto eq = line.find('='); eq != std::string_view::npos) {
      const auto key = line.substr(0, eq), val = line.substr(eq + 1);
      if (key == "X") parse_int(val, meta.bounds.x);
      else if (key == "Y") parse_int(val, meta.bounds.y);
      else if (key == "WIDTH") parse_int(val, meta.bounds.width);
      else if (key == "HEIGHT") parse_int(val, meta.bounds.height);
    }
    if (end == std::string::npos) break;
    pos = end + 1;
  }
  TempDir dir;
  if (dir.path.empty()) return COOP_OS_INTERNAL;
  const std::string file = dir.path + "/capture.png";
  std::string ignored;
  std::vector<std::string> imp = {"import", "-window", wid_str, file};
  status = run_native("import", imp, 10, true, ignored);
  if (status != COOP_OS_OK) return status;
  std::string after;
  if (xdo({"xdotool", "getactivewindow"}, after) != COOP_OS_OK || trim_ascii(after) != wid_str)
    return COOP_OS_WINDOW_CHANGED;
  std::string png_bytes;
  if (!read_png_file(file, png_bytes)) return COOP_OS_INTERNAL;
  return finish_png(png_bytes, trim_ascii(title), meta, window, png);
}

CoopOsStatus capture_native_helper(const char* name, CoopWindowMetadata& window,
                                   CoopCapturedBuffer& png) {
  std::string base(env("XDG_DATA_HOME"));
  if (base.empty()) {
    const auto home = env("HOME");
    if (home.empty()) return COOP_OS_UNSUPPORTED;
    base = std::string(home) + "/.local/share";
  }
  const std::string exe = base + "/coop/" + name + "-capture/coop-" + name + "-snap-shot";
  if (access(exe.c_str(), X_OK) != 0) return COOP_OS_UNSUPPORTED;
  TempDir dir;
  if (dir.path.empty()) return COOP_OS_INTERNAL;
  std::vector<std::string> args = {exe, "capture", dir.path};
  std::string meta_json;
  const auto status = run_native(exe.c_str(), args, 15, false, meta_json);
  if (status != COOP_OS_OK) return status;
  std::string png_bytes;
  if (!read_png_file(dir.path + "/capture.png", png_bytes)) return COOP_OS_INTERNAL;
  CoopWindowMetadata meta{};
  return finish_png(png_bytes, {}, meta, window, png);
}

CoopOsStatus probe_niri_socket() noexcept {
  const auto sock_path = env("NIRI_SOCKET");
  if (sock_path.empty() || sock_path.size() >= sizeof(sockaddr_un::sun_path))
    return COOP_OS_UNSUPPORTED;
  const int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
  if (fd < 0) return COOP_OS_UNSUPPORTED;
  sockaddr_un addr{};
  addr.sun_family = AF_UNIX;
  std::memcpy(addr.sun_path, sock_path.data(), sock_path.size());
  (void)connect(fd, reinterpret_cast<const sockaddr*>(&addr), sizeof(addr));
  close(fd);
  return COOP_OS_UNSUPPORTED;
}
}  // namespace

CoopOsStatus capture_linux(CoopLinuxCaptureBackend backend, CoopWindowMetadata& window,
                           CoopCapturedBuffer& png) {
  const auto mode = backend == COOP_LINUX_AUTO ? detect() : backend;
  switch (mode) {
    case COOP_LINUX_X11: return capture_x11(window, png);
    case COOP_LINUX_HYPRLAND: return capture_native_helper("hyprland", window, png);
    case COOP_LINUX_KDE_SCREEN_SHOT_2: return capture_native_helper("kde", window, png);
    case COOP_LINUX_NIRI: return probe_niri_socket();
    case COOP_LINUX_WAYLAND_PORTAL:
    case COOP_LINUX_GNOME_EXTENSION:
    case COOP_LINUX_AUTO:
    default:
      return COOP_OS_UNSUPPORTED;
  }
}
#endif

extern "C" CoopOsStatus coop_detect_linux_backend(CoopLinuxCaptureBackend* backend) noexcept {
  if (!backend) return COOP_OS_INVALID_ARGUMENT;
#ifdef __linux__
  try {
    *backend = detect();
    return *backend == COOP_LINUX_AUTO ? COOP_OS_UNSUPPORTED : COOP_OS_OK;
  } catch (...) {
    *backend = COOP_LINUX_AUTO;
    return COOP_OS_INTERNAL;
  }
#else
  *backend = COOP_LINUX_AUTO;
  return COOP_OS_UNSUPPORTED;
#endif
}
