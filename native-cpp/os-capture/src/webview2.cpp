#include "capture_internal.h"
#include <commctrl.h>
#include <shellapi.h>
#include <wrl/client.h>
#include <WebView2.h>
#include <algorithm>
#include <array>
#include <atomic>
#include <bit>
#include <charconv>
#include <climits>
#include <cmath>
#include <memory>
#include <string>
#include <type_traits>
#include <unordered_map>
#include <utility>

extern "C" int coop_surface_apply(void*, const wchar_t*, const wchar_t*, const wchar_t*,
    int, int, int, int, int, int, int) noexcept;
namespace {
void close_all_surfaces(bool release_pool = false) {
  coop_surface_apply(nullptr, nullptr, nullptr, nullptr, 0, 0, 0, 0, 0, release_pool ? 7 : 5, 0);
}
using Microsoft::WRL::ComPtr;
using EnvironmentHandler = ICoreWebView2CreateCoreWebView2EnvironmentCompletedHandler;
using ControllerHandler = ICoreWebView2CreateCoreWebView2ControllerCompletedHandler;
using ScriptHandler = ICoreWebView2AddScriptToExecuteOnDocumentCreatedCompletedHandler;
using ResourceHandler = ICoreWebView2WebResourceRequestedEventHandler;

#ifndef _MSC_VER
#include "webview2_evergreen.inc"
#endif

#include "webview2_env.inc"

struct FlagGuard {
  bool& flag;
  const bool previous;
  explicit FlagGuard(bool& f) noexcept : flag(f), previous(std::exchange(f, true)) {}
  ~FlagGuard() noexcept { flag = previous; }
};

#include "webview2_com.inc"

struct TaskString {
  LPWSTR value = nullptr;
  ~TaskString() { CoTaskMemFree(value); }
};

#include "webview2_drop.inc"
#include "webview2_snap.inc"

std::wstring format_zoom(double z) {
  char buf[32]{};
  auto [ptr, ec] = std::to_chars(buf, buf + sizeof(buf) - 1, z, std::chars_format::general, 6);
  if (ec != std::errc{}) return L"1";
  return std::wstring(buf, ptr);
}

#include "webview2_resource.inc"

struct Apartment {
  const DWORD thread = GetCurrentThreadId();
  const HRESULT status = CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);
  ~Apartment() {
    if (SUCCEEDED(status) && GetCurrentThreadId() == thread) CoUninitialize();
  }
};

constexpr std::wstring_view recovery_page = L"http://coop-code.localhost/offline-rescue.html";

struct Host : std::enable_shared_from_this<Host> {
  // Released last, even if a nested STA dispatch destroys the caller's handle.
  Apartment apartment;
  const DWORD thread = GetCurrentThreadId();
  ComPtr<ICoreWebView2Environment> environment;
  ComPtr<ICoreWebView2Environment5> exit_source;
  EventRegistrationToken exit_token{};
  ComPtr<ICoreWebView2Controller> controller, standby;
  std::shared_ptr<Creation<ICoreWebView2Controller>> warming;
  ComPtr<ICoreWebView2> view;
  std::wstring origin, pending_url, bootstrap_id, deferred_url;
  EventRegistrationToken resource_token{}, message_token{}, failure_token{}, permission_token{};
  EventRegistrationToken accelerator_token{}, context_menu_token{},
      navigation_token{}, navigation_start_token{}, new_window_token{}, zoom_token{};
  UINT64 navigation_id = 0;
  bool navigation_start_registered = false;
  bool offline_rescue = false, new_window_registered = false;
  unsigned registered = 0;
  bool accelerator_registered = false, context_menu_registered = false;
  bool navigation_registered = false, zoom_registered = false;
  uint64_t generation = 0;
  bool mounting = false, preparing = false, closing = false;
  bool maximized = false, minimized = false, hidden = false, idle_suspended = false;
  uint64_t suspend_epoch = 0;
  bool suspend_pending = false, suspend_confirmed = false;
  UINT suspend_delay_ms = 0;
  UINT_PTR suspend_timer = 0;
  void (*on_lifecycle)(const void*, int32_t) = nullptr;
  double last_zoom = 1.0;
  const void* context = nullptr;
  CoopWebMessageCb on_msg = nullptr;
  CoopProcessFailedCb on_failed = nullptr;
  HWND parking = nullptr, dispatcher = nullptr;
  std::atomic_bool destroying{false}, tombstone{false};
  ~Host() noexcept {
    try {
      if (exit_source) exit_source->remove_BrowserProcessExited(exit_token);
      warming.reset();
      if (standby) standby->Close();
    } catch (...) { OutputDebugStringW(L"WebView2 standby close failed"); }
    if (parking) DestroyWindow(parking);
  }
  bool busy() const noexcept {
    return preparing || mounting || closing || (warming && warming->delivering);
  }
  const void* assets = nullptr;
  CoopWebResourceResolve resolve = nullptr;
  HWND window = nullptr;
  HRESULT resize() {
    RECT bounds{};
    auto ctrl = controller;
    if (!ctrl || destroying.load() || !GetClientRect(window, &bounds)) return E_FAIL;
    bounds.top = 0;
    return ctrl->put_Bounds(bounds);
  }
  double current_zoom() const {
    double z = 1.0;
    auto ctrl = controller;
    if (ctrl && SUCCEEDED(ctrl->get_ZoomFactor(&z)) && std::isfinite(z) && z > 0.0)
      return z;
    return 1.0;
  }
  void publish_zoom_prop(double z) const {
    if (!window || !std::isfinite(z) || z <= 0.0) return;
    const auto scaled = static_cast<uintptr_t>(std::llround(std::clamp(z, 0.25, 5.0) * 10000.0));
    SetPropW(window, L"CoopZoomMilli", reinterpret_cast<HANDLE>(scaled));
  }
  void sync_caption_message(bool force);
  void sync_document_state();
  void enter_idle_suspend();
  void try_suspend();
  void finish_suspend(uint64_t epoch, uint64_t gen, bool success);
  void restore_view(bool resume, bool notify);
  void leave_idle_suspend();
  bool trusted(PCWSTR source) const {
    auto page = view;
    const auto epoch = generation;
    if (!page || origin.empty() || (source && app_origin(source) != origin)) return false;
    TaskString current;
    return SUCCEEDED(page->get_Source(&current.value)) && current.value &&
           epoch == generation && page.Get() == view.Get() && !destroying.load() &&
           app_origin(current.value) == origin && (!source || app_origin(source) == origin) &&
           (!offline_rescue || (recovery_page == current.value && (!source || recovery_page == source)));
  }
  HRESULT navigate(PCWSTR url) {
    const auto target = app_origin(url);
    if (target.empty() || (offline_rescue && recovery_page != url)) return E_ACCESSDENIED;
    auto page = view;
    const auto epoch = generation;
    if (!page || destroying.load()) return E_ABORT;
    // Never replace the pending entry until it passes the same policy as an
    // immediate navigation. Navigate also implicitly resumes a hidden WebView.
    if (!pending_url.empty() || idle_suspended || minimized || hidden) {
      auto& destination = pending_url.empty() ? deferred_url : pending_url;
      destination = url;
      return S_OK;
    }
    std::wstring previous(target);
    origin.swap(previous);
    const auto hr = page->Navigate(url);
    if (FAILED(hr) && epoch == generation && origin == target) origin.swap(previous);
    return hr;
  }
  HRESULT receive(ICoreWebView2WebMessageReceivedEventArgs* args) {
    if (!args) return E_POINTER;
    if (!on_msg) return S_OK;
    const auto epoch = generation;
    TaskString source, json;
    if (FAILED(args->get_Source(&source.value)) || !source.value || !trusted(source.value))
      return E_ACCESSDENIED;
    const auto hr = args->get_WebMessageAsJson(&json.value);
    if (FAILED(hr)) return hr;
    if (!json.value) return E_POINTER;
    const auto enriched = with_drop_paths(args, json.value);
    const auto message = enriched.empty() ? json.value : enriched.c_str();
    if (!on_msg || epoch != generation || destroying.load()) return E_ABORT;
    const auto size = WideCharToMultiByte(CP_UTF8, WC_ERR_INVALID_CHARS, message, -1,
                                          nullptr, 0, nullptr, nullptr);
    if (!size) return HRESULT_FROM_WIN32(GetLastError());
    if (size > 16 * 1024 * 1024 + 1) return E_INVALIDARG;
    std::string bytes(size, '\0');
    if (!WideCharToMultiByte(CP_UTF8, WC_ERR_INVALID_CHARS, message, -1,
                             bytes.data(), size, nullptr, nullptr))
      return HRESULT_FROM_WIN32(GetLastError());
    on_msg(context, reinterpret_cast<const uint8_t*>(bytes.data()), bytes.size() - 1);
    return S_OK;
  }
  HRESULT permission(ICoreWebView2PermissionRequestedEventArgs* args) {
    TaskString uri;
    COREWEBVIEW2_PERMISSION_KIND kind{};
    if (FAILED(args->get_Uri(&uri.value)) || !uri.value || !trusted(uri.value))
      return args->put_State(COREWEBVIEW2_PERMISSION_STATE_DENY);
    const auto hr = args->get_PermissionKind(&kind);
    if (FAILED(hr)) return hr;
    if (kind == COREWEBVIEW2_PERMISSION_KIND_AUTOPLAY ||
        kind == COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS)
      return args->put_State(COREWEBVIEW2_PERMISSION_STATE_ALLOW);
    return S_OK;
  }
  HRESULT respond(ICoreWebView2WebResourceRequestedEventArgs* args) {
    if (!args) return E_POINTER;
    const auto epoch = generation;
    ComPtr<ICoreWebView2WebResourceRequest> request;
    ComPtr<ICoreWebView2HttpRequestHeaders> headers;
    TaskString url, range, method;
    BOOL present = FALSE, conditional = FALSE;
    if (FAILED(args->get_Request(&request)) || !request ||
        FAILED(request->get_Uri(&url.value)) || !url.value ||
        FAILED(request->get_Method(&method.value)) || !method.value ||
        FAILED(request->get_Headers(&headers)) || !headers ||
        FAILED(headers->Contains(L"Range", &present)) ||
        FAILED(headers->Contains(L"If-Range", &conditional))) return E_FAIL;
    if (range_allowed(method.value, present, conditional) &&
        (FAILED(headers->GetHeader(L"Range", &range.value)) || !range.value))
      return E_FAIL;
    if (destroying.load() || epoch != generation || !resolve || !environment) return E_ABORT;
    ResourceReply reply;
    reply.head = std::wstring_view(method.value) == L"HEAD";
    if (!resolve(assets, reinterpret_cast<const uint16_t*>(url.value), wcslen(url.value),
                 reinterpret_cast<const uint16_t*>(range.value), range.value ? wcslen(range.value) : 0,
                 &reply, ResourceReply::emit) || !reply.status) return E_FAIL;
    ComPtr<ICoreWebView2WebResourceResponse> response;
    auto hr = environment->CreateWebResourceResponse(reply.stream.Get(), reply.status,
        reply.reason, reply.headers.c_str(), &response);
    if (FAILED(hr) || !response) return FAILED(hr) ? hr : E_POINTER;
    return destroying.load() || epoch != generation ? E_ABORT : args->put_Response(response.Get());
  }
};
using Owner = std::shared_ptr<Host>;
void close_controller(Host& host, bool keep_standby = false, bool teardown = false);

thread_local std::weak_ptr<Host> workbench;
thread_local std::unordered_map<HWND, std::weak_ptr<Host>> mounted_windows;
struct DispatchRef { Owner host; };

#include "webview2_standby.inc"

#include "webview2_lifecycle.inc"
#include "webview2_shell.inc"

HRESULT mount(const Owner& owner, HWND window, PCWSTR url, PCWSTR script) {
  auto& host = *owner;
  // Even the bridge-free page receives an origin guard from the Rust adapter.
  host.offline_rescue = recovery_page == url;
  const auto generation = host.generation;
  HRESULT hr;
  if (host.warming) {
    hr = standby::finish(host);
    if (FAILED(hr)) return hr;
    if (!IsWindow(window)) return E_ABORT;
  }
  if (host.standby) {
    // MinGW's WRL move assignment leaves the source holding a reference.
    host.controller.Swap(host.standby);
    hr = host.controller->put_ParentWindow(window);
  } else {
    hr = complete<ControllerHandler, ctrl_id>(host.controller, [&](auto* handler) {
      return host.environment->CreateCoreWebView2Controller(window, handler);
    });
  }
  if (FAILED(hr)) return hr;
  if (!IsWindow(window) || host.generation != generation || !host.controller) return E_ABORT;
  // Transparent page regions reveal the CEF visual below the WebView.
  ComPtr<ICoreWebView2Controller2> colors;
  if (SUCCEEDED(host.controller->QueryInterface(IID_ICoreWebView2Controller2,
        reinterpret_cast<void**>(colors.GetAddressOf())))) {
    hr = colors->put_DefaultBackgroundColor(COREWEBVIEW2_COLOR{0, 0, 0, 0});
    if (FAILED(hr)) return hr;
  }
  host.window = window;
  mounted_windows[window] = owner;
  if (!SetWindowSubclass(window, resize_proc, 1, 0)) {
    mounted_windows.erase(window);
    return E_FAIL;
  }
  workbench = owner;
  EnumChildWindows(window, attach_snap, reinterpret_cast<LPARAM>(window));
  hr = host.resize();
  if (FAILED(hr)) return hr;
  auto& view = host.view;
  hr = host.controller->get_CoreWebView2(&view);
  if (FAILED(hr)) return hr;
  ComPtr<ICoreWebView2_19> memory;
  if (SUCCEEDED(view->QueryInterface(IID_ICoreWebView2_19,
        reinterpret_cast<void**>(memory.GetAddressOf())))) {
    memory->put_MemoryUsageTargetLevel(COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW);
  }
  ComPtr<ICoreWebView2Settings> settings;
  hr = view->get_Settings(&settings);
  if (FAILED(hr)) return hr;
  hr = settings->put_IsWebMessageEnabled(TRUE);
  if (FAILED(hr)) return hr;
  bool drag{};
  hr = configure_shell(owner, view.Get(), host.controller.Get(), settings.Get(), drag);
  if (FAILED(hr)) return hr;
  hr = view->AddWebResourceRequestedFilter(L"http://coop-code.localhost/*",
                                           COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL);
  if (FAILED(hr)) return hr;
  auto current = current_view(owner);
  auto serve = callback<ResourceHandler, resource_id, ICoreWebView2*,
      ICoreWebView2WebResourceRequestedEventArgs*>([current](auto*, auto* args) {
        auto active = current();
        return active ? active->respond(args) : E_ABORT;
      });
  hr = view->add_WebResourceRequested(serve.Get(), &host.resource_token);
  if (FAILED(hr)) return hr;
  host.registered = 1;
  auto message = callback<ICoreWebView2WebMessageReceivedEventHandler, message_id, ICoreWebView2*,
      ICoreWebView2WebMessageReceivedEventArgs*>([current](auto*, auto* args) {
        auto active = current();
        return active ? active->receive(args) : E_ABORT;
      });
  hr = view->add_WebMessageReceived(message.Get(), &host.message_token);
  if (FAILED(hr)) return hr;
  host.registered = 2;
  auto failed = failure_handler(owner);
  hr = view->add_ProcessFailed(failed.Get(), &host.failure_token);
  if (FAILED(hr)) return hr;
  host.registered = 3;
  auto permission = callback<ICoreWebView2PermissionRequestedEventHandler, permission_id,
      ICoreWebView2*, ICoreWebView2PermissionRequestedEventArgs*>([current](auto*, auto* args) {
        auto active = current();
        return active ? active->permission(args) : E_ABORT;
      });
  hr = view->add_PermissionRequested(permission.Get(), &host.permission_token);
  if (FAILED(hr)) return hr;
  host.registered = 4;
  hr = observe_navigation(owner);
  if (FAILED(hr)) return hr;
  auto zoom_cb = callback<ICoreWebView2ZoomFactorChangedEventHandler,
      IID_ICoreWebView2ZoomFactorChangedEventHandler, ICoreWebView2Controller*, IUnknown*>(
      [current](auto*, auto*) {
        if (auto active = current()) active->sync_caption_message(false);
        return S_OK;
      });
  hr = host.controller->add_ZoomFactorChanged(zoom_cb.Get(), &host.zoom_token);
  if (FAILED(hr)) return hr;
  host.zoom_registered = true;
  host.minimized = IsIconic(window) != FALSE;
  host.hidden = IsWindowVisible(window) == FALSE;
  if (host.minimized || host.hidden) host.enter_idle_suspend();
  else if (host.idle_suspended) host.leave_idle_suspend();
  else hr = host.controller->put_IsVisible(TRUE);
  if (FAILED(hr)) return hr;
  host.maximized = IsZoomed(window) != FALSE;
  host.last_zoom = host.current_zoom();
  host.publish_zoom_prop(host.last_zoom);
  if (!*script) return host.navigate(url);
  host.pending_url = url;
  auto ready = callback<ScriptHandler, script_id, HRESULT, PCWSTR>(
      [current](HRESULT status, PCWSTR id) {
        auto active = current();
        if (!active) return E_ABORT;
        if (SUCCEEDED(status) && (!id || !*id)) status = E_FAIL;
        if (SUCCEEDED(status)) active->bootstrap_id = id;
        std::wstring entry;
        entry.swap(active->pending_url);
        if (SUCCEEDED(status)) status = active->navigate(entry.c_str());
        if (FAILED(status) && current() && active->on_failed)
          active->on_failed(active->context, COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED);
        return status;
      });
  std::wstring bootstrap = drag ? L"if(window===window.top){window.__coopDrag=true;}\n" : L"";
  bootstrap += script;
  return view->AddScriptToExecuteOnDocumentCreated(bootstrap.c_str(), ready.Get());
}
}  // namespace

extern "C" double coop_window_zoom(HWND hwnd, double factor) noexcept {
  try {
    if (!hwnd) return 1.0;
    auto host = workbench.lock();
    if (!host || host->window != hwnd || !host->controller) return 1.0;
    auto ctrl = host->controller;
    if (std::isfinite(factor) && factor > 0.0) {
      const double clamped = std::clamp(factor, 0.25, 5.0);
      if (FAILED(ctrl->put_ZoomFactor(clamped))) return 1.0;
    }
    double value = 1.0;
    if (SUCCEEDED(ctrl->get_ZoomFactor(&value)) && std::isfinite(value) && value > 0.0) {
      host->last_zoom = value;
      host->publish_zoom_prop(value);
      return value;
    }
    return 1.0;
  } catch (...) { return 1.0; }
}

extern "C" HRESULT coop_webview_create(PCWSTR profile, const void* assets,
                                       CoopWebResourceResolve resolve, Owner** out) noexcept {
  if (!out) return E_POINTER;
  *out = nullptr;
  try {
    auto owner = std::make_shared<Host>();
    if (FAILED(owner->apartment.status)) return owner->apartment.status;
    owner->assets = assets;
    owner->resolve = resolve;
    auto hr = complete<EnvironmentHandler, env_id>(owner->environment, [&](auto* handler) {
      return create_environment(profile, handler);
    });
    if (FAILED(hr)) return hr;
    watch_browser_exit(owner);
    auto dispatch_ref = std::make_unique<DispatchRef>(DispatchRef{owner});
    auto handle = std::make_unique<Owner>(owner);
    owner->dispatcher = CreateWindowExW(0, L"STATIC", nullptr, 0, 0, 0, 0, 0,
                                        HWND_MESSAGE, nullptr, nullptr, nullptr);
    if (!owner->dispatcher) return E_FAIL;
    std::unique_ptr<std::remove_pointer_t<HWND>, decltype(&DestroyWindow)>
        guard(owner->dispatcher, DestroyWindow);
    if (!SetWindowSubclass(owner->dispatcher, destroy_proc, 1,
                           reinterpret_cast<DWORD_PTR>(dispatch_ref.get()))) {
      return E_FAIL;
    }
    guard.release();
    dispatch_ref.release();
    *out = handle.release();
    return S_OK;
  } catch (...) { return E_FAIL; }
}

extern "C" void coop_webview_close(Owner* host) noexcept {
  if (!host || !*host) return;
  try {
    auto active = *host;
    if (active->thread == GetCurrentThreadId() &&
        !active->tombstone.load(std::memory_order_acquire))
      close_controller(*active, false, false);
  } catch (...) { OutputDebugStringW(L"WebView2 close failed"); }
}

extern "C" void coop_webview_suspend(void* host) noexcept {
  try {
    auto* owner = static_cast<Owner*>(host);
    if (!owner || !*owner) return;
    auto active = *owner;
    if (active->thread == GetCurrentThreadId() &&
        !active->tombstone.load(std::memory_order_acquire))
      close_controller(*active, true, false);
  } catch (...) { OutputDebugStringW(L"WebView2 suspend failed"); }
}

extern "C" HRESULT coop_webview_mount(Owner* host, HWND hwnd, PCWSTR url, PCWSTR script) noexcept {
  if (!host || !*host || !hwnd || !url || !script) return E_POINTER;
  if ((*host)->thread != GetCurrentThreadId()) return RPC_E_WRONG_THREAD;
  if ((*host)->tombstone.load(std::memory_order_acquire) ||
      (*host)->destroying.load(std::memory_order_acquire)) return E_ABORT;
  if ((*host)->busy() || (*host)->controller) return E_UNEXPECTED;
  if (app_origin(url).empty()) return E_ACCESSDENIED;
  Owner active = *host;
  HRESULT hr = E_FAIL;
  try {
    FlagGuard guard(active->mounting);
    hr = mount(active, hwnd, url, script);
  } catch (...) { hr = E_FAIL; }
  if (FAILED(hr)) coop_webview_close(&active);
  return hr;
}

extern "C" int32_t coop_webview_set_callbacks(void* host, const void* ctx, CoopWebMessageCb on_msg,
                                              CoopProcessFailedCb on_failed) noexcept {
  try {
    auto* owner = static_cast<Owner*>(host);
    if (!owner || !*owner) return E_POINTER;
    auto keep_alive = *owner;
    auto& active = *keep_alive;
    if (active.thread != GetCurrentThreadId()) return RPC_E_WRONG_THREAD;
    const bool closed = active.tombstone.load(std::memory_order_acquire);
    if (closed && (on_msg || on_failed)) return E_ABORT;
    active.context = closed ? nullptr : ctx;
    active.on_msg = on_msg;
    active.on_failed = on_failed;
    if (!ctx) active.on_lifecycle = nullptr;
    return S_OK;
  } catch (...) { return E_FAIL; }
}

extern "C" int32_t coop_webview_configure_idle(void* handle, uint32_t delay_ms,
    void (*notify)(const void*, int32_t)) noexcept {
  auto* owner = static_cast<Owner*>(handle);
  if (!owner || !*owner) return E_POINTER;
  auto& host = **owner;
  if (host.thread != GetCurrentThreadId()) return RPC_E_WRONG_THREAD;
  if (host.destroying.load() || host.tombstone.load()) return E_ABORT;
  host.suspend_delay_ms = delay_ms;
  host.on_lifecycle = notify;
  return S_OK;
}

extern "C" int32_t coop_webview_post_message(void* host, const uint8_t* utf8_json,
                                             size_t len) noexcept {
  try {
    auto* owner = static_cast<Owner*>(host);
    if (!owner || !*owner || !utf8_json) return E_POINTER;
    auto keep_alive = *owner;
    auto& active = *keep_alive;
    if (active.thread != GetCurrentThreadId()) return RPC_E_WRONG_THREAD;
    if (active.tombstone.load(std::memory_order_acquire) ||
        active.destroying.load(std::memory_order_acquire)) return E_ABORT;
    if (!active.view) return E_UNEXPECTED;
    if (!len || len > INT_MAX || std::memchr(utf8_json, 0, len)) return E_INVALIDARG;
    if (!active.trusted(nullptr)) return E_ACCESSDENIED;
    const auto* bytes = reinterpret_cast<const char*>(utf8_json);
    const int count = static_cast<int>(len);
    const auto size = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, bytes, count, nullptr, 0);
    if (!size) return HRESULT_FROM_WIN32(GetLastError());
    std::wstring json(size, L'\0');
    if (!MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, bytes, count, json.data(), size))
      return HRESULT_FROM_WIN32(GetLastError());
    auto page = active.view;
    return page ? page->PostWebMessageAsJson(json.c_str()) : E_ABORT;
  } catch (...) { return E_FAIL; }
}

extern "C" int32_t coop_webview_navigate(void* host, const uint16_t* url) noexcept {
  try {
    auto* owner = static_cast<Owner*>(host);
    if (!owner || !*owner || !url) return E_POINTER;
    auto keep_alive = *owner;
    auto& active = *keep_alive;
    if (active.thread != GetCurrentThreadId()) return RPC_E_WRONG_THREAD;
    if (active.tombstone.load(std::memory_order_acquire) ||
        active.destroying.load(std::memory_order_acquire)) return E_ABORT;
    if (!active.view) return E_UNEXPECTED;
    return active.navigate(reinterpret_cast<PCWSTR>(url));
  } catch (...) { return E_FAIL; }
}

// Start an invisible, script-free controller on the owning STA. The startup
// loop can dispatch its completion while waiting for the authenticated backend.
extern "C" HRESULT coop_webview_begin_prepare(Owner* owner) noexcept {
  if (!owner || !*owner) return E_POINTER;
  if ((*owner)->thread != GetCurrentThreadId()) return RPC_E_WRONG_THREAD;
  try {
    Owner active = *owner;
    return standby::prepare(*active, false);
  } catch (...) { return E_FAIL; }
}

extern "C" HRESULT coop_webview_prepare(Owner* owner) noexcept {
  if (!owner || !*owner) return E_POINTER;
  if ((*owner)->thread != GetCurrentThreadId()) return RPC_E_WRONG_THREAD;
  try {
    Owner active = *owner;
    return standby::prepare(*active, true);
  } catch (...) { return E_FAIL; }
}

extern "C" void coop_webview_destroy(Owner* host) noexcept {
  if (!host) return;
  try {
    // Sole owner deletion point: destroy_proc never frees Owner*.
    std::unique_ptr<Owner> owned(host);
    if (!*owned) return;
    Owner active = std::move(*owned);
    if (active->destroying.exchange(true, std::memory_order_acq_rel)) return;
    if (active->tombstone.load(std::memory_order_acquire)) return;
    const HWND target = active->dispatcher;
    if (active->thread == GetCurrentThreadId()) {
      if (target && IsWindow(target)) DestroyWindow(target);
    } else if (target && !PostMessageW(target, WM_CLOSE, 0, 0)) {
      OutputDebugStringW(L"WebView2 destroy dispatch failed; owner retained until STA teardown");
    }
  } catch (...) { OutputDebugStringW(L"WebView2 destruction failed"); }
}

#include "webview2_surfaces.inc"
#include "webview2_surface_tools.inc"
