#include "capture_internal.h"
#include <dwmapi.h>
#include <algorithm>
#include <cstdint>
#include <cwchar>

namespace {
struct Progress {
  uint64_t copied = 0, total = 0;
  bool dark = false;
  UINT dpi = 96;
  HFONT font = nullptr;
};
thread_local Progress progress;

int px(int dip) { return MulDiv(dip, progress.dpi, 96); }

void set_dpi(UINT dpi) {
  progress.dpi = dpi ? dpi : 96;
  auto font = CreateFontW(-px(17),0,0,0,FW_MEDIUM,FALSE,FALSE,FALSE,DEFAULT_CHARSET,
      OUT_DEFAULT_PRECIS,CLIP_DEFAULT_PRECIS,CLEARTYPE_QUALITY,DEFAULT_PITCH,L"Segoe UI");
  if (font) {
    if (progress.font) DeleteObject(progress.font);
    progress.font = font;
  }
}

void fill(HDC dc, RECT rect, COLORREF color) {
  SetDCBrushColor(dc, color);
  FillRect(dc, &rect, static_cast<HBRUSH>(GetStockObject(DC_BRUSH)));
}

void release_font() noexcept {
  if (progress.font) {
    DeleteObject(progress.font);
    progress.font = nullptr;
  }
}

unsigned compute_percent(uint64_t done, uint64_t total) noexcept {
  if (!total) return 0;
  if (done >= total) return 100;
  if (done <= UINT64_MAX / 100) return static_cast<unsigned>((done * 100) / total);
  const uint64_t scaled = total / 100;
  return scaled ? static_cast<unsigned>(std::min<uint64_t>(100, done / scaled)) : 100;
}

LRESULT CALLBACK migration_proc(HWND hwnd, UINT msg, WPARAM w, LPARAM l) noexcept {
  try {
    if (msg == WM_CREATE) {
      set_dpi(GetDpiForWindow(hwnd));
      const BOOL dark = progress.dark;
      const DWORD round = 2; // DWMWCP_ROUND on Windows 11, ignored by older DWM.
      DwmSetWindowAttribute(hwnd, 33, &round, sizeof(round));
      DwmSetWindowAttribute(hwnd, 20, &dark, sizeof(dark));
      return 0;
    }
    if (msg == WM_DPICHANGED) {
      set_dpi(HIWORD(w));
      if (const auto* rect = reinterpret_cast<const RECT*>(l)) {
        SetWindowPos(hwnd, nullptr, rect->left, rect->top, px(422), px(130),
                     SWP_NOACTIVATE | SWP_NOZORDER);
      }
      InvalidateRect(hwnd, nullptr, FALSE);
      return 0;
    }
    if (msg == WM_DESTROY) {
      release_font();
      return 0;
    }
    if (msg == WM_CLOSE) return 0;
    if (msg == WM_ERASEBKGND) return 1;
    if (msg != WM_PAINT) return DefWindowProcW(hwnd, msg, w, l);
    PAINTSTRUCT paint{};
    HDC dc = BeginPaint(hwnd, &paint);
    const auto done = progress.copied, total = progress.total;
    const bool dark = progress.dark;
    RECT area{};
    GetClientRect(hwnd, &area);
    fill(dc, area, dark ? RGB(28,28,31) : RGB(248,248,249));
    SetBkMode(dc, TRANSPARENT);
    SetTextColor(dc, dark ? RGB(240,240,242) : RGB(30,30,35));
    const HGDIOBJ old = progress.font ? SelectObject(dc, progress.font) : nullptr;
    const bool zh = PRIMARYLANGID(GetUserDefaultUILanguage()) == LANG_CHINESE;
    RECT title{px(24),px(20),px(396),px(54)};
    DrawTextW(dc, zh ? L"Co-op Code   ·   正在迁移数据" : L"Co-op Code   ·   Migrating profile", -1, &title, DT_SINGLELINE);
    const unsigned percent = compute_percent(done, total);
    RECT bar{px(24),px(62),px(396),px(68)};
    fill(dc, bar, dark ? RGB(63,63,69) : RGB(218,220,222));
    bar.right = bar.left + MulDiv(bar.right-bar.left, static_cast<int>(percent), 100);
    fill(dc, bar, dark ? RGB(70,204,161) : RGB(0,128,92));
    wchar_t text[96]{};
    if (total) std::swprintf(text, 96, L"%u%%     %.1f / %.1f MiB", percent,
                             static_cast<double>(done)/1048576, static_cast<double>(total)/1048576);
    RECT detail{px(24),px(84),px(396),px(118)};
    DrawTextW(dc, total ? text : zh ? L"正在准备…" : L"Preparing…", -1, &detail, DT_SINGLELINE);
    if (old && old != HGDI_ERROR) SelectObject(dc, old);
    EndPaint(hwnd, &paint);
    return 0;
  } catch (...) {
    return DefWindowProcW(hwnd, msg, w, l);
  }
}
}

extern "C" int coop_system_dark() noexcept {
  DWORD light = 1, size = sizeof(light);
  RegGetValueW(HKEY_CURRENT_USER, L"Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize",
               L"AppsUseLightTheme", RRF_RT_REG_DWORD, nullptr, &light, &size);
  return light == 0;
}

extern "C" HWND coop_migration_open() noexcept {
  try {
    WNDCLASSW cls{};
    cls.hInstance = GetModuleHandleW(nullptr);
    cls.lpszClassName = L"CoopProfileMigration";
    cls.lpfnWndProc = migration_proc;
    cls.hCursor = LoadCursorW(nullptr, MAKEINTRESOURCEW(32512));
    if (!RegisterClassW(&cls) && GetLastError() != ERROR_CLASS_ALREADY_EXISTS) return nullptr;
    release_font();
    progress = {0, 0, coop_system_dark() != 0, 96, nullptr};
    auto previous = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    progress.dpi = GetDpiForSystem();
    if (!progress.dpi) progress.dpi = 96;
    RECT work{};
    SystemParametersInfoW(SPI_GETWORKAREA, 0, &work, 0);
    auto hwnd = CreateWindowExW(WS_EX_APPWINDOW, cls.lpszClassName, L"Co-op Code",
        WS_POPUP | WS_BORDER, (work.left + work.right - px(422)) / 2,
        (work.top + work.bottom - px(130)) / 2, px(422), px(130),
        nullptr, nullptr, cls.hInstance, nullptr);
    if (previous) SetThreadDpiAwarenessContext(previous);
    if (!hwnd) {
      release_font();
      return nullptr;
    }
    ShowWindow(hwnd, SW_SHOWNORMAL);
    UpdateWindow(hwnd);
    return hwnd;
  } catch (...) {
    release_font();
    return nullptr;
  }
}

extern "C" void coop_migration_update(HWND hwnd, uint64_t done, uint64_t total) noexcept {
  try {
    if (!hwnd) return;
    if (progress.copied != done || progress.total != total) {
      progress.copied = done;
      progress.total = total;
      InvalidateRect(hwnd, nullptr, FALSE);
    }
    MSG msg{};
    while (PeekMessageW(&msg, hwnd, 0, 0, PM_REMOVE)) {
      TranslateMessage(&msg);
      DispatchMessageW(&msg);
    }
  } catch (...) {
  }
}

extern "C" void coop_migration_close(HWND hwnd) noexcept {
  try {
    if (hwnd) DestroyWindow(hwnd);
  } catch (...) {
  }
}
