// Include once at file scope after webview2.cpp's WebView2 helpers.
#include <map>
#include <utility>

namespace {
namespace surfaces {

using Notify = void (*)(PCWSTR, PCWSTR, PCWSTR, int, int, int, double);
thread_local Notify notify = nullptr;
using Focus = void (*)();
thread_local Focus focused = nullptr;
struct Slot;
using Ref = std::shared_ptr<Slot>;
thread_local std::map<std::wstring, Ref, std::less<>> slots;
thread_local std::unordered_map<UINT_PTR, std::weak_ptr<Slot>> slot_registry;
thread_local UINT_PTR next_slot_key = 1;
thread_local bool draining = false;

LRESULT CALLBACK window_proc(HWND, UINT, WPARAM, LPARAM, UINT_PTR, DWORD_PTR) noexcept;

std::wstring profile_path(PCWSTR path) {
  std::wstring result(path);
  for (auto& ch : result)
    if (ch == L'/') ch = L'\\';
  while (result.size() > 3 && result.back() == L'\\') result.pop_back();
  return result;
}

struct Slot : std::enable_shared_from_this<Slot> {
  std::wstring id, folder, pending;
  HWND parent = nullptr, child = nullptr;
  int x = 0, y = 0, width = 0, height = 0;
  bool visible = false, closed = false;
  bool dark = false, started = false, ready = false;
  uint64_t revision = 0;
  const UINT_PTR subclass_key = next_slot_key++;
  ComPtr<ICoreWebView2Environment> environment;
  ComPtr<ICoreWebView2Controller> controller;
  ComPtr<ICoreWebView2> view;
  EventRegistrationToken navigation_token{}, focus_token{}, zoom_token{}, process_failed_token{};
  bool navigation_registered = false, focus_registered = false;
  bool zoom_registered = false, process_failed_registered = false;

  UINT_PTR key() const noexcept { return subclass_key; }

  void close() {
    if (closed) return;
    closed = true;
    slots.erase(id);
    slot_registry.erase(key());
    if (parent) RemoveWindowSubclass(parent, window_proc, key());
    ComPtr<ICoreWebView2> page;
    page.Swap(view);
    ComPtr<ICoreWebView2Controller> active;
    active.Swap(controller);
    if (page && navigation_registered) {
      navigation_registered = false;
      page->remove_NavigationCompleted(navigation_token);
    }
    if (page && process_failed_registered) {
      process_failed_registered = false;
      page->remove_ProcessFailed(process_failed_token);
    }
    if (active && zoom_registered) {
      zoom_registered = false;
      active->remove_ZoomFactorChanged(zoom_token);
    }
    if (active && focus_registered) {
      focus_registered = false;
      active->remove_GotFocus(focus_token);
    }
    navigation_registered = focus_registered = zoom_registered = process_failed_registered = false;
    if (active) active->Close();
    environment.Reset();
    // WM_DESTROY clears child even if Close pumped a nested parent teardown.
    if (child) {
      RemoveWindowSubclass(child, window_proc, key());
      DestroyWindow(std::exchange(child, nullptr));
    }
  }

  HRESULT theme() {
    auto page = view;
    auto ctrl = controller;
    if (!page || !ctrl || closed) return S_OK;
    ComPtr<ICoreWebView2Controller2> colors;
    auto hr = ctrl->QueryInterface(IID_ICoreWebView2Controller2,
        reinterpret_cast<void**>(colors.GetAddressOf()));
    if (FAILED(hr)) return hr;
    hr = colors->put_DefaultBackgroundColor(dark ? COREWEBVIEW2_COLOR{255,24,24,27}
                                                : COREWEBVIEW2_COLOR{255,248,248,249});
    if (FAILED(hr) || closed) return hr;
    ComPtr<ICoreWebView2_13> modern;
    hr = page->QueryInterface(IID_ICoreWebView2_13, reinterpret_cast<void**>(modern.GetAddressOf()));
    if (hr == E_NOINTERFACE) return S_OK;
    if (FAILED(hr)) return hr;
    ComPtr<ICoreWebView2Profile> profile;
    hr = modern->get_Profile(&profile);
    if (FAILED(hr)) return hr;
    hr = profile->put_PreferredColorScheme(dark ? COREWEBVIEW2_PREFERRED_COLOR_SCHEME_DARK
                                                : COREWEBVIEW2_PREFERRED_COLOR_SCHEME_LIGHT);
    if (FAILED(hr) || closed) return hr;
    // WebView2 shares profile preferences across tabs, but media emulation is per target.
    auto done = callback<ICoreWebView2CallDevToolsProtocolMethodCompletedHandler,
        IID_ICoreWebView2CallDevToolsProtocolMethodCompletedHandler, HRESULT, LPCWSTR>(
        [](HRESULT status, LPCWSTR) {
          if (FAILED(status)) OutputDebugStringW(L"WebView2 media override failed\n");
          return S_OK;
        });
    return page->CallDevToolsProtocolMethod(L"Emulation.setEmulatedMedia",
        dark ? LR"({"features":[{"name":"prefers-color-scheme","value":"dark"}]})"
             : LR"({"features":[{"name":"prefers-color-scheme","value":"light"}]})", done.Get());
  }

  void reveal() {
    if (!started || closed || ready) return;
    KillTimer(child, key());
    ready = true;
    ++revision;
    finish(flush());
  }

  HRESULT flush() {
    if (closed) return E_ABORT;
    if (!view) return S_OK;
    const auto version = revision;
    auto current = [this, version] { return !closed && revision == version; };
    auto ctrl = controller;
    auto page = view;
    if (!pending.empty()) {
      std::wstring url;
      url.swap(pending);
      const auto result = page->Navigate(url.c_str());
      if (FAILED(result) || closed) return result;
      if (!started && url != L"about:blank") {
        started = true;
        if (!SetTimer(child, key(), 450, nullptr)) ready = true;
      }
      if (!current()) return S_FALSE;
    }
    const bool show = ready && visible && width > 0 && height > 0;
    if (!show) {
      auto focus = GetFocus();
      if (focus == child || IsChild(child, focus)) SetFocus(parent);
      if (!current()) return S_FALSE;
    }
    // Keep a valid controller viewport even when the layout collapses to zero.
    const int w = width > 0 ? width : 1, h = height > 0 ? height : 1;
    auto hr = ctrl->put_Bounds(RECT{0, 0, w, h});
    if (FAILED(hr) || !current()) return hr;
    hr = ctrl->put_IsVisible(show);
    if (FAILED(hr) || !current()) return hr;
    if (!SetWindowPos(child, HWND_TOP, x, y, w, h, SWP_NOACTIVATE |
            (show ? SWP_SHOWWINDOW : SWP_HIDEWINDOW | SWP_NOZORDER))) return E_FAIL;
    if (!current()) return S_FALSE;
    return ctrl->NotifyParentWindowPositionChanged();
  }

  double zoom = 1;
  void report(int error) {
    auto cb = notify;
    auto page = view;
    if (!cb || !page || closed) return;
    TaskString url, title;
    BOOL back = FALSE, forward = FALSE;
    page->get_Source(&url.value);
    page->get_DocumentTitle(&title.value);
    page->get_CanGoBack(&back);
    page->get_CanGoForward(&forward);
    cb(id.c_str(), url.value, title.value, back, forward, error, zoom);
  }

  HRESULT attach(HRESULT hr, ICoreWebView2Controller* ctrl) {
    if (closed || FAILED(hr) || !ctrl) {
      if (ctrl) ctrl->Close();
      return closed ? E_ABORT : FAILED(hr) ? hr : E_POINTER;
    }
    controller = ctrl;
    ComPtr<ICoreWebView2> page;
    ComPtr<ICoreWebView2Settings> settings;
    hr = ctrl->get_CoreWebView2(&page);
    if (SUCCEEDED(hr) && page) hr = page->get_Settings(&settings);
    if (FAILED(hr) || !settings) return FAILED(hr) ? hr : E_POINTER;
    hr = settings->put_IsWebMessageEnabled(FALSE);
    if (SUCCEEDED(hr)) hr = settings->put_AreHostObjectsAllowed(FALSE);
    if (FAILED(hr) || closed) return FAILED(hr) ? hr : E_ABORT;
    view.Swap(page);
    hr = ctrl->put_IsVisible(FALSE);
    if (SUCCEEDED(hr)) hr = theme();
    if (FAILED(hr) || closed) return FAILED(hr) ? hr : E_ABORT;
    auto focus = callback<ICoreWebView2FocusChangedEventHandler,
        IID_ICoreWebView2FocusChangedEventHandler, ICoreWebView2Controller*, IUnknown*>(
        [weak = weak_from_this()](auto*, auto*) {
          if (auto slot = weak.lock(); slot && !slot->closed && focused) focused();
          return S_OK;
        });
    hr = ctrl->add_GotFocus(focus.Get(), &focus_token);
    if (FAILED(hr) || closed) return FAILED(hr) ? hr : E_ABORT;
    focus_registered = true;
    auto zoom_cb = callback<ICoreWebView2ZoomFactorChangedEventHandler,
        IID_ICoreWebView2ZoomFactorChangedEventHandler, ICoreWebView2Controller*, IUnknown*>(
        [weak = weak_from_this()](ICoreWebView2Controller* sender, auto*) {
          if (auto slot = weak.lock(); slot && !slot->closed) {
            double factor = slot->zoom;
            if (sender && SUCCEEDED(sender->get_ZoomFactor(&factor)) &&
                std::isfinite(factor) && factor > 0.0) slot->zoom = factor;
            slot->report(0);
          }
          return S_OK;
        });
    hr = ctrl->add_ZoomFactorChanged(zoom_cb.Get(), &zoom_token);
    if (FAILED(hr) || closed) return FAILED(hr) ? hr : E_ABORT;
    zoom_registered = true;
    auto failed_cb = callback<ICoreWebView2ProcessFailedEventHandler,
        IID_ICoreWebView2ProcessFailedEventHandler, ICoreWebView2*,
        ICoreWebView2ProcessFailedEventArgs*>(
        [weak = weak_from_this()](auto*, auto* args) {
          COREWEBVIEW2_PROCESS_FAILED_KIND kind{};
          if (args) args->get_ProcessFailedKind(&kind);
          if (auto slot = weak.lock(); slot && !slot->closed) {
            slot->report(static_cast<int>(HRESULT_FROM_WIN32(ERROR_PROCESS_ABORTED)));
            if (kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED ||
                kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED ||
                kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE) {
              slot->close();
            }
          }
          return S_OK;
        });
    hr = view->add_ProcessFailed(failed_cb.Get(), &process_failed_token);
    if (FAILED(hr) || closed) return FAILED(hr) ? hr : E_ABORT;
    process_failed_registered = true;
    auto handler = callback<ICoreWebView2NavigationCompletedEventHandler,
        IID_ICoreWebView2NavigationCompletedEventHandler, ICoreWebView2*, ICoreWebView2NavigationCompletedEventArgs*>(
        [weak = weak_from_this()](auto*, auto* args) {
          COREWEBVIEW2_WEB_ERROR_STATUS code{};
          if (args) args->get_WebErrorStatus(&code);
          if (auto slot = weak.lock()) {
            slot->reveal();
            slot->report(static_cast<int>(code));
          }
          return S_OK;
        });
    hr = view->add_NavigationCompleted(handler.Get(), &navigation_token);
    if (FAILED(hr) || closed) return FAILED(hr) ? hr : E_ABORT;
    navigation_registered = true;
    ctrl->put_ZoomFactor(zoom);
    return flush();
  }

  void finish(HRESULT hr) {
    if (FAILED(hr) && !closed) {
      OutputDebugStringW(L"WebView2 surface initialization failed\n");
      if (notify) notify(id.c_str(), pending.c_str(), L"", 0, 0, hr, zoom);
      close();
    }
  }

  HRESULT create_controller(ICoreWebView2Environment* env) {
    if (!env) return E_POINTER;
    // A WebView2 policy or environment override can redirect all profiles to one UDF.
    ComPtr<ICoreWebView2Environment7> info;
    auto hr = env->QueryInterface(IID_ICoreWebView2Environment7,
                                 reinterpret_cast<void**>(info.GetAddressOf()));
    if (FAILED(hr)) return hr;
    TaskString actual;
    hr = info->get_UserDataFolder(&actual.value);
    if (FAILED(hr)) return hr;
    if (!actual.value ||
        CompareStringOrdinal(folder.c_str(), -1, profile_path(actual.value).c_str(), -1,
                             TRUE) != CSTR_EQUAL) return E_ACCESSDENIED;
    if (closed) return E_ABORT;
    environment = env;
    auto done = callback<ControllerHandler, ctrl_id, HRESULT, ICoreWebView2Controller*>(
        [weak = weak_from_this()](HRESULT status, auto* ctrl) {
          auto slot = weak.lock();
          if (!slot) {
            if (ctrl) ctrl->Close();
          } else {
            slot->finish(slot->attach(status, ctrl));
          }
          return S_OK;
        });
    if (folder.ends_with(L"\\private")) {
      ComPtr<ICoreWebView2Environment10> modern;
      hr = env->QueryInterface(IID_ICoreWebView2Environment10,
          reinterpret_cast<void**>(modern.GetAddressOf()));
      if (FAILED(hr)) return hr;
      ComPtr<ICoreWebView2ControllerOptions> options;
      hr = modern->CreateCoreWebView2ControllerOptions(&options);
      if (FAILED(hr)) return hr;
      hr = options->put_IsInPrivateModeEnabled(TRUE);
      if (FAILED(hr)) return hr;
      return modern->CreateCoreWebView2ControllerWithOptions(child, options.Get(), done.Get());
    }
    return env->CreateCoreWebView2Controller(child, done.Get());
  }

  HRESULT start() {
    static const auto guest = [] {
      WNDCLASSW cls{};
      cls.lpfnWndProc = DefWindowProcW;
      cls.hInstance = GetModuleHandleW(nullptr);
      cls.lpszClassName = L"CoopBrowserSurface";
      cls.hbrBackground = nullptr;
      return RegisterClassW(&cls);
    }();
    if (!guest) return E_FAIL;
    auto window = CreateWindowExW(0, MAKEINTRESOURCEW(guest), nullptr,
        WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS | WS_TABSTOP,
        0, 0, 1, 1, parent, nullptr, GetModuleHandleW(nullptr), nullptr);
    if (!window) return E_FAIL;
    if (closed) {
      DestroyWindow(window);
      return E_ABORT;
    }
    child = window;
    slot_registry[key()] = weak_from_this();
    if (!SetWindowSubclass(child, window_proc, key(), 0) ||
        !SetWindowSubclass(parent, window_proc, key(), 0)) return E_FAIL;
    auto ready = callback<EnvironmentHandler, env_id, HRESULT, ICoreWebView2Environment*>(
        [weak = weak_from_this()](HRESULT status, auto* env) {
          if (auto slot = weak.lock(); slot && !slot->closed) {
            try { slot->finish(FAILED(status) ? status : slot->create_controller(env)); }
            catch (...) { slot->finish(E_FAIL); }
          }
          return S_OK;
        });
    return create_environment(folder.c_str(), ready.Get());
  }
};

LRESULT CALLBACK window_proc(HWND hwnd, UINT msg, WPARAM wp, LPARAM lp,
                             UINT_PTR key, DWORD_PTR) noexcept {
  try {
    Ref slot;
    if (auto it = slot_registry.find(key); it != slot_registry.end()) slot = it->second.lock();
    if (!slot) {
      if (msg == WM_DESTROY || msg == WM_NCDESTROY) RemoveWindowSubclass(hwnd, window_proc, key);
      return DefSubclassProc(hwnd, msg, wp, lp);
    }
    const bool child = hwnd == slot->child;
    if (msg == WM_DESTROY || msg == WM_NCDESTROY) {
      RemoveWindowSubclass(hwnd, window_proc, key);
      if (child) slot->child = nullptr;
      slot->close();
    } else if (!slot->closed) {
      if (child && msg == WM_ERASEBKGND) return 1;
      if (child && msg == WM_PAINT) {
        PAINTSTRUCT paint{};
        auto dc = BeginPaint(hwnd, &paint);
        SetDCBrushColor(dc, slot->dark ? RGB(24,24,27) : RGB(248,248,249));
        FillRect(dc, &paint.rcPaint, static_cast<HBRUSH>(GetStockObject(DC_BRUSH)));
        EndPaint(hwnd, &paint);
        return 0;
      }
      if (child && msg == WM_TIMER && wp == key) {
        slot->reveal();
        return 0;
      }
      if (child && msg == WM_NCHITTEST) return HTCLIENT;
      if (child && (msg == WM_LBUTTONDOWN || msg == WM_RBUTTONDOWN)) {
        if (focused) focused();
        SetFocus(hwnd);
        return 0;
      }
      if (child && msg == WM_SETFOCUS) {
        if (auto ctrl = slot->controller)
          ctrl->MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
        return 0;
      }
      if (!child && (msg == WM_MOVE || msg == WM_DPICHANGED)) {
        if (auto ctrl = slot->controller) ctrl->NotifyParentWindowPositionChanged();
      }
    }
    return DefSubclassProc(hwnd, msg, wp, lp);
  } catch (...) {
    OutputDebugStringW(L"WebView2 surface window_proc exception\n");
    return DefSubclassProc(hwnd, msg, wp, lp);
  }
}

HRESULT apply(HWND parent, PCWSTR id, PCWSTR folder, PCWSTR url,
              int x, int y, int width, int height, int visible, int action, int dark) {
  if (action < 0 || action > 6) return E_INVALIDARG;
  if (parent && GetWindowThreadProcessId(parent, nullptr) != GetCurrentThreadId())
    return RPC_E_WRONG_THREAD;
  if (draining) return E_ABORT;
  if (action == 5) {
    {
      FlagGuard drain_guard(draining);
      while (!slots.empty()) {
        auto slot = slots.begin()->second;
        slot->close();
      }
    }
    if (notify) notify(nullptr, nullptr, nullptr, 0, 0, 0, 0);
    return S_OK;
  }
  if (!id || !*id) return E_INVALIDARG;
  const auto found = slots.find(id);
  Ref slot = found == slots.end() ? nullptr : found->second;
  if (action == 4) {
    if (slot) slot->close();
    return S_OK;
  }
  if (action != 0) {
    if (!slot) return HRESULT_FROM_WIN32(ERROR_NOT_FOUND);
    auto page = slot->view;
    if (action == 6) {
      slot->pending.clear();
      return page ? page->Stop() : S_OK;
    }
    if (!page) return E_PENDING;
    if (action == 1) return page->GoBack();
    if (action == 2) return page->GoForward();
    return page->Reload();
  }
  if (!parent || width < 0 || height < 0) return E_INVALIDARG;
  const bool creating = !slot;
  if (creating) {
    if (!folder || !*folder) return E_INVALIDARG;
    APTTYPE type{};
    APTTYPEQUALIFIER qualifier{};
    const auto hr = CoGetApartmentType(&type, &qualifier);
    if (FAILED(hr)) return hr;
    if (type != APTTYPE_STA && type != APTTYPE_MAINSTA) return RPC_E_WRONG_THREAD;
    slot = std::make_shared<Slot>();
    slot->dark = dark != 0;
    slot->id = id;
    slot->folder = profile_path(folder);
    slot->parent = parent;
  } else if (parent != slot->parent ||
             (folder && *folder && slot->folder != profile_path(folder))) {
    return E_INVALIDARG;
  }
  if (url && *url) slot->pending = url;
  ++slot->revision;
  slot->x = x;
  slot->y = y;
  slot->width = width;
  slot->height = height;
  slot->visible = visible != 0;
  if (!creating) return slot->flush();
  if (!slots.emplace(slot->id, slot).second) return E_UNEXPECTED;
  try {
    const auto hr = slot->start();
    if (FAILED(hr)) slot->close();
    return hr;
  } catch (...) {
    slot->close();
    throw;
  }
}

}  // namespace surfaces
}  // namespace

extern "C" int coop_surface_apply(void* parent_hwnd, const wchar_t* id,
    const wchar_t* folder, const wchar_t* url, int x, int y, int width, int height,
    int visible, int action, int dark) noexcept {
  try {
    return surfaces::apply(static_cast<HWND>(parent_hwnd), id, folder, url,
                           x, y, width, height, visible, action, dark);
  } catch (...) { return E_FAIL; }
}

extern "C" void coop_surface_notify(surfaces::Notify fn, surfaces::Focus focus) noexcept {
  surfaces::notify = fn;
  surfaces::focused = focus;
}
extern "C" int coop_surface_theme(PCWSTR id, int dark) noexcept {
  try {
    if (!id || !*id) return E_INVALIDARG;
    auto it = surfaces::slots.find(id);
    if (it == surfaces::slots.end()) return E_INVALIDARG;
    auto slot = it->second;
    slot->dark = dark != 0;
    if (slot->child) InvalidateRect(slot->child, nullptr, FALSE);
    return slot->theme();
  } catch (...) { return E_FAIL; }
}
extern "C" int coop_surface_zoom(PCWSTR id, double zoom) noexcept {
  try {
    if (!id || !*id || !std::isfinite(zoom) || zoom <= 0.0) return E_INVALIDARG;
    auto it = surfaces::slots.find(id);
    if (it == surfaces::slots.end()) return E_INVALIDARG;
    auto slot = it->second;
    slot->zoom = std::clamp(zoom, 0.25, 5.0);
    auto ctrl = slot->controller;
    auto hr = ctrl ? ctrl->put_ZoomFactor(slot->zoom) : S_OK;
    if (SUCCEEDED(hr)) slot->report(0);
    return hr;
  } catch (...) { return E_FAIL; }
}
extern "C" int coop_surface_clip(PCWSTR id, const RECT* cuts, size_t count) noexcept {
  try {
  if (!id || !*id || (count > 0 && !cuts)) return E_INVALIDARG;
  const auto it = surfaces::slots.find(id);
  if (it == surfaces::slots.end()) return E_INVALIDARG;
  const auto slot = it->second;
  if (!slot->child) return E_HANDLE;
  HRGN mask = nullptr;
  if (count) {
    mask = CreateRectRgn(0, 0, slot->width, slot->height);
    if (!mask) return E_FAIL;
    for (size_t i = 0; i < count; ++i) {
      auto r = cuts[i];
      OffsetRect(&r, -slot->x, -slot->y);
      const auto cut = CreateRectRgnIndirect(&r);
      const auto result = cut ? CombineRgn(mask, mask, cut, RGN_DIFF) : ERROR;
      if (cut) DeleteObject(cut);
      if (result == ERROR) { DeleteObject(mask); return E_FAIL; }
    }
  }
  if (SetWindowRgn(slot->child, mask, TRUE)) return S_OK;
  if (mask) DeleteObject(mask);
  return E_FAIL;
  } catch (...) { return E_FAIL; }
}
