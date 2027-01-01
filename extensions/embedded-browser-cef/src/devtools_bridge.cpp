#include "surface.h"
#include "frame_export.h"
#include "ime_bridge.h"
#include "paint_size.h"
#include "include/cef_client.h"
#include "include/cef_task.h"
#include "include/cef_devtools_message_observer.h"

#include <algorithm>
#include <array>
#include <atomic>
#include <cmath>
#include <cstdlib>
#include <cstdio>
#include <future>
#include <optional>
#include <semaphore>

namespace coop::cef {
namespace {
using Object = Json::Object;

constexpr cef_color_t kDarkBackground = CefColorSetARGB(255, 24, 24, 27);
constexpr cef_color_t kLightBackground = CefColorSetARGB(255, 248, 248, 249);
std::atomic<cef_color_t> g_default_background{kDarkBackground};

std::optional<cef_color_t> parse_override_background(const Json& params) noexcept {
  const auto* color = params.find("color");
  if (!color || !color->as<Object>()) return std::nullopt;
  const auto* r = color->find("r");
  const auto* g = color->find("g");
  const auto* b = color->find("b");
  if (!r || !g || !b || !r->as<double>() || !g->as<double>() || !b->as<double>())
    return std::nullopt;
  auto clamp_u8 = [](double v) -> uint8_t {
    if (!std::isfinite(v)) return 0;
    return static_cast<uint8_t>(std::clamp(std::lround(v), 0L, 255L));
  };
  uint8_t alpha = 255;
  if (const auto* a = color->find("a"); a && a->as<double>() && std::isfinite(*a->as<double>())) {
    alpha = *a->as<double>() <= 0.0 ? 0 : 255;
  }
  return CefColorSetARGB(alpha, clamp_u8(*r->as<double>()),
                         clamp_u8(*g->as<double>()), clamp_u8(*b->as<double>()));
}

std::optional<bool> parse_prefers_dark(const Json& params) noexcept {
  const auto* features = params.find("features");
  const auto* list = features ? features->as<Json::Array>() : nullptr;
  if (!list) return std::nullopt;
  for (const auto& item : *list) {
    const auto* name = item.find("name");
    const auto* value = item.find("value");
    if (!name || !value || !name->as<std::string>() || !value->as<std::string>()) continue;
    if (*name->as<std::string>() == "prefers-color-scheme") {
      if (*value->as<std::string>() == "dark") return true;
      if (*value->as<std::string>() == "light") return false;
    }
  }
  return std::nullopt;
}

class Task final : public CefTask {
 public:
  explicit Task(std::function<void()> work) : work_(std::move(work)) {}
  void Execute() noexcept override try { work_(); }
  catch (...) { /* Never unwind into CEF from an asynchronous callback. */ }
 private:
  std::function<void()> work_;
  IMPLEMENT_REFCOUNTING(Task);
};

// The pipe thread waits only for the UI operation, never for an asynchronous CDP reply.
template<class F>
auto on_ui(F operation) {
  using Work = std::packaged_task<std::invoke_result_t<F>()>;
  auto work = std::make_shared<Work>(std::move(operation));
  auto done = work->get_future();
  if (!CefPostTask(TID_UI, new Task([work] { (*work)(); })) ||
      done.wait_for(std::chrono::seconds(5)) != std::future_status::ready)
    throw InvalidParams{};
  return done.get();
}

class Client final : public CefClient, public CefLifeSpanHandler, public CefLoadHandler,
                     public CefRenderHandler,
                     public CefDevToolsMessageObserver {
 public:
  Client(const OsrHandler& initial, SdkBrowser::Notify notify)
      : background_color_(g_default_background.load(std::memory_order_relaxed)),
        osr_(initial), notify_(std::move(notify)) {}

  CefRefPtr<CefRenderHandler> GetRenderHandler() noexcept override try { return this; } catch (...) { return nullptr; }
  CefRefPtr<CefLifeSpanHandler> GetLifeSpanHandler() noexcept override try { return this; } catch (...) { return nullptr; }

  CefRefPtr<CefLoadHandler> GetLoadHandler() noexcept override { return this; }
  void OnLoadStart(CefRefPtr<CefBrowser> browser, CefRefPtr<CefFrame> frame,
                   TransitionType) noexcept override try {
    if (!stopping_ && browser_ && browser_->IsSame(browser) && frame && frame->IsMain())
      browser_->GetHost()->SetZoomLevel(zoom_level_);
  } catch (...) {
    std::fputs("Failed to restore CEF zoom on navigation\n", stderr);
  }

  bool open(const std::string& url, bool software) {
    if (stopping_) return false;
    CefWindowInfo window;
    window.SetAsWindowless(kNullWindowHandle);
    window.shared_texture_enabled = !software;
    CefBrowserSettings settings;
    settings.background_color = background_color_;
    if (frame_rate_ > 0) settings.windowless_frame_rate = frame_rate_;
    auto next = CefBrowserHost::CreateBrowserSync(window, this, url, settings, nullptr, nullptr);
    if (!next) return false;
    auto previous = browser_;
    registration_ = nullptr;
    browser_ = next;
    software_ = software;
#ifdef _WIN32
    if (software_) exporter_.release_gpu_resources();
#endif
    auto host = next->GetHost();
    registration_ = host->AddDevToolsMessageObserver(this);
    host->SetAudioMuted(muted_);
    host->SetZoomLevel(zoom_level_);
    if (hidden_) host->WasHidden(true);
    else host->SetFocus(true);
    if (previous) {
      previous->GetHost()->CloseBrowser(true);
      cancel_pending();
      for (const auto& [name, params] : enabled_) send(name, params, session_, Json{});
      if (last_bg_override_)
        send("Emulation.setDefaultBackgroundColorOverride", *last_bg_override_, session_, Json{});
      if (last_emulated_media_)
        send("Emulation.setEmulatedMedia", *last_emulated_media_, session_, Json{});
    }
    return true;
  }

  void close() noexcept {
    try {
      if (stopping_) return;
      stopping_ = true;
      registration_ = nullptr;
      if (browser_) browser_->GetHost()->CloseBrowser(true);
      else if (!live_) signal_closed();
    } catch (...) {
      signal_closed();
    }
  }

  void OnAfterCreated(CefRefPtr<CefBrowser> browser) noexcept override try {
    ++live_;
    if (browser && (browser->IsPopup() || stopping_)) browser->GetHost()->CloseBrowser(true);
  } catch (...) {}

  void OnBeforeClose(CefRefPtr<CefBrowser> browser) noexcept override try {
    if (browser_ && browser && browser_->IsSame(browser)) {
      registration_ = nullptr;
      browser_ = nullptr;
      cancel_pending();
    }
    if (live_ > 0) --live_;
    if (live_ == 0 && stopping_) signal_closed();
  } catch (...) {
    if (stopping_) signal_closed();
  }

  void refresh(const OsrHandler& osr, const std::string& session) {
    if (!browser_) throw InvalidParams{};
    session_ = session;
    auto host = browser_->GetHost();
    if (osr.revision() != osr_.revision()) {
      const auto& old = osr_.layout();
      const auto& next = osr.layout();
      const bool same_view = view_revision_ == osr_.revision() &&
          old.slot.width == next.slot.width && old.slot.height == next.slot.height &&
          old.scale_factor_milli == next.scale_factor_milli;
      osr_ = osr;
      if (same_view) view_revision_ = osr_.revision();
      else {
        host->NotifyScreenInfoChanged();
        host->WasResized();
      }
    }
    if (!hidden_) host->Invalidate(PET_VIEW);
  }

  void GetViewRect(CefRefPtr<CefBrowser>, CefRect& rect) noexcept override try {
    view_revision_ = osr_.revision();
    rect = view_rect();
  } catch (...) {
    rect = CefRect(0, 0, 1, 1);
  }

  bool GetScreenInfo(CefRefPtr<CefBrowser>, CefScreenInfo& info) noexcept override try {
    info.device_scale_factor = float(osr_.layout().scale_factor_milli) / 1000.0f;
    info.rect = info.available_rect = view_rect();
    return true;
  } catch (...) {
    return false;
  }

  void OnPaint(CefRefPtr<CefBrowser> browser, PaintElementType type, const RectList& dirty,
               const void* pixels, int width, int height) noexcept override try {
    if (!pixels || type != PET_VIEW || !matches(browser, width, height)) return;
#ifdef _WIN32
    exporter_.software(osr_, damage(dirty), pixels, width, height,
                       [this](Object data, PendingFrame frame) {
                         return publish(std::move(data), std::move(frame));
                       });
#else
    (void)pixels;
    publish(surface_metadata(osr_, damage(dirty), "software"));
#endif
  } catch (...) {}

  void OnAcceleratedPaint(CefRefPtr<CefBrowser> browser, PaintElementType type,
                          const RectList& dirty, const CefAcceleratedPaintInfo& info) noexcept override try {
    auto visible = info.extra.visible_rect;
    if (type != PET_VIEW || software_ || !matches(browser, visible.width, visible.height)) return;
#ifdef _WIN32
    const auto result = exporter_.accelerated(
        osr_, damage(dirty), info.shared_texture_handle, visible.x, visible.y,
        [this](Object data, PendingFrame frame) {
          return publish(std::move(data), std::move(frame));
        });
#elif defined(__linux__)
    if (info.plane_count < 1 || info.plane_count > 4) return;
    std::array<Plane, 4> planes{};
    for (int i = 0; i < info.plane_count; ++i) {
      const auto& source = info.planes[i];
      if (source.offset > UINT32_MAX) return;
      planes[i] = {source.fd, source.stride, static_cast<std::uint32_t>(source.offset)};
    }
    std::uint32_t fourcc;
    switch (info.format) {
      case CEF_COLOR_TYPE_BGRA_8888: fourcc = 0x34325241; break;
      case CEF_COLOR_TYPE_RGBA_8888: fourcc = 0x34324241; break;
      default: return;
    }
    auto frame = osr_.export_dma_buf(osr_.revision(), fourcc, info.modifier,
                                     std::span(planes).first(info.plane_count), damage(dirty));
    const auto result = frame && transmit_dmabuf_planes(*frame)
        ? frame_delivery(publish(surface_metadata(*frame)))
        : AcceleratedResult::ExportFailed;
#endif
    if (requires_software_fallback(result)) fallback();
  } catch (...) { fallback(); }

  void OnImeCompositionRangeChanged(CefRefPtr<CefBrowser> browser, const CefRange& selected,
                                     const RectList& bounds) noexcept override try {
    if (!stopping_ && browser && browser_ && browser_->IsSame(browser))
      event("Coop.imeCompositionRangeChanged", ime_range(selected, bounds, cursor_));
  } catch (...) {}

  bool command(const std::string& method, const Json& params, const std::string& session,
               const Json& id) {
    if (!browser_) throw InvalidParams{};
    session_ = session;
    if (method == "Coop.setRenderMode") {
      auto& mode = params.text("mode");
      if (mode != "software" && mode != "gpu" && mode != "accelerated" && mode != "hardware")
        throw InvalidParams{};
      if (!switch_mode(mode == "software")) throw InvalidParams{};
    } else if (method == "Coop.setZoomFactor") {
      zoom_level_ = std::log(zoom_factor(params)) / std::log(1.2);
      browser_->GetHost()->SetZoomLevel(zoom_level_);
    } else if (method == "Coop.setAudioMuted") {
      const auto* muted = params.find("muted");
      if (!muted || !muted->as<bool>()) throw InvalidParams{};
      muted_ = *muted->as<bool>();
      browser_->GetHost()->SetAudioMuted(muted_);
    } else if (method == "Coop.setVisibility") {
      const auto* vis = params.find("visible");
      if (!vis || !vis->as<bool>()) throw InvalidParams{};
      auto host = browser_->GetHost();
      if (const auto* fps = params.find("frameRate")) {
        const auto* rate = fps->as<double>();
        if (!rate || !std::isfinite(*rate) || *rate != std::trunc(*rate) ||
            *rate < 1.0 || *rate > 240.0) throw InvalidParams{};
        if (frame_rate_ != static_cast<int>(*rate)) {
          frame_rate_ = static_cast<int>(*rate);
          host->SetWindowlessFrameRate(frame_rate_);
        }
      }
      const bool visible = *vis->as<bool>();
      hidden_ = !visible;
#ifdef _WIN32
      if (hidden_) exporter_.release_gpu_resources();
#endif
      host->WasHidden(hidden_);
      host->SetFocus(visible);
      if (visible) host->Invalidate(PET_VIEW);
    } else if (method.starts_with("Coop.ime")) {
      ime_command(browser_->GetHost(), method, params, cursor_);
    } else {
      if (!send(method, params, session, id)) throw InvalidParams{};
      if (method.ends_with(".enable")) enabled_[method] = params;
      if (method.ends_with(".disable")) enabled_.erase(method.substr(0, method.size() - 7) + "enable");
      if (method == "Emulation.setDefaultBackgroundColorOverride") {
        if (auto color = parse_override_background(params)) {
          last_bg_override_ = std::make_unique<Json>(params);
          background_color_ = *color;
          g_default_background.store(*color, std::memory_order_relaxed);
        } else if (!params.find("color")) {
          last_bg_override_.reset();
        }
      } else if (method == "Emulation.setEmulatedMedia") {
        last_emulated_media_ = std::make_unique<Json>(params);
        if (auto dark = parse_prefers_dark(params)) {
          const auto fallback_bg = *dark ? kDarkBackground : kLightBackground;
          if (!last_bg_override_) background_color_ = fallback_bg;
          g_default_background.store(fallback_bg, std::memory_order_relaxed);
        }
      }
      return true;
    }
    return false;
  }

  bool OnDevToolsMessage(CefRefPtr<CefBrowser> browser, const void* bytes, size_t size) noexcept override try {
    if (!bytes || !size || !browser || stopping_ || !browser_ || !browser_->IsSame(browser)) return true;
    auto parsed = Json::parse({static_cast<const char*>(bytes), size});
    auto* object = parsed ? parsed->as<Object>() : nullptr;
    if (!object) return true;
    auto& message = *object;
    std::string session = session_;
    if (parsed->find("id")) {
      auto item = pending_.extract(int(parsed->number("id")));
      if (!item || item.mapped().id.as<std::nullptr_t>()) return true;
      if (item.mapped().version && message.contains("result"))
        if (auto result = message.at("result").as<Object>())
          (*result)["cefMode"] = "cef-osr-sdk";
      session = std::move(item.mapped().session);
      message["id"] = std::move(item.mapped().id);
    }
    if (!session.empty()) message["sessionId"] = session;
    notify_(std::move(message), {});
    return true;
  } catch (...) { return true; }

  std::binary_semaphore closed{0};

 private:
  bool send(const std::string& method, const Json& params, const std::string& session,
            const Json& id) {
    if (pending_.size() >= 128) return false;
    if (sequence_ == INT32_MAX) sequence_ = 0;
    int key = ++sequence_;
    auto bytes = Json(Object{{"method", method}, {"params", params}, {"id", key}}).dump();
    pending_.emplace(key, Request{session, id, method == "Browser.getVersion"});
    if (browser_->GetHost()->SendDevToolsMessage(bytes.data(), bytes.size())) return true;
    pending_.erase(key);
    return false;
  }

  void cancel_pending() noexcept {
    for (const auto& [_, request] : pending_) try {
      if (request.id.as<std::nullptr_t>()) continue;
      Object reply{{"id", request.id}, {"error", Object{{"code", -32000},
                    {"message", "Browser replaced or closed"}}}};
      if (!request.session.empty()) reply["sessionId"] = request.session;
      notify_(std::move(reply), {});
    } catch (...) { break; }
    pending_.clear();
  }

  bool switch_mode(bool software) {
    if (software_ == software) return true;
    auto frame = browser_->GetMainFrame();
    auto url = frame ? frame->GetURL().ToString() : "";
    return open(url.empty() ? "about:blank" : url, software);
  }

  void fallback() noexcept try {
    if (hidden_ || fallback_pending_ || stopping_ || software_) return;
    fallback_pending_ = CefPostTask(TID_UI, new Task([self = CefRefPtr<Client>(this)] {
      self->fallback_pending_ = false;
      if (!self->hidden_ && !self->stopping_ && self->browser_) self->switch_mode(true);
    }));
  } catch (...) { fallback_pending_ = false; }

  bool event(const char* method, Object params, PendingFrame frame = {}) {
    Object message{{"method", method}, {"params", std::move(params)}};
    if (!session_.empty()) message["sessionId"] = session_;
    return notify_(std::move(message), std::move(frame));
  }

  bool publish(Object data, PendingFrame frame = {}) {
    if (hidden_ || stopping_) return false;
    data["frameId"] = double(++frame_id_);
    data["synthetic"] = false;
    return event(kSurfaceFrameEvent, std::move(data), std::move(frame));
  }

  CefRect view_rect() const {
    const auto& layout = osr_.layout();
    return CefRect(0, 0, view_dip(layout.slot.width, layout.scale_factor_milli),
                   view_dip(layout.slot.height, layout.scale_factor_milli));
  }

  bool matches(CefRefPtr<CefBrowser> browser, int width, int height) {
    const auto& layout = osr_.layout();
    if (hidden_ || !browser || !browser_ || !browser_->IsSame(browser) || stopping_ || fallback_pending_) return false;
    const auto revision = osr_.revision();
    if (view_revision_ == revision &&
        paint_covers(layout.slot.width, width, layout.scale_factor_milli) &&
        paint_covers(layout.slot.height, height, layout.scale_factor_milli)) {
      painted_ = revision;
      return true;
    }
    // Chromium can coalesce rapid scale changes and paint only the previous size.
    if (painted_ != revision && retried_ != revision) {
      retried_ = revision;
      CefPostDelayedTask(TID_UI, new Task([self = CefRefPtr<Client>(this), browser, revision] {
        if (self->hidden_ || self->stopping_ || !self->browser_ || !self->browser_->IsSame(browser) ||
            self->osr_.revision() != revision || self->painted_ == revision) return;
        auto host = browser->GetHost();
        host->NotifyScreenInfoChanged();
        host->WasResized();
        host->Invalidate(PET_VIEW);
      }), 8);
    }
    return false;
  }

  static std::vector<Rect> damage(const RectList& rects) {
    std::vector<Rect> result;
    for (const auto& r : rects) result.push_back({r.x, r.y, r.width, r.height});
    return result;
  }

  void signal_closed() noexcept {
    if (!closed_released_.test_and_set(std::memory_order_acq_rel)) {
      closed.release();
    }
  }

  struct Request { std::string session; Json id; bool version; };
  std::map<int, Request> pending_;
  std::map<std::string, Json> enabled_;
  std::unique_ptr<Json> last_bg_override_;
  std::unique_ptr<Json> last_emulated_media_;
  int sequence_ = 0, live_ = 0, frame_rate_ = 60;
  bool stopping_ = false, software_ = false, fallback_pending_ = false, hidden_ = true, muted_ = false;
  double zoom_level_ = 0.0;
  unsigned cursor_ = 0;
  std::uint64_t view_revision_ = 0, frame_id_ = 0, painted_ = 0, retried_ = 0;
  cef_color_t background_color_ = kDarkBackground;
  OsrHandler osr_;
  SdkBrowser::Notify notify_;
  std::string session_;
  std::atomic_flag closed_released_{};
  CefRefPtr<CefBrowser> browser_;
  CefRefPtr<CefRegistration> registration_;
#ifdef _WIN32
  FrameExport exporter_;
#endif
  IMPLEMENT_REFCOUNTING(Client);
};

class WindowlessBrowser final : public SdkBrowser {
 public:
  explicit WindowlessBrowser(Client* client) : client_(client) {}
  ~WindowlessBrowser() noexcept override {
    try {
      // This owner lives on the pipe thread. Queue behind any timed-out create task.
      if (!CefCurrentlyOn(TID_UI) && CefPostTask(TID_UI, new Task([client = client_] { client->close(); })) &&
          client_->closed.try_acquire_for(std::chrono::seconds(8))) return;
    } catch (...) {}
    // CefShutdown with a still-live browser corrupts CEF teardown.
    std::_Exit(6);
  }
  void refresh(const OsrHandler& osr, const std::string& session) override {
    on_ui([client = client_, osr, session] { client->refresh(osr, session); });
  }
  bool command(const std::string& method, const Json& params, const std::string& session,
               const Json& id) override {
    return on_ui([client = client_, method, params, session, id] {
      return client->command(method, params, session, id);
    });
  }
 private:
  CefRefPtr<Client> client_;
};
}  // namespace

std::unique_ptr<SdkBrowser> SdkBrowser::create(const std::string& url, const OsrHandler& osr,
                                               Notify notify) {
  CefRefPtr<Client> client = new Client(osr, std::move(notify));
  auto owner = std::make_unique<WindowlessBrowser>(client.get());
  const bool created = on_ui([client, url] { return client->open(url, current_gpu_channel().software); });
  if (!created) return {};
  return owner;
}
}  // namespace coop::cef
