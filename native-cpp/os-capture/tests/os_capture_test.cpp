#ifdef _WIN32
#define _WIN32_WINNT 0x0A00
#define NTDDI_VERSION 0x0A000004
#include <windows.h>
#include <thread>
#include "../src/uia_timeout.h"
#elif defined(__linux__)
#include "../src/linux_png.h"
#endif
#include "coop_os_capture.h"
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <limits>
#include <string>
#include <string_view>

#define CHECK(condition) do { if (!(condition)) { \
  std::fprintf(stderr, "line %d: %s\n", __LINE__, #condition); std::exit(1); \
} } while (false)

#ifdef _WIN32
void test_uia_deadline(const CoopWindowMetadata& meta) {
  using namespace std::chrono_literals;
  CoopCapturedBuffer json{};
  uint32_t nodes{};
  uint8_t truncated{};
  // Deliberately do not pump this window's messages during the UIA call.
  const auto start = uia::Clock::now();
  CHECK(uia::run(meta, json, nodes, truncated, 150ms) == COOP_OS_TIMEOUT);
  CHECK(uia::Clock::now() - start < 1s);
  CHECK(!json.data && !nodes && !truncated);
  auto stale = meta;
  ++stale.process_id;
  CHECK(uia::run(stale, json, nodes, truncated, 1s) == COOP_OS_WINDOW_CHANGED);
  CHECK(!json.data && !nodes && !truncated);
}

int main() {
  SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
  HWND hwnd = CreateWindowExW(WS_EX_TOOLWINDOW, L"STATIC", L"Capture \"fixture\"",
      WS_OVERLAPPEDWINDOW, -20000, -20000, 3200, 1000, nullptr, nullptr, nullptr, nullptr);
  CHECK(hwnd);
  CHECK(CreateWindowExW(0, L"EDIT", L"not-for-export", WS_CHILD | WS_VISIBLE | ES_PASSWORD,
                        40, 100, 120, 40, hwnd, nullptr, nullptr, nullptr));
  CoopTitlebarMetrics metrics{38, 138, 0xff000000, 0xf1f1f3};
  CHECK(coop_titlebar_attach_subclass(hwnd, &metrics) == COOP_OS_OK);
  CHECK(coop_titlebar_attach_subclass(hwnd, &metrics) == COOP_OS_INVALID_ARGUMENT);
  CoopCaptureRect control{40, 0, 50, 38};
  CHECK(coop_titlebar_set_controls(hwnd, &control, 1) == COOP_OS_OK);
  RECT client{};
  CHECK(GetClientRect(hwnd, &client));
  auto hit = [&](int dip) {
    POINT p{MulDiv(dip, GetDpiForWindow(hwnd), 96), MulDiv(24, GetDpiForWindow(hwnd), 96)};
    if (dip < 0) p.x += client.right;
    CHECK(ClientToScreen(hwnd, &p));
    return SendMessageW(hwnd, WM_NCHITTEST, 0, MAKELPARAM(p.x, p.y));
  };
  CHECK(hit(-23) == HTCLOSE);
  CHECK(hit(-69) == HTMAXBUTTON);
  CHECK(hit(-115) == HTMINBUTTON);
  CHECK(hit(60) == HTCLIENT);
  CHECK(hit(120) == HTCAPTION);
  // Null LPARAM guard on WM_NCCALCSIZE and caption button down/up handling.
  SendMessageW(hwnd, WM_NCCALCSIZE, FALSE, 0);
  CHECK(SendMessageW(hwnd, WM_NCLBUTTONDOWN, HTMAXBUTTON, 0) == 0);
  SendMessageW(hwnd, WM_CANCELMODE, 0, 0);
  // Zoom-scaled hit testing and invalid zoom rejection.
  CHECK(coop_titlebar_set_zoom(hwnd, 0.0) == COOP_OS_INVALID_ARGUMENT);
  CHECK(coop_titlebar_set_zoom(hwnd, -1.0) == COOP_OS_INVALID_ARGUMENT);
  CHECK(coop_titlebar_set_zoom(hwnd, std::numeric_limits<double>::quiet_NaN()) ==
        COOP_OS_INVALID_ARGUMENT);
  CHECK(coop_titlebar_set_zoom(hwnd, 1.5) == COOP_OS_OK);
  {
    const auto dpi = GetDpiForWindow(hwnd);
    const int zoomed_h = static_cast<int>(std::lround(38.0 * 1.5 * dpi / 96.0));
    const int zoomed_btn = static_cast<int>(std::lround(69.0 * 1.5 * dpi / 96.0));
    POINT max_pt{client.right - zoomed_btn, zoomed_h - 1};
    POINT below_pt{client.right - zoomed_btn, zoomed_h};
    POINT drag_pt{static_cast<int>(std::lround(140.0 * 1.5 * dpi / 96.0)), zoomed_h - 1};
    CHECK(ClientToScreen(hwnd, &max_pt) && ClientToScreen(hwnd, &below_pt) &&
          ClientToScreen(hwnd, &drag_pt));
    CHECK(SendMessageW(hwnd, WM_NCHITTEST, 0, MAKELPARAM(max_pt.x, max_pt.y)) == HTMAXBUTTON);
    CHECK(SendMessageW(hwnd, WM_NCHITTEST, 0, MAKELPARAM(below_pt.x, below_pt.y)) == HTCLIENT);
    CHECK(SendMessageW(hwnd, WM_NCHITTEST, 0, MAKELPARAM(drag_pt.x, drag_pt.y)) == HTCAPTION);
  }
  CHECK(coop_titlebar_set_zoom(hwnd, 1.0) == COOP_OS_OK);
  RECT original{};
  CHECK(GetWindowRect(hwnd, &original));
  const auto original_dpi = GetDpiForWindow(hwnd);
  for (int reported : {96, 120, 144, 192, 0}) {
    const int dpi = reported ? reported : 96;
    RECT suggested = original;
    suggested.right = suggested.left + 600 + dpi;
    suggested.bottom = suggested.top + 450;
    SendMessageW(hwnd, WM_DPICHANGED, MAKEWPARAM(reported, reported),
                 reinterpret_cast<LPARAM>(&suggested));
    RECT actual{};
    CHECK(GetWindowRect(hwnd, &actual) && EqualRect(&suggested, &actual));
    CHECK(GetClientRect(hwnd, &client));
    POINT edge{client.right - MulDiv(69, dpi, 96), MulDiv(38, dpi, 96)};
    CHECK(ClientToScreen(hwnd, &edge));
    CHECK(SendMessageW(hwnd, WM_NCHITTEST, 0, MAKELPARAM(edge.x, edge.y - 1)) == HTMAXBUTTON);
    CHECK(SendMessageW(hwnd, WM_NCHITTEST, 0, MAKELPARAM(edge.x, edge.y)) == HTCLIENT);
  }
  SendMessageW(hwnd, WM_DPICHANGED, MAKEWPARAM(original_dpi, original_dpi),
               reinterpret_cast<LPARAM>(&original));
  ShowWindow(hwnd, SW_SHOWNOACTIVATE);
  CHECK(SetWindowPos(hwnd, nullptr, 0, 0, 3200, 1000,
                     SWP_NOMOVE | SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOSENDCHANGING));

  CoopWindowMetadata meta{};
  CoopCapturedBuffer png{}, json{};
  CHECK(coop_capture_window(reinterpret_cast<uintptr_t>(hwnd), &meta, &png) == COOP_OS_OK);
  CHECK(meta.process_id == GetCurrentProcessId());
  CHECK(meta.image_width == 2560 && meta.image_height == 800);
  CHECK(png.size_bytes > 24);
  CHECK(std::string_view(reinterpret_cast<char*>(png.data), 8) == "\x89PNG\r\n\x1a\n");
  CHECK(png.data[18] == 10 && png.data[19] == 0 && png.data[22] == 3 && png.data[23] == 32);
  CHECK(coop_capture_buffer_free(&png) == COOP_OS_OK && !png.data && !png.size_bytes);
  uint32_t nodes{};
  std::wstring title = L"Capture \"fixture\"";
  title.resize(1023, L'\u4e2d');
  title += L"\U0001f303";
  title.append(12000, L'\u6587');
  CHECK(SetWindowTextW(hwnd, title.c_str()));
  uint8_t truncated{};
  test_uia_deadline(meta);
  std::jthread inspect([&] {
    CHECK(coop_uia_extract_tree(&meta, &json, &nodes, &truncated) == COOP_OS_OK);
    CHECK(PostMessageW(hwnd, WM_APP, 0, 0));
  });
  MSG msg{};
  while (GetMessageW(&msg, nullptr, 0, 0) > 0 && msg.message != WM_APP) DispatchMessageW(&msg);
  inspect.join();
  CHECK(nodes && !truncated && json.size_bytes > 2);
  std::string_view text(reinterpret_cast<char*>(json.data), json.size_bytes);
  CHECK(text.find("not-for-export") == text.npos);
  CHECK(text.find("Capture \\\"fixture\\\"") != text.npos);
  CHECK(text.find("\xe4\xb8\xad") != text.npos && text.find("\xef\xbf\xbd") == text.npos);
  CHECK(text.size() < COOP_UIA_MAX_UTF8_BYTES);
  std::printf("UIA visited %u, JSON bytes %zu\n", nodes, text.size());
  CHECK(coop_capture_buffer_free(&json) == COOP_OS_OK);
  ++meta.process_id;
  CHECK(coop_uia_extract_tree(&meta, &json, &nodes, &truncated) == COOP_OS_WINDOW_CHANGED);
  CHECK(!json.data && !nodes && !truncated);
  CHECK(coop_capture_buffer_free(&meta.title_utf8) == COOP_OS_OK);
  CHECK(coop_titlebar_detach_subclass(hwnd) == COOP_OS_OK);
  CHECK(coop_titlebar_attach_subclass(hwnd, &metrics) == COOP_OS_OK);
  CHECK(DestroyWindow(hwnd));
  CHECK(coop_titlebar_detach_subclass(hwnd) == COOP_OS_WINDOW_CHANGED);
}
#elif defined(__linux__)
int main() {
  // The signature alone does not establish the type or length of the first chunk.
  using namespace std::string_view_literals;
  std::string header{"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"
                     "\0\0\0\x02\0\0\0\x03\x08\x06\0\0\0"
                     "\0\0\0\0\0\0\0\0IEND\xae\x42\x60\x82"sv};
  uint32_t width{}, height{};
  CHECK(parse_png_ihdr(header, width, height) && width == 2 && height == 3);
  header[12] = 'X';
  CHECK(!parse_png_ihdr(header, width, height));
  header[12] = 'I';
  header[11] = 12;
  header.erase(32, 1);  // Keep IEND aligned with the shorter declared length.
  CHECK(!parse_png_ihdr(header, width, height));

  for (auto name : {"SNAP", "FLATPAK_ID", "NIRI_SOCKET", "HYPRLAND_INSTANCE_SIGNATURE",
                    "KDE_FULL_SESSION", "XDG_CURRENT_DESKTOP"}) unsetenv(name);
  auto detect = [] {
    CoopLinuxCaptureBackend backend{};
    CHECK(coop_detect_linux_backend(&backend) == COOP_OS_OK);
    return backend;
  };
  setenv("XDG_SESSION_TYPE", "wayland", 1);
  CHECK(detect() == COOP_LINUX_WAYLAND_PORTAL);
  setenv("XDG_CURRENT_DESKTOP", "ubuntu:GNOME", 1);
  CHECK(detect() == COOP_LINUX_GNOME_EXTENSION);
  setenv("XDG_CURRENT_DESKTOP", "KDE", 1);
  CHECK(detect() == COOP_LINUX_KDE_SCREEN_SHOT_2);
  setenv("NIRI_SOCKET", "/nonexistent/socket", 1);
  CHECK(detect() == COOP_LINUX_NIRI);
  CoopWindowMetadata meta{};
  CoopCapturedBuffer png{};
  CHECK(coop_capture_foreground_window(COOP_LINUX_NIRI, &meta, &png) == COOP_OS_UNSUPPORTED);
  CHECK(!png.data && !meta.title_utf8.data);
  setenv("HYPRLAND_INSTANCE_SIGNATURE", "test", 1);
  CHECK(detect() == COOP_LINUX_HYPRLAND);
  setenv("XDG_SESSION_TYPE", "x11", 1);
  CHECK(detect() == COOP_LINUX_X11);
}
#else
#error "os_capture_test is only supported on Windows and Linux"
#endif
