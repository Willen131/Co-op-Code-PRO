#include "cef_sidecar_protocol.h"
#include "json.h"
#include "pipe_io.h"
#include "surface.h"
#include "pipe_write.h"

#include <algorithm>
#include <array>
#include <atomic>
#include <cerrno>
#include <cmath>
#include <mutex>
#include <thread>
#include <tuple>

#ifdef _WIN32
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>
#else
#include <fcntl.h>
#include <poll.h>
#include <unistd.h>
#endif

namespace coop::cef {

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

bool CdpPipeFramer::push(std::string_view bytes, void* context, Emit emit) noexcept try {
  if (failed_ || !emit) return false;
  failed_ = true;
  while (!bytes.empty()) {
    const auto end = bytes.find('\0');
    const auto piece = bytes.substr(0, end);
    if (piece.size() > kMaxFrameBytes - pending_.size()) return false;
    pending_.append(piece);
    if (end == std::string_view::npos) break;
    if (!emit(context, pending_)) return false;
    pending_.clear();
    bytes.remove_prefix(end + 1);
  }
  failed_ = false;
  return true;
} catch (...) {
  return false;
}

namespace {

using Object = Json::Object;
using Array = Json::Array;

Array rectangles(std::span<const Rect> region) {
  Array values;
  for (auto r : region)
    values.emplace_back(Object{{"x", r.x}, {"y", r.y}, {"width", r.width}, {"height", r.height}});
  return values;
}

Object metadata(const TextureHeader& header, const FrameLayout& layout,
                std::span<const Rect> dirty, std::string_view kind) {
  return {{"kind", std::string(kind)}, {"version", int(header.version)},
          {"byteCount", int(header.byte_count)}, {"generation", double(header.generation)},
          {"layoutRevision", double(header.layout_revision)}, {"width", double(header.width)},
          {"frameGeneration", double(layout.frame_generation)},
          {"pixelWidth", double(header.width)}, {"pixelHeight", double(header.height)},
          {"scaleFactor", layout.scale_factor_milli / 1000.0},
          {"luidLow", double(current_gpu_channel().luid_low)},
          {"luidHigh", current_gpu_channel().luid_high},
          {"height", double(header.height)}, {"x", layout.slot.x}, {"y", layout.slot.y},
          {"scaleFactorMilli", double(layout.scale_factor_milli)},
          {"visible", rectangles(layout.visible)}, {"dirtyRects", rectangles(dirty)}};
}

}  // namespace

Json::Object surface_metadata(const OsrHandler& osr, std::span<const Rect> dirty,
                              std::string_view kind) {
  const auto& layout = osr.layout();
  return metadata({COOP_CEF_SIDECAR_PROTOCOL_VERSION, {}, 0,
                   static_cast<std::uint32_t>(layout.slot.width),
                   static_cast<std::uint32_t>(layout.slot.height), 0,
                   osr.generation(), layout.frame_generation}, layout, dirty, kind);
}

Json::Object surface_metadata(const DxgiFrame& frame) {
  auto data = metadata(frame.texture.header, frame.layout, frame.layout.dirty_rects, "dxgi");
  data["sharedHandle"] = std::to_string(frame.texture.handle);
  data["luidLow"] = double(frame.texture.luid_low);
  data["luidHigh"] = frame.texture.luid_high;
  data["fenceValue"] = std::to_string(frame.fence_value);
  data["keyedMutexSequence"] = std::to_string(frame.texture.keyed_mutex_sequence);
  return data;
}

Json::Object surface_metadata(const DmaBufFrame& frame) {
  const auto& first = frame.planes.front().texture;
  auto data = metadata(first.header, frame.layout, frame.layout.dirty_rects, "dma-buf");
  data["drmFourcc"] = double(first.fourcc);
  data["modifier"] = std::to_string(first.modifier);
  data["placeBelowRevision"] = double(first.place_below_revision);
  Array planes;
  for (const auto& plane : frame.planes) {
    const auto& p = plane.texture;
    planes.emplace_back(Object{{"fd", p.fd}, {"stride", double(p.stride)},
                               {"offset", double(p.offset)}, {"planeIndex", int(p.plane_index)}});
  }
  data["planes"] = std::move(planes);
  return data;
}

namespace {

#ifndef COOP_WITH_CEF
Object frame_event(Object data, const std::string& target, const std::string& session) {
  data["targetId"] = target;
  Object message{{"method", kSurfaceFrameEvent}, {"params", std::move(data)}};
  if (!session.empty()) message["sessionId"] = session;
  return message;
}

Object protocol_frame(const OsrHandler& osr, std::uint64_t id) {
  const auto& slot = osr.layout().slot;
  const std::array dirty{Rect{0, 0, slot.width, slot.height}};
  // Exercise the descriptor ABI without publishing a synthetic token as a GPU handle.
#ifdef _WIN32
  auto frame = osr.export_dxgi(osr.revision(), id, id, dirty, 0, 0, id);
#elif defined(__linux__)
  constexpr std::uint32_t argb8888 = 0x34325241;
  const std::array planes{Plane{0, static_cast<std::uint32_t>(slot.width) * 4, 0}};
  auto frame = osr.export_dma_buf(osr.revision(), argb8888, 0, planes, dirty);
#endif
#if defined(_WIN32) || defined(__linux__)
  if (!frame) throw InvalidParams{};
  auto data = surface_metadata(*frame);
#else
  auto data = surface_metadata(osr, dirty, "software");
#endif
  data["synthetic"] = true;
  data["frameId"] = double(id);
  return data;
}
#endif

using Output = PipeOutput;

struct CdpError {
  int code;
  const char* message;
};

struct Tab {
  explicit Tab(std::uint64_t generation) : osr(generation) {
    constexpr Rect initial{0, 0, 800, 600};
    if (!osr.resize(initial, initial, 1000)) throw InvalidParams{};
  }
  std::string url = "about:blank";
  double x = 0, y = 0;
  bool page_enabled = false;
  OsrHandler osr;
#ifdef COOP_WITH_CEF
  std::unique_ptr<SdkBrowser> browser;
#else
  std::uint64_t frame_id = 0;
#endif
};

#ifndef COOP_WITH_CEF
std::string_view trim(std::string_view s) {
  constexpr auto whitespace = " \r\n\t";
  const auto start = s.find_first_not_of(whitespace);
  if (start == s.npos) return {};
  return s.substr(start, s.find_last_not_of(whitespace) - start + 1);
}

Json remote_value(const Json& value) {
  const auto type = value.as<double>() ? "number" : value.as<bool>() ? "boolean" :
                    value.as<std::string>() ? "string" : "object";
  Object result{{"type", type}, {"value", value}};
  if (value.as<std::nullptr_t>()) result["subtype"] = "null";
  return Object{{"result", result}};
}

// Protocol-only builds interpret the host's state-transfer expressions without executing JS.
Json evaluate(Tab& tab, std::string_view expression) {
  auto code = trim(expression);
  if (code.ends_with(';')) code = trim(code.substr(0, code.size() - 1));
  if (code.starts_with("window.")) code.remove_prefix(7);
  if (code == "location.href" || code == "document.URL") return remote_value(tab.url);
  if (code == "scrollX" || code == "pageXOffset") return remote_value(tab.x);
  if (code == "scrollY" || code == "pageYOffset") return remote_value(tab.y);
  if (code == "devicePixelRatio") {
    auto scale = tab.osr.layout().scale_factor_milli;
    return remote_value(scale ? scale / 1000.0 : 1.0);
  }
  if (code == "innerWidth" || code == "innerHeight") {
    const auto slot = tab.osr.layout().slot;
    return remote_value(code == "innerWidth" ? slot.width : slot.height);
  }
  if (code.starts_with("scrollTo(") && code.ends_with(')')) {
    auto args = Json::parse("[" + std::string(code.substr(9, code.size() - 10)) + "]");
    auto pair = args ? args->as<Array>() : nullptr;
    if (!pair || pair->size() != 2 || !pair->at(0).as<double>() || !pair->at(1).as<double>())
      throw InvalidParams{};
    tab.x = *pair->at(0).as<double>();
    tab.y = *pair->at(1).as<double>();
    return Object{{"result", Object{{"type", "undefined"}}}};
  }
  if (code == "[window.scrollX, window.scrollY]" || code == "[scrollX, scrollY]")
    return remote_value(Array{tab.x, tab.y});
  if (auto literal = Json::parse(code)) return remote_value(*literal);
  const auto op = code.find_first_of("+-*/", 1);
  if (op != code.npos) {
    auto a = Json::parse(code.substr(0, op));
    auto b = Json::parse(code.substr(op + 1));
    if (a && b && a->as<double>() && b->as<double>()) {
      const auto x = *a->as<double>(), y = *b->as<double>();
      double result = code[op] == '+' ? x + y : code[op] == '-' ? x - y :
                      code[op] == '*' ? x * y : x / y;
      if (std::isfinite(result)) return remote_value(result);
    }
  }
  throw CdpError{-32000, "Unsupported expression in standalone protocol mode"};
}

Json version() {
  std::string product = "CoopSidecar/" COOP_VERSION;
  constexpr auto mode = "standalone-protocol-fallback";
  return Object{{"product", product}, {"protocolVersion", "1.3"}, {"userAgent", product},
                {"revision", COOP_VERSION}, {"jsVersion", "protocol-only"}, {"cefMode", mode}};
}
#endif

using CookieKey = std::tuple<std::string, std::string, std::string>;

#ifndef COOP_WITH_CEF
CookieKey cookie_key(const Json& cookie) {
  const auto& name = cookie.text("name");
  cookie.text("value");
  std::string domain;
  if (cookie.find("domain")) domain = cookie.text("domain");
  else {
    const auto& url = cookie.text("url");
    auto pos = url.find("://");
    if (pos == url.npos) throw InvalidParams{};
    domain = url.substr(pos + 3, url.find_first_of(":/?#", pos + 3) - (pos + 3));
  }
  if (name.empty() || domain.empty()) throw InvalidParams{};
  return {name, domain, cookie.find("path") ? cookie.text("path") : "/"};
}

#endif

class Connection {
  std::shared_ptr<Output> output;
  std::uint64_t sequence = 0;
  std::map<std::string, Tab> tabs;
  std::map<std::string, std::string> sessions;
  std::map<CookieKey, Json> cookies;
  std::string current;
  std::optional<Object> event;
  std::optional<Object> surface;

  std::string create(const std::string& url) {
    auto target = "target-" + std::to_string(++sequence);
    Tab tab(sequence);
    tab.url = url.empty() ? "about:blank" : url;
#ifdef COOP_WITH_CEF
    tab.browser = SdkBrowser::create(tab.url, tab.osr,
        [sink = std::weak_ptr(output), target](Object message) {
          auto writer = sink.lock();
          if (!writer) return false;
          if (auto method = message.find("method"); method != message.end() &&
              method->second.as<std::string>() && method->second.as<std::string>()->starts_with("Coop."))
            if (auto params = std::get_if<Object>(&message.at("params").value))
              (*params)["targetId"] = target;
          return writer->send(std::move(message));
        });
    if (!tab.browser) throw CdpError{-32000, "CEF browser creation failed"};
#endif
    tabs.emplace(target, std::move(tab));
    current = target;
    return current;
  }

  std::optional<Json> dispatch(const std::string& method, const Json& params,
                               const std::string& session, [[maybe_unused]] const Json& request_id) {
    if (!session.empty() && !sessions.contains(session))
      throw CdpError{-32001, "Session not found"};
#ifndef COOP_WITH_CEF
    if (method == "Browser.getVersion") return version();
#endif
    if (method == "Target.createTarget") return Object{{"targetId", create(params.text("url"))}};
    if (method == "Target.attachToTarget") {
      const auto& id = params.text("targetId");
      if (!tabs.contains(id)) throw CdpError{-32000, "Target not found"};
      current = id;
      auto key = "session-" + std::to_string(++sequence);
      sessions.emplace(key, id);
      return Object{{"sessionId", key}};
    }
    if (method == "Target.getTargets") {
      Array targets;
      for (const auto& [id, tab] : tabs) {
        bool attached = std::any_of(sessions.begin(), sessions.end(),
                                    [&](const auto& item) { return item.second == id; });
        targets.emplace_back(Object{{"targetId", id}, {"type", "page"}, {"url", tab.url},
                                    {"title", tab.url}, {"attached", attached}});
      }
      return Object{{"targetInfos", std::move(targets)}};
    }
    if (method == "Target.closeTarget") {
      const auto& target = params.text("targetId");
      if (!tabs.erase(target)) throw CdpError{-32000, "Target not found"};
      std::erase_if(sessions, [&](const auto& pair) { return pair.second == target; });
      if (current == target) current = tabs.empty() ? "" : tabs.begin()->first;
      return Object{{"success", true}};
    }
    if (method == "Target.detachFromTarget") {
      if (!sessions.erase(params.text("sessionId"))) throw CdpError{-32001, "Session not found"};
      return Object{};
    }
#ifndef COOP_WITH_CEF
    if (method == "Network.setCookies") {
      const auto list = params.find("cookies");
      if (!list || !list->as<Array>()) throw InvalidParams{};
      std::map<CookieKey, Json> updates;
      for (const auto& cookie : *list->as<Array>()) updates[cookie_key(cookie)] = cookie;
      for (auto& [key, cookie] : updates) cookies.insert_or_assign(key, std::move(cookie));
      return Object{};
    }
    if (method == "Network.getAllCookies") {
      Array list;
      for (const auto& item : cookies) list.push_back(item.second);
      return Object{{"cookies", std::move(list)}};
    }
#endif
    if (current.empty()) create("about:blank");
    const auto& target = session.empty() ? current : sessions.at(session);
    auto& tab = tabs.at(target);
    auto refresh = [&] {
#ifdef COOP_WITH_CEF
      tab.browser->refresh(tab.osr, session);
#else
      surface = frame_event(protocol_frame(tab.osr, ++tab.frame_id), target, session);
#endif
    };
#ifdef COOP_WITH_CEF
    if (method == "Page.navigate") tab.url = params.text("url");
    if (!method.starts_with("Coop.") || method == "Coop.setRenderMode" ||
        method == "Coop.setVisibility" || method.starts_with("Coop.ime")) {
      if (tab.browser->command(method, params, session, request_id)) return std::nullopt;
      return Object{};
    }
#else
    if (method == "Page.enable" || method == "Page.disable") {
      tab.page_enabled = method == "Page.enable";
      return Object{};
    }
    if (method == "Page.navigate") {
      const auto& url = params.text("url");
      if (url.empty()) throw InvalidParams{};
      tab.url = url;
      tab.x = tab.y = 0;
      refresh();
      const auto loader = "loader-" + std::to_string(++sequence);
      if (tab.page_enabled) {
        Object frame{{"id", target}, {"loaderId", loader}, {"url", url},
                     {"securityOrigin", ""}, {"mimeType", "text/html"}};
        event = Object{{"method", "Page.frameNavigated"},
                       {"params", Object{{"frame", frame}, {"type", "Navigation"}}}};
      }
      return Object{{"frameId", target}, {"loaderId", loader}};
    }
    if (method == "Runtime.evaluate") return evaluate(tab, params.text("expression"));
    if (method == "Accessibility.getFullAXTree") {
      Object root{{"nodeId", "1"}, {"ignored", false}, {"frameId", target},
                  {"role", Object{{"type", "role"}, {"value", "RootWebArea"}}},
                  {"name", Object{{"type", "string"}, {"value", tab.url}}},
                  {"childIds", Array{}}};
      return Object{{"nodes", Array{root}}};
    }
#endif
    if (method == "Coop.setVisibility") {
      const auto* vis = params.find("visible");
      if (!vis || !vis->as<bool>()) throw InvalidParams{};
      if (const auto* fps = params.find("frameRate")) {
        const auto* rate = fps->as<double>();
        if (!rate || !std::isfinite(*rate) || *rate != std::trunc(*rate) ||
            *rate < 1.0 || *rate > 240.0) throw InvalidParams{};
      }
      return Object{};
    }
    if (method == "Coop.requestFrame") {
      refresh();
      return Object{};
    }
    if (method == "Emulation.setDeviceMetricsOverride" || method == "Coop.setSurfaceConfig" ||
        method == "Coop.resize") {
      auto dimension = [&](const char* key) {
        double v = params.number(key);
        if (v <= 0 || v > 10000000 || v != std::trunc(v)) throw InvalidParams{};
        return static_cast<int>(v);
      };
      const Rect slot{0, 0, dimension(params.find("pixelWidth") ? "pixelWidth" : "width"),
                      dimension(params.find("pixelHeight") ? "pixelHeight" : "height")};
      double generation = 0;
      for (auto key : {"frameGeneration", "layoutRevision"}) {
        if (!params.find(key)) continue;
        generation = params.number(key);
        if (generation < 1 || generation > 9007199254740991.0 ||
            generation != std::trunc(generation)) throw InvalidParams{};
        break;
      }
      double milli = tab.osr.layout().scale_factor_milli;
      if (params.find("scaleFactor")) {
        milli = std::round(params.number("scaleFactor") * 1000);
      } else if (params.find("scaleFactorMilli")) {
        milli = params.number("scaleFactorMilli");
        if (milli != std::trunc(milli)) throw InvalidParams{};
      } else if (method == "Emulation.setDeviceMetricsOverride" || params.find("deviceScaleFactor")) {
        const auto scale = params.number("deviceScaleFactor");
        milli = scale == 0 ? 1000 : std::round(scale * 1000);
      }
      if (milli < 1 || milli > UINT32_MAX ||
          !tab.osr.resize(slot, slot, static_cast<std::uint32_t>(milli), {}, false,
                          static_cast<std::uint64_t>(generation)))
        throw InvalidParams{};
      refresh();
      return Object{};
    }
    throw CdpError{-32601, "Method not found"};
  }

  bool respond(const Json& request) {
    Object response;
    const auto id = request.find("id");
    response["id"] = id ? *id : Json{};
    try {
      if (!id || !id->as<double>() || std::trunc(*id->as<double>()) != *id->as<double>() ||
          std::abs(*id->as<double>()) > 9007199254740991.0)
        throw CdpError{-32600, "Invalid request id"};
      std::string session;
      if (request.find("sessionId")) {
        session = request.text("sessionId");
        if (session.empty()) throw InvalidParams{};
        response["sessionId"] = session;
      }
      const Json empty = Object{};
      const auto params = request.find("params");
      if (params && !params->as<Object>()) throw InvalidParams{};
      auto result = dispatch(request.text("method"), params ? *params : empty, session, *id);
      if (!result) return true;
      response["result"] = std::move(*result);
      if (event && !session.empty()) (*event)["sessionId"] = session;
    } catch (const InvalidParams&) {
      response["error"] = Object{{"code", -32602}, {"message", "Invalid parameters"}};
    } catch (const CdpError& e) {
      response["error"] = Object{{"code", e.code}, {"message", e.message}};
    }
    if (!output->send(response) || (event && !output->send(*event)) ||
        (surface && !output->send(*surface))) return false;
    event.reset();
    surface.reset();
    return true;
  }

 public:
  explicit Connection(std::uintptr_t handle) : output(std::make_shared<Output>(handle)) {}
  void finish(std::chrono::milliseconds timeout = std::chrono::milliseconds(1500)) noexcept {
    output->finish(timeout);
  }
  bool failed() const { return output->failed(); }

  static bool receive(void* context, std::string_view message) {
    auto request = Json::parse(message);
    if (!request) return false;
    return static_cast<Connection*>(context)->respond(*request);
  }
};

}  // namespace

int run_pipe(std::uintptr_t input, std::uintptr_t output,
             std::optional<std::uintptr_t> control) noexcept try {
  Connection connection(output);
  CdpPipeFramer framer;
  std::array<char, 16384> buffer;
#ifdef _WIN32
  Win32ControlWatcher watcher(control);
#endif
  for (;;) {
#ifdef _WIN32
    if (watcher.control_closed()) {
      connection.finish(std::chrono::milliseconds(100));
      return 0;
    }
    DWORD n = 0;
    if (!ReadFile(reinterpret_cast<HANDLE>(input), buffer.data(),
                  static_cast<DWORD>(buffer.size()), &n, nullptr)) {
      if (watcher.control_closed()) {
        connection.finish(std::chrono::milliseconds(100));
        return 0;
      }
      if (GetLastError() != ERROR_BROKEN_PIPE) {
        connection.finish(std::chrono::milliseconds(100));
        return 3;
      }
      n = 0;
    }
#else
    if (control) {
      pollfd pipes[]{{static_cast<int>(input), POLLIN, 0}, {static_cast<int>(*control), POLLIN, 0}};
      if (poll(pipes, 2, -1) < 0) {
        if (errno == EINTR) continue;
        return 3;
      }
      if (pipes[1].revents) {
        const auto n = read(pipes[1].fd, buffer.data(), buffer.size());
        if (!n || (n < 0 && errno != EINTR)) {
          connection.finish(std::chrono::milliseconds(100));
          return 0;
        }
      }
      if (!pipes[0].revents) continue;
    }
    const auto n = read(static_cast<int>(input), buffer.data(), buffer.size());
    if (n < 0 && errno == EINTR) continue;
    if (n < 0) return 3;
#endif
    if (!n) {
      connection.finish();
      return framer.finish() && !connection.failed() ? 0 : 4;
    }
    if (!framer.push({buffer.data(), static_cast<std::size_t>(n)}, &connection,
                     Connection::receive)) {
      connection.finish(std::chrono::milliseconds(100));
      return 4;
    }
  }
} catch (...) {
  return 3;
}

}  // namespace coop::cef
