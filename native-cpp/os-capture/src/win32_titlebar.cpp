#include "capture_internal.h"
#include <algorithm>
#include <bit>
#include <cmath>
#include <utility>
#include <vector>
#include <unordered_map>

namespace {
bool valid(const CoopTitlebarMetrics* m) noexcept {
  return m && m->height_dip && m->height_dip <= 32767 &&
         m->caption_buttons_width_dip && m->caption_buttons_width_dip <= 32767 &&
         m->symbol_rgb <= 0xffffffu;
}
}

#ifdef _WIN32
#include <commctrl.h>
#include <dwmapi.h>
#include <shellapi.h>
#include <shobjidl.h>
#include <windowsx.h>

extern "C" int coop_system_dark() noexcept try {
  DWORD light = 1, size = sizeof(light);
  RegGetValueW(HKEY_CURRENT_USER, L"Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize",
               L"AppsUseLightTheme", RRF_RT_REG_DWORD, nullptr, &light, &size);
  return light == 0;
} catch (...) { return 0; }


extern "C" int32_t coop_taskbar_overlay(uintptr_t handle, uint8_t* png, size_t size,
                                         const wchar_t* description) noexcept try {
  HWND hwnd = reinterpret_cast<HWND>(handle);
  if (!IsWindow(hwnd)) return E_HANDLE;
  const HRESULT init = CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);
  if (FAILED(init)) return init;
  ITaskbarList3* taskbar = nullptr;
  HRESULT hr = CoCreateInstance(CLSID_TaskbarList, nullptr, CLSCTX_INPROC_SERVER,
                                IID_PPV_ARGS(&taskbar));
  if (SUCCEEDED(hr)) {
    hr = taskbar->HrInit();
    if (SUCCEEDED(hr)) {
      HICON icon = nullptr;
      // PNG-backed icon resources can be decoded directly by User32. Bound decoded dimensions.
      if (png && size >= 33 && size <= 16384 &&
          std::memcmp(png, "\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR", 16) == 0) {
        auto valid_dimension = [](const uint8_t* p) {
          const unsigned pixels = (p[2] << 8) | p[3];
          return !p[0] && !p[1] && pixels >= 1 && pixels <= 256;
        };
        if (valid_dimension(png + 16) && valid_dimension(png + 20)) {
          icon = CreateIconFromResourceEx(png, static_cast<DWORD>(size), TRUE, 0x00030000,
                                          0, 0, LR_DEFAULTCOLOR);
        }
      }
      hr = taskbar->SetOverlayIcon(hwnd, icon, description);
      if (icon) DestroyIcon(icon);
    }
    taskbar->Release();
  }
  if (SUCCEEDED(init)) CoUninitialize();
  return hr;
} catch (...) { return E_FAIL; }

namespace {
constexpr UINT_PTR subclass_id = 1;
struct State {
  CoopTitlebarMetrics metrics;
  UINT dpi;
  double zoom_override = 0.0;
  LRESULT pressed_button = HTNOWHERE;
  std::vector<CoopCaptureRect> controls;
};

// Comctl32 v5 does not export GetWindowSubclass by name.
thread_local std::unordered_map<HWND, State> attached;

double effective_zoom(HWND hwnd, const State& s) noexcept {
  if (s.zoom_override > 0.0 && std::isfinite(s.zoom_override)) return s.zoom_override;
  const auto prop = reinterpret_cast<uintptr_t>(GetPropW(hwnd, L"CoopZoomMilli"));
  if (prop >= 2500 && prop <= 50000) return static_cast<double>(prop) / 10000.0;
  return 1.0;
}

int scaled_px(uint32_t dip, UINT dpi, double zoom) noexcept {
  if (zoom == 1.0) return MulDiv(static_cast<int>(dip), static_cast<int>(dpi), 96);
  return std::max(1, static_cast<int>(std::lround(
      static_cast<double>(dip) * zoom * static_cast<double>(dpi) / 96.0)));
}

UINT_PTR app_bar_message(DWORD msg, APPBARDATA* data) noexcept {
  using Fn = UINT_PTR(WINAPI*)(DWORD, PAPPBARDATA);
  static const Fn fn = []() -> Fn {
    HMODULE mod = LoadLibraryExW(L"shell32.dll", nullptr, LOAD_LIBRARY_SEARCH_SYSTEM32);
    return mod ? std::bit_cast<Fn>(GetProcAddress(mod, "SHAppBarMessage")) : nullptr;
  }();
  return fn && data ? fn(msg, data) : 0;
}

void inset_autohide_taskbar(RECT& rect, const MONITORINFO& monitor) noexcept {
  APPBARDATA state_data{};
  state_data.cbSize = sizeof(state_data);
  if ((app_bar_message(ABM_GETSTATE, &state_data) & ABS_AUTOHIDE) == 0) return;
  auto apply_edge = [&](UINT edge) {
    constexpr LONG inset = 2;
    if (edge == ABE_BOTTOM && rect.bottom == monitor.rcMonitor.bottom && rect.bottom - rect.top > inset)
      rect.bottom -= inset;
    else if (edge == ABE_TOP && rect.top == monitor.rcMonitor.top && rect.bottom - rect.top > inset)
      rect.top += inset;
    else if (edge == ABE_LEFT && rect.left == monitor.rcMonitor.left && rect.right - rect.left > inset)
      rect.left += inset;
    else if (edge == ABE_RIGHT && rect.right == monitor.rcMonitor.right && rect.right - rect.left > inset)
      rect.right -= inset;
  };
  bool matched = false;
  for (UINT edge : {UINT(ABE_BOTTOM), UINT(ABE_TOP), UINT(ABE_LEFT), UINT(ABE_RIGHT)}) {
    APPBARDATA bar{};
    bar.cbSize = sizeof(bar);
    bar.uEdge = edge;
    bar.rc = monitor.rcMonitor;
    if (app_bar_message(ABM_GETAUTOHIDEBAREX, &bar) != 0) {
      apply_edge(edge);
      matched = true;
    }
  }
  if (!matched && EqualRect(&monitor.rcWork, &monitor.rcMonitor)) {
    APPBARDATA pos{};
    pos.cbSize = sizeof(pos);
    RECT overlap{};
    if (app_bar_message(ABM_GETTASKBARPOS, &pos) != 0 &&
        IntersectRect(&overlap, &pos.rc, &monitor.rcMonitor)) {
      apply_edge(pos.uEdge);
    }
  }
}

bool extend(HWND hwnd, const State& state) noexcept {
  const double zoom = effective_zoom(hwnd, state);
  const MARGINS margins{0, 0, scaled_px(state.metrics.height_dip, state.dpi, zoom), 0};
  return SUCCEEDED(DwmExtendFrameIntoClientArea(hwnd, &margins));
}

void refresh(HWND hwnd) noexcept {
  SetWindowPos(hwnd, nullptr, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOSIZE |
               SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
}

LRESULT hit_test(HWND hwnd, LPARAM lp, const State& s) noexcept {
  POINT p{GET_X_LPARAM(lp), GET_Y_LPARAM(lp)};
  RECT r{};
  if (!GetWindowRect(hwnd, &r) || !PtInRect(&r, p)) return HTNOWHERE;
  const auto style = GetWindowLongPtrW(hwnd, GWL_STYLE);
  if ((style & WS_THICKFRAME) && !IsZoomed(hwnd)) {
    const int pad = GetSystemMetricsForDpi(SM_CXPADDEDBORDER, s.dpi);
    const int dx = GetSystemMetricsForDpi(SM_CXSIZEFRAME, s.dpi) + pad;
    const int dy = GetSystemMetricsForDpi(SM_CYSIZEFRAME, s.dpi) + pad;
    const bool left = p.x < r.left + dx, right = p.x >= r.right - dx;
    if (p.y < r.top + dy) return left ? HTTOPLEFT : right ? HTTOPRIGHT : HTTOP;
    if (p.y >= r.bottom - dy) return left ? HTBOTTOMLEFT : right ? HTBOTTOMRIGHT : HTBOTTOM;
    if (left || right) return left ? HTLEFT : HTRIGHT;
  }
  const double zoom = effective_zoom(hwnd, s);
  const int height = scaled_px(s.metrics.height_dip, s.dpi, zoom);
  if (!ScreenToClient(hwnd, &p) || !GetClientRect(hwnd, &r) || !PtInRect(&r, p) ||
      p.y >= height) return HTCLIENT;
  const int width = scaled_px(s.metrics.caption_buttons_width_dip, s.dpi, zoom);
  const int offset = r.right - 1 - p.x;
  if (offset < width) {
    if (offset * 3 < width) return (style & WS_SYSMENU) ? HTCLOSE : HTCLIENT;
    if (offset * 3 < width * 2) return (style & WS_MAXIMIZEBOX) ? HTMAXBUTTON : HTCLIENT;
    return (style & WS_MINIMIZEBOX) ? HTMINBUTTON : HTCLIENT;
  }
  const double denom = static_cast<double>(s.dpi) * zoom;
  const auto x = static_cast<int64_t>(static_cast<double>(p.x) * 96.0 / denom);
  const auto y = static_cast<int64_t>(static_cast<double>(p.y) * 96.0 / denom);
  for (const auto& c : s.controls) {
    if (x >= c.x && x - c.x < c.width && y >= c.y && y - c.y < c.height) return HTCLIENT;
  }
  return HTCAPTION;
}

LRESULT CALLBACK process(HWND hwnd, UINT msg, WPARAM wp, LPARAM lp, UINT_PTR id,
                         DWORD_PTR) noexcept {
  try {
    auto it = attached.find(hwnd);
    if (it == attached.end()) {
      if (msg == WM_NCDESTROY) RemoveWindowSubclass(hwnd, process, id);
      return DefSubclassProc(hwnd, msg, wp, lp);
    }
    auto& state = it->second;
    switch (msg) {
      case WM_NCCALCSIZE: {
        if (!lp) return DefSubclassProc(hwnd, msg, wp, lp);
        auto& rect = *reinterpret_cast<RECT*>(lp);
        const RECT proposed = rect;
        DefSubclassProc(hwnd, msg, wp, lp);
        rect.top = proposed.top;
        if (IsZoomed(hwnd)) {
          MONITORINFO monitor{};
          monitor.cbSize = sizeof(monitor);
          if (GetMonitorInfoW(MonitorFromRect(&proposed, MONITOR_DEFAULTTONEAREST), &monitor)) {
            IntersectRect(&rect, &proposed, &monitor.rcWork);
            inset_autohide_taskbar(rect, monitor);
          }
        }
        return 0;
      }
      case WM_NCHITTEST:
        return hit_test(hwnd, lp, state);
      case WM_DPICHANGED: {
        state.dpi = HIWORD(wp) ? HIWORD(wp) : 96;
        extend(hwnd, state);
        if (const auto* rect = reinterpret_cast<const RECT*>(lp)) {
          SetWindowPos(hwnd, nullptr, rect->left, rect->top, rect->right - rect->left,
                       rect->bottom - rect->top, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        return 0;
      }
      case WM_DWMCOMPOSITIONCHANGED:
        extend(hwnd, state);
        break;
      case WM_NCLBUTTONDOWN:
        if (wp == HTMINBUTTON || wp == HTMAXBUTTON || wp == HTCLOSE) {
          state.pressed_button = static_cast<LRESULT>(wp);
          return 0;
        }
        break;
      case WM_NCLBUTTONUP:
        if (state.pressed_button != HTNOWHERE) {
          const LRESULT pressed = std::exchange(state.pressed_button, HTNOWHERE);
          if (hit_test(hwnd, lp, state) == pressed) {
            if (pressed == HTMINBUTTON) PostMessageW(hwnd, WM_SYSCOMMAND, SC_MINIMIZE, 0);
            else if (pressed == HTMAXBUTTON)
              PostMessageW(hwnd, WM_SYSCOMMAND, IsZoomed(hwnd) ? SC_RESTORE : SC_MAXIMIZE, 0);
            else if (pressed == HTCLOSE) PostMessageW(hwnd, WM_CLOSE, 0, 0);
          }
          return 0;
        }
        break;
      case WM_NCMOUSEMOVE: {
        TRACKMOUSEEVENT event{sizeof(event), TME_NONCLIENT | TME_LEAVE, hwnd, 0};
        TrackMouseEvent(&event);
        break;
      }
      case WM_NCMOUSELEAVE:
      case WM_CAPTURECHANGED:
      case WM_CANCELMODE:
        state.pressed_button = HTNOWHERE;
        if (msg == WM_NCMOUSELEAVE) InvalidateRect(hwnd, nullptr, FALSE);
        break;
      case WM_NCDESTROY:
        RemoveWindowSubclass(hwnd, process, id);
        attached.erase(hwnd);
        break;
    }
    return DefSubclassProc(hwnd, msg, wp, lp);
  } catch (...) {
    return DefSubclassProc(hwnd, msg, wp, lp);
  }
}

bool owner(HWND hwnd) noexcept {
  return GetWindowThreadProcessId(hwnd, nullptr) == GetCurrentThreadId();
}

State* lookup(HWND hwnd) noexcept {
  if (!owner(hwnd)) return nullptr;
  auto it = attached.find(hwnd);
  return it == attached.end() ? nullptr : &it->second;
}
}  // namespace
#endif

extern "C" CoopOsStatus coop_titlebar_attach_subclass(
    void* handle, const CoopTitlebarMetrics* m) noexcept {
  if (!handle || !valid(m)) return COOP_OS_INVALID_ARGUMENT;
#ifdef _WIN32
  try {
    auto hwnd = static_cast<HWND>(handle);
    if (!owner(hwnd)) return COOP_OS_PERMISSION_DENIED;
    auto [it, inserted] = attached.try_emplace(hwnd);
    if (!inserted) return COOP_OS_INVALID_ARGUMENT;
    auto& state = it->second;
    state.metrics = *m;
    state.dpi = std::max<UINT>(GetDpiForWindow(hwnd), 96);
    if (!SetWindowSubclass(hwnd, process, subclass_id, 0)) {
      attached.erase(it);
      return COOP_OS_INTERNAL;
    }
    if (!extend(hwnd, state)) {
      coop_titlebar_detach_subclass(hwnd);
      return COOP_OS_INTERNAL;
    }
    refresh(hwnd);
    return COOP_OS_OK;
  } catch (...) {
    return COOP_OS_INTERNAL;
  }
#else
  return COOP_OS_UNSUPPORTED;
#endif
}

extern "C" CoopOsStatus coop_titlebar_update_metrics(
    void* handle, const CoopTitlebarMetrics* m) noexcept {
  if (!handle || !valid(m)) return COOP_OS_INVALID_ARGUMENT;
#ifdef _WIN32
  try {
    auto hwnd = static_cast<HWND>(handle);
    auto* state = lookup(hwnd);
    if (!state) return COOP_OS_WINDOW_CHANGED;
    state->metrics = *m;
    if (!extend(hwnd, *state)) return COOP_OS_INTERNAL;
    InvalidateRect(hwnd, nullptr, FALSE);
    return COOP_OS_OK;
  } catch (...) {
    return COOP_OS_INTERNAL;
  }
#else
  return COOP_OS_UNSUPPORTED;
#endif
}

extern "C" CoopOsStatus coop_titlebar_set_zoom(void* handle, double zoom) noexcept {
  if (!handle || !std::isfinite(zoom) || zoom <= 0.0) return COOP_OS_INVALID_ARGUMENT;
#ifdef _WIN32
  try {
    auto hwnd = static_cast<HWND>(handle);
    auto* state = lookup(hwnd);
    if (!state) return COOP_OS_WINDOW_CHANGED;
    state->zoom_override = std::clamp(zoom, 0.25, 5.0);
    if (!extend(hwnd, *state)) return COOP_OS_INTERNAL;
    InvalidateRect(hwnd, nullptr, FALSE);
    return COOP_OS_OK;
  } catch (...) {
    return COOP_OS_INTERNAL;
  }
#else
  return COOP_OS_UNSUPPORTED;
#endif
}

extern "C" CoopOsStatus coop_titlebar_set_controls(
    void* handle, const CoopCaptureRect* controls, size_t count) noexcept {
  if (!handle || (count && !controls) || count > 4096) return COOP_OS_INVALID_ARGUMENT;
#ifdef _WIN32
  try {
    auto* state = lookup(static_cast<HWND>(handle));
    if (!state) return COOP_OS_WINDOW_CHANGED;
    if (count) state->controls.assign(controls, controls + count);
    else state->controls.clear();
    return COOP_OS_OK;
  } catch (...) {
    return COOP_OS_INTERNAL;
  }
#else
  return COOP_OS_UNSUPPORTED;
#endif
}

extern "C" CoopOsStatus coop_titlebar_detach_subclass(void* handle) noexcept {
  if (!handle) return COOP_OS_INVALID_ARGUMENT;
#ifdef _WIN32
  try {
    auto hwnd = static_cast<HWND>(handle);
    auto* state = lookup(hwnd);
    if (!state) return COOP_OS_WINDOW_CHANGED;
    if (!RemoveWindowSubclass(hwnd, process, subclass_id)) return COOP_OS_INTERNAL;
    attached.erase(hwnd);
    const MARGINS margins{};
    DwmExtendFrameIntoClientArea(hwnd, &margins);
    refresh(hwnd);
    return COOP_OS_OK;
  } catch (...) {
    return COOP_OS_INTERNAL;
  }
#else
  return COOP_OS_UNSUPPORTED;
#endif
}

extern "C" CoopOsStatus coop_modifier_pair_down(uint32_t pair, uint8_t* down) noexcept {
  if (!down || pair > 3) return COOP_OS_INVALID_ARGUMENT;
  *down = 0;
#ifdef _WIN32
  try {
    constexpr int keys[][2] = {{VK_LSHIFT, VK_RSHIFT}, {VK_LCONTROL, VK_RCONTROL},
                               {VK_LMENU, VK_RMENU}, {VK_LWIN, VK_RWIN}};
    *down = (GetAsyncKeyState(keys[pair][0]) & GetAsyncKeyState(keys[pair][1]) & 0x8000) != 0;
    return COOP_OS_OK;
  } catch (...) {
    return COOP_OS_INTERNAL;
  }
#else
  return COOP_OS_UNSUPPORTED;
#endif
}
