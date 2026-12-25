#include "capture_internal.h"
#include <commctrl.h>
#include <shellapi.h>
#include <wrl/client.h>
#include <WebView2.h>
#include <algorithm>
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
void close_all_surfaces() {
  coop_surface_apply(nullptr, nullptr, nullptr, nullptr, 0, 0, 0, 0, 0, 5, 0);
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
#include "webview2_com.inc"

struct TaskString {
  LPWSTR value = nullptr;
  ~TaskString() { CoTaskMemFree(value); }
};

struct FlagGuard {
  bool& flag;
  explicit FlagGuard(bool& f) noexcept : flag(f) { flag = true; }
  ~FlagGuard() noexcept { flag = false; }
};

std::wstring format_zoom(double z) {
  char buf[32]{};
  auto [ptr, ec] = std::to_chars(buf, buf + sizeof(buf) - 1, z, std::chars_format::general, 6);
  if (ec != std::errc{}) return L"1";
  return std::wstring(buf, ptr);
}

struct Asset { const BYTE* data; size_t length; wchar_t mime[128]; };
using Resolve = bool(*)(const void*, PCWSTR, size_t, Asset*);

struct Apartment {
  const DWORD thread = GetCurrentThreadId();
  const HRESULT status = CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);
  ~Apartment() {
    if (SUCCEEDED(status) && GetCurrentThreadId() == thread) CoUninitialize();
  }
};

struct Host : std::enable_shared_from_this<Host> {
  // Released last, even if a nested STA dispatch destroys the caller's handle.
  Apartment apartment;
  const DWORD thread = GetCurrentThreadId();
  ComPtr<ICoreWebView2Environment> environment;
  ComPtr<ICoreWebView2Controller> controller;
  ComPtr<ICoreWebView2Controller> standby;
  ComPtr<ICoreWebView2> view;
  std::wstring origin;
  std::wstring pending_url;
  EventRegistrationToken resource_token{}, message_token{}, failure_token{}, permission_token{};
  EventRegistrationToken accelerator_token{}, context_menu_token{},
      navigation_token{}, zoom_token{};
  unsigned registered = 0;
  bool accelerator_registered = false, context_menu_registered = false;
  bool navigation_registered = false, zoom_registered = false;
  uint64_t generation = 0;
  bool mounting = false, preparing = false;
  bool maximized = false, minimized = false, hidden = false, idle_suspended = false;
  double last_zoom = 1.0;
  const void* context = nullptr;
  CoopWebMessageCb on_msg = nullptr;
  CoopProcessFailedCb on_failed = nullptr;
  HWND parking = nullptr;
  HWND dispatcher = nullptr;
  std::atomic_bool destroying{false};
  std::atomic_bool tombstone{false};
  ~Host() noexcept {
    try {
      if (standby) standby->Close();
    } catch (...) { OutputDebugStringW(L"WebView2 standby close failed"); }
    if (parking) DestroyWindow(parking);
  }
  const void* assets = nullptr;
  Resolve resolve = nullptr;
  HWND window = nullptr;
  HRESULT resize() {
    RECT bounds{};
    if (!controller || !GetClientRect(window, &bounds)) return E_FAIL;
    bounds.top = 0;
    return controller->put_Bounds(bounds);
  }
  double current_zoom() const {
    double z = 1.0;
    if (controller && SUCCEEDED(controller->get_ZoomFactor(&z)) && std::isfinite(z) && z > 0.0)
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
  void leave_idle_suspend();
  bool trusted(PCWSTR source) const {
    if (!view || origin.empty() || (source && app_origin(source) != origin)) return false;
    TaskString current;
    return SUCCEEDED(view->get_Source(&current.value)) && current.value &&
           app_origin(current.value) == origin;
  }
  HRESULT navigate(PCWSTR url) {
    const auto target = app_origin(url);
    if (target.empty()) return E_ACCESSDENIED;
    std::wstring previous(target);
    origin.swap(previous);
    const auto hr = view->Navigate(url);
    if (FAILED(hr)) origin.swap(previous);
    return hr;
  }
  HRESULT receive(ICoreWebView2WebMessageReceivedEventArgs* args) {
    if (!on_msg) return S_OK;
    TaskString source, json;
    if (FAILED(args->get_Source(&source.value)) || !source.value || !trusted(source.value))
      return E_ACCESSDENIED;
    const auto hr = args->get_WebMessageAsJson(&json.value);
    if (FAILED(hr)) return hr;
    if (!json.value) return E_POINTER;
    const auto size = WideCharToMultiByte(CP_UTF8, WC_ERR_INVALID_CHARS, json.value, -1,
                                          nullptr, 0, nullptr, nullptr);
    if (!size) return HRESULT_FROM_WIN32(GetLastError());
    std::string bytes(size, '\0');
    if (!WideCharToMultiByte(CP_UTF8, WC_ERR_INVALID_CHARS, json.value, -1,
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
    if (destroying.load(std::memory_order_acquire) || !resolve) return E_ABORT;
    ComPtr<ICoreWebView2WebResourceRequest> request;
    TaskString url;
    if (FAILED(args->get_Request(&request)) || !request ||
        FAILED(request->get_Uri(&url.value)) || !url.value) return E_FAIL;
    Asset asset{};
    const bool found = resolve(assets, url.value, wcslen(url.value), &asset);
    ComPtr<IStream> stream;
    if (found) {
      if (asset.length > MAXDWORD || FAILED(CreateStreamOnHGlobal(nullptr, TRUE, &stream)))
        return E_OUTOFMEMORY;
      if (FAILED(stream->Write(asset.data, static_cast<ULONG>(asset.length), nullptr)) ||
          FAILED(stream->Seek({}, STREAM_SEEK_SET, nullptr))) return E_FAIL;
    }
    auto headers = std::wstring(L"Content-Type: ") + (found ? asset.mime : L"text/plain");
    ComPtr<ICoreWebView2WebResourceResponse> response;
    auto hr = environment->CreateWebResourceResponse(stream.Get(), found ? 200 : 404,
        found ? L"OK" : L"Not Found", headers.c_str(), &response);
    return FAILED(hr) ? hr : args->put_Response(response.Get());
  }
};
using Owner = std::shared_ptr<Host>;
void close_controller(Host& host, bool keep_standby = false, bool teardown = false);

thread_local std::weak_ptr<Host> workbench;
thread_local std::unordered_map<HWND, std::weak_ptr<Host>> mounted_windows;
struct DispatchRef { Owner host; };

#include "webview2_lifecycle.inc"

auto current_view(const Owner& owner) {
  return [weak = std::weak_ptr(owner), generation = owner->generation]() -> Owner {
    auto active = weak.lock();
    if (!active || active->generation != generation || !active->view) return {};
    return active;
  };
}

#include "webview2_shell.inc"

auto failure_handler(const Owner& owner) {
  return callback<ICoreWebView2ProcessFailedEventHandler, failed_id, ICoreWebView2*,
      ICoreWebView2ProcessFailedEventArgs*>([current = current_view(owner)](auto*, auto* args) {
        auto active = current();
        if (!active || !active->on_failed) return S_OK;
        COREWEBVIEW2_PROCESS_FAILED_KIND kind{};
        const auto status = args->get_ProcessFailedKind(&kind);
        if (SUCCEEDED(status)) active->on_failed(active->context, static_cast<int32_t>(kind));
        return status;
      });
}

HRESULT mount(const Owner& owner, HWND window, PCWSTR url, PCWSTR script) {
  auto& host = *owner;
  const auto generation = host.generation;
  HRESULT hr;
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
  auto nav_done = callback<ICoreWebView2NavigationCompletedEventHandler,
      IID_ICoreWebView2NavigationCompletedEventHandler, ICoreWebView2*,
      ICoreWebView2NavigationCompletedEventArgs*>([current](auto*, auto*) {
        if (auto active = current()) active->sync_document_state();
        return S_OK;
      });
  hr = view->add_NavigationCompleted(nav_done.Get(), &host.navigation_token);
  if (FAILED(hr)) return hr;
  host.navigation_registered = true;
  auto zoom_cb = callback<ICoreWebView2ZoomFactorChangedEventHandler,
      IID_ICoreWebView2ZoomFactorChangedEventHandler, ICoreWebView2Controller*, IUnknown*>(
      [current](auto*, auto*) {
        if (auto active = current()) active->sync_caption_message(false);
        return S_OK;
      });
  hr = host.controller->add_ZoomFactorChanged(zoom_cb.Get(), &host.zoom_token);
  if (FAILED(hr)) return hr;
  host.zoom_registered = true;
  hr = host.controller->put_IsVisible(TRUE);
  if (FAILED(hr)) return hr;
  host.maximized = IsZoomed(window) != FALSE;
  host.last_zoom = host.current_zoom();
  host.publish_zoom_prop(host.last_zoom);
  if (!*script) return host.navigate(url);
  host.pending_url = url;
  auto ready = callback<ScriptHandler, script_id, HRESULT, PCWSTR>(
      [current](HRESULT status, PCWSTR) {
        auto active = current();
        if (!active) return E_ABORT;
        std::wstring entry;
        entry.swap(active->pending_url);
        return FAILED(status) ? status : active->navigate(entry.c_str());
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
                                       Resolve resolve, Owner** out) noexcept {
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
    owner->dispatcher = CreateWindowExW(0, L"STATIC", nullptr, 0, 0, 0, 0, 0,
                                        HWND_MESSAGE, nullptr, nullptr, nullptr);
    if (!owner->dispatcher) return E_FAIL;
    auto dispatch_ref = std::make_unique<DispatchRef>(DispatchRef{owner});
    if (!SetWindowSubclass(owner->dispatcher, destroy_proc, 1,
                           reinterpret_cast<DWORD_PTR>(dispatch_ref.get()))) {
      DestroyWindow(owner->dispatcher);
      return E_FAIL;
    }
    auto handle = std::make_unique<Owner>(std::move(owner));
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
  if ((*host)->mounting || (*host)->controller) return E_UNEXPECTED;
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
    auto& active = **owner;
    if (active.thread != GetCurrentThreadId()) return RPC_E_WRONG_THREAD;
    if (active.tombstone.load(std::memory_order_acquire)) {
      if (!on_msg && !on_failed) {
        active.context = nullptr;
        active.on_msg = nullptr;
        active.on_failed = nullptr;
        return S_OK;
      }
      return E_ABORT;
    }
    active.context = ctx;
    active.on_msg = on_msg;
    active.on_failed = on_failed;
    return S_OK;
  } catch (...) { return E_FAIL; }
}

extern "C" int32_t coop_webview_post_message(void* host, const uint8_t* utf8_json,
                                             size_t len) noexcept {
  try {
    auto* owner = static_cast<Owner*>(host);
    if (!owner || !*owner || !utf8_json) return E_POINTER;
    auto& active = **owner;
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
    return active.view->PostWebMessageAsJson(json.c_str());
  } catch (...) { return E_FAIL; }
}

extern "C" int32_t coop_webview_navigate(void* host, const uint16_t* url) noexcept {
  try {
    auto* owner = static_cast<Owner*>(host);
    if (!owner || !*owner || !url) return E_POINTER;
    auto& active = **owner;
    if (active.thread != GetCurrentThreadId()) return RPC_E_WRONG_THREAD;
    if (active.tombstone.load(std::memory_order_acquire) ||
        active.destroying.load(std::memory_order_acquire)) return E_ABORT;
    if (!active.view) return E_UNEXPECTED;
    const auto entry = reinterpret_cast<PCWSTR>(url);
    if (app_origin(entry).empty()) return E_ACCESSDENIED;
    if (active.pending_url.empty()) return active.navigate(entry);
    active.pending_url = entry;
    return S_OK;
  } catch (...) { return E_FAIL; }
}

// Evergreen exits after the last controller closes even when its environment
// survives. Prepare a fresh blank controller before releasing the old renderer.
extern "C" HRESULT coop_webview_prepare(Owner* owner) noexcept {
  if (!owner || !*owner) return E_POINTER;
  if ((*owner)->thread != GetCurrentThreadId()) return RPC_E_WRONG_THREAD;
  try {
    Owner active = *owner;
    auto& host = *active;
    if (host.tombstone.load(std::memory_order_acquire) ||
        host.destroying.load(std::memory_order_acquire)) return E_ABORT;
    if (host.preparing) return E_UNEXPECTED;
    if (host.standby) return S_OK;
    FlagGuard guard(host.preparing);
    if (!host.parking) {
      host.parking = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, L"STATIC", nullptr,
          WS_POPUP, 0, 0, 1, 1, nullptr, nullptr, GetModuleHandleW(nullptr), nullptr);
      if (!host.parking) return HRESULT_FROM_WIN32(GetLastError());
    }
    const auto generation = host.generation;
    ComPtr<ICoreWebView2Controller> standby;
    auto hr = complete<ControllerHandler, ctrl_id>(standby, [&](auto* handler) {
      return host.environment->CreateCoreWebView2Controller(host.parking, handler);
    });
    if (FAILED(hr)) return hr;
    const bool valid = generation == host.generation &&
        !host.tombstone.load(std::memory_order_acquire) &&
        !host.destroying.load(std::memory_order_acquire) && IsWindow(host.parking);
    hr = valid ? standby->put_IsVisible(FALSE) : E_ABORT;
    if (FAILED(hr)) {
      standby->Close();
      return hr;
    }
    ComPtr<ICoreWebView2Controller> previous;
    previous.Swap(host.standby);
    if (previous) previous->Close();
    host.standby.Swap(standby);
    return S_OK;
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
