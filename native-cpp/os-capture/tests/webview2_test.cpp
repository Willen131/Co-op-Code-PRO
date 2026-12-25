// Standalone Windows test. Include the private STA helper to simulate late completion.
#include "../src/webview2.cpp"
#include "webview2_mocks.inc"
#include <cstdio>
#include <limits>
#include <thread>

#define CHECK(condition) do { if (!(condition)) { \
  std::fprintf(stderr, "line %d: %s\n", __LINE__, #condition); std::exit(1); \
} } while (false)

namespace {
void late_completion() {
  ComPtr<EnvironmentHandler> late;
  ComPtr<ICoreWebView2Environment> result;
  const auto status = complete<EnvironmentHandler, env_id>(result, [&](auto* handler) {
    late = handler;
    PostQuitMessage(42);
    return S_OK;
  });
  MSG quit{};
  CHECK(status == E_ABORT && !result);
  CHECK(PeekMessageW(&quit, nullptr, WM_QUIT, WM_QUIT, PM_REMOVE) && quit.wParam == 42);
  CHECK(late->Invoke(E_ABORT, nullptr) == E_ABORT);
}
bool resolve(const void*, PCWSTR, size_t, Asset* out) {
  static constexpr BYTE html[] = "<!doctype html><meta charset=utf-8><title>Test</title>";
  *out = {html, sizeof(html) - 1, L"text/html"};
  return true;
}

struct Inbox {
  mutable std::string json;
  mutable int32_t failed = -1;
};

// Exercise the COM callback and stale-event guard without crashing a browser.
struct RendererFailure final : ICoreWebView2ProcessFailedEventArgs {
  HRESULT STDMETHODCALLTYPE QueryInterface(REFIID, void**) override { return E_NOINTERFACE; }
  ULONG STDMETHODCALLTYPE AddRef() override { return 2; }
  ULONG STDMETHODCALLTYPE Release() override { return 1; }
  HRESULT STDMETHODCALLTYPE get_ProcessFailedKind(COREWEBVIEW2_PROCESS_FAILED_KIND* kind) override {
    *kind = COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED;
    return S_OK;
  }
};

void failed(const void* context, int32_t kind) {
  static_cast<const Inbox*>(context)->failed = kind;
}

void receive(const void* context, const uint8_t* data, size_t length) {
  auto& inbox = *static_cast<const Inbox*>(context);
  inbox.json.assign(reinterpret_cast<const char*>(data), length);
}

void wait_for(Inbox& inbox, std::string_view expected) {
  const auto deadline = GetTickCount64() + 10000;
  while (inbox.json.empty()) {
    const auto now = GetTickCount64();
    CHECK(now < deadline);
    CHECK(MsgWaitForMultipleObjectsEx(0, nullptr, static_cast<DWORD>(deadline - now),
                                     QS_ALLINPUT, MWMO_INPUTAVAILABLE) == WAIT_OBJECT_0);
    MSG msg{};
    if (PeekMessageW(&msg, nullptr, 0, 0, PM_REMOVE)) {
      TranslateMessage(&msg);
      DispatchMessageW(&msg);
    }
  }
  CHECK(inbox.json == expected);
  inbox.json.clear();
}

void check_bounds(HWND window, Owner* host) {
  RECT bounds{}, client{};
  CHECK(GetClientRect(window, &client));
  CHECK(SUCCEEDED((*host)->controller->get_Bounds(&bounds)));
  CHECK(EqualRect(&client, &bounds));
}

void surface_theme(HWND window, PCWSTR id, bool dark) {
  wchar_t folder[1024]{};
  CHECK(GetFullPathNameW(dark ? L"webview-test-chat" : L"webview-test-preview", 1024, folder, nullptr));
  CHECK(SUCCEEDED(coop_surface_apply(window, id, folder, nullptr, 0, 0, 400, 200, 1, 0, dark)));
  auto slot = surfaces::slots.at(id);
  CHECK(slot->dark == dark && !GetClassLongPtrW(slot->child, GCLP_HBRBACKGROUND));
  const auto deadline = GetTickCount64() + 15000;
  auto pump = [&] {
    const auto now = GetTickCount64();
    CHECK(!slot->closed && now < deadline);
    CHECK(MsgWaitForMultipleObjectsEx(0, nullptr, static_cast<DWORD>(deadline - now), QS_ALLINPUT,
                                     MWMO_INPUTAVAILABLE) == WAIT_OBJECT_0);
    MSG msg{};
    if (PeekMessageW(&msg, nullptr, 0, 0, PM_REMOVE)) DispatchMessageW(&msg);
  };
  while (!slot->view) pump();
  CHECK(!(GetWindowLongW(slot->child, GWL_STYLE) & WS_VISIBLE));
  CHECK(SendMessageW(slot->child, WM_ERASEBKGND, 0, 0) == 1);
  ComPtr<ICoreWebView2Controller2> ctrl;
  CHECK(SUCCEEDED(slot->controller->QueryInterface(IID_ICoreWebView2Controller2,
      reinterpret_cast<void**>(ctrl.GetAddressOf()))));
  ComPtr<ICoreWebView2_13> view;
  CHECK(SUCCEEDED(slot->view->QueryInterface(IID_ICoreWebView2_13,
      reinterpret_cast<void**>(view.GetAddressOf()))));
  ComPtr<ICoreWebView2Profile> profile;
  CHECK(SUCCEEDED(view->get_Profile(&profile)));
  auto verify = [&](bool expected) {
    COREWEBVIEW2_COLOR color{};
    COREWEBVIEW2_PREFERRED_COLOR_SCHEME scheme{};
    CHECK(SUCCEEDED(ctrl->get_DefaultBackgroundColor(&color)));
    CHECK(SUCCEEDED(profile->get_PreferredColorScheme(&scheme)));
    CHECK(color.A == 255 && color.R == (expected ? 24 : 248));
    CHECK(scheme == (expected ? COREWEBVIEW2_PREFERRED_COLOR_SCHEME_DARK : COREWEBVIEW2_PREFERRED_COLOR_SCHEME_LIGHT));
  };
  verify(dark);
  CHECK(SUCCEEDED(coop_surface_apply(window, id, folder, L"data:text/html,<title>Ready</title>", 0, 0, 400, 200, 1, 0, dark)));
  while (!slot->ready) pump();
  CHECK(GetWindowLongW(slot->child, GWL_STYLE) & WS_VISIBLE);
  static int clicks = 0;
  coop_surface_notify(nullptr, [] { ++clicks; });
  for (auto msg : {WM_LBUTTONDOWN, WM_RBUTTONDOWN}) {
    const auto before = clicks;
    SendMessageW(slot->child, msg, 0, 0);
    CHECK(clicks > before);
  }
  coop_surface_notify(nullptr, nullptr);
  RECT cut{10,10,60,50};
  CHECK(SUCCEEDED(coop_surface_clip(id, &cut, 1)));
  auto region = CreateRectRgn(0,0,0,0);
  CHECK(GetWindowRgn(slot->child,region) != ERROR);
  CHECK(!PtInRegion(region,20,20) && PtInRegion(region,80,80));
  DeleteObject(region);
  CHECK(SUCCEEDED(coop_surface_theme(id, !dark)));
  verify(!dark);
  CHECK(slot->focus_registered && slot->zoom_registered &&
        slot->process_failed_registered && slot->navigation_registered);
  CHECK(coop_surface_zoom(id, std::numeric_limits<double>::quiet_NaN()) == E_INVALIDARG);
  CHECK(coop_surface_zoom(id, -1.0) == E_INVALIDARG);
  slot->close();
  CHECK(!slot->focus_registered && !slot->zoom_registered &&
        !slot->process_failed_registered && !slot->navigation_registered);
}

void round_trip(Owner* host, PCWSTR entry, Inbox& inbox) {
  HWND window = CreateWindowExW(WS_EX_TOOLWINDOW, L"STATIC", L"Test", WS_OVERLAPPEDWINDOW,
      -20000, -20000, 900, 500, nullptr, nullptr, nullptr, nullptr);
  CHECK(window);
  constexpr auto script = LR"(
    chrome.webview.addEventListener('message', async e => {
      const reply = e.data === 'permission' ? await Notification.requestPermission() : e.data;
      chrome.webview.postMessage(reply);
    });
    chrome.webview.postMessage(location.pathname);
  )";
  CHECK(SUCCEEDED(coop_webview_mount(host, window, entry, script)));
  CHECK(FAILED(coop_webview_mount(host, window, entry, script)));
  CHECK((*host)->accelerator_registered && (*host)->context_menu_registered &&
        (*host)->navigation_registered && (*host)->zoom_registered);
  // Safe zoom bounds & NaN/negative/unmounted fallback to 1.0.
  CHECK(coop_window_zoom(nullptr, 0.0) == 1.0);
  CHECK(coop_window_zoom(window, 0.0) == 1.0);
  CHECK(coop_window_zoom(window, std::numeric_limits<double>::quiet_NaN()) == 1.0);
  CHECK(coop_window_zoom(window, -1.0) == 1.0);
  // Zero idle power: minimize & hide suspend controller; restore resumes.
  SendMessageW(window, WM_SIZE, SIZE_MINIMIZED, 0);
  BOOL vis = TRUE;
  CHECK((*host)->idle_suspended && SUCCEEDED((*host)->controller->get_IsVisible(&vis)) && !vis);
  SendMessageW(window, WM_SIZE, SIZE_RESTORED, MAKELPARAM(900, 500));
  CHECK(!(*host)->idle_suspended && SUCCEEDED((*host)->controller->get_IsVisible(&vis)) && vis);
  SendMessageW(window, WM_SHOWWINDOW, FALSE, 0);
  CHECK((*host)->idle_suspended && SUCCEEDED((*host)->controller->get_IsVisible(&vis)) && !vis);
  SendMessageW(window, WM_SHOWWINDOW, TRUE, 0);
  CHECK(!(*host)->idle_suspended && SUCCEEDED((*host)->controller->get_IsVisible(&vis)) && vis);
  wait_for(inbox, "\"/\"");
  surface_theme(window, L"preview:test", false);
  surface_theme(window, L"webchat:test", true);
  check_bounds(window, host);
  CHECK(SetWindowPos(window, nullptr, 0, 0, 480, 320, SWP_NOMOVE | SWP_NOACTIVATE | SWP_NOZORDER));
  check_bounds(window, host);
  CHECK(SUCCEEDED((*host)->controller->put_Bounds({0, 38, 100, 100})));
  RECT rect{};
  CHECK(GetWindowRect(window, &rect));
  SendMessageW(window, WM_DPICHANGED, MAKEWPARAM(144, 144), reinterpret_cast<LPARAM>(&rect));
  check_bounds(window, host);
  constexpr uint8_t invalid[] = {0xc0, 0x80};
  CHECK(FAILED(coop_webview_post_message(host, invalid, sizeof(invalid))));
  constexpr uint8_t nul[] = {'1', 0, '2'};
  CHECK(FAILED(coop_webview_post_message(host, nul, sizeof(nul))));
  constexpr char json[] = "{\"msg\":\"\xe6\xb5\x8b\xe8\xaf\x95\xf0\x9f\x99\x82\"}";
  CHECK(SUCCEEDED(coop_webview_post_message(host, reinterpret_cast<const uint8_t*>(json),
                                           sizeof(json) - 1)));
  wait_for(inbox, json);
  constexpr uint8_t permission[] = "\"permission\"";
  CHECK(SUCCEEDED(coop_webview_post_message(host, permission, sizeof(permission) - 1)));
  wait_for(inbox, "\"granted\"");
  auto navigate = [&](PCWSTR url) {
    return coop_webview_navigate(host, reinterpret_cast<const uint16_t*>(url));
  };
  CHECK(FAILED(navigate(L"http://127.0.0.1:8000@invalid/")));
  CHECK(FAILED(navigate(L"http://coop-code.localhost.invalid/")));
  CHECK(SUCCEEDED(navigate(L"http://coop-code.localhost/next")));
  wait_for(inbox, "\"/next\"");
  auto handler = failure_handler(*host);
  RendererFailure event;
  CHECK(SUCCEEDED(handler->Invoke((*host)->view.Get(), &event)));
  CHECK(inbox.failed == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED);
  inbox.failed = -1;
  CHECK(SUCCEEDED(coop_webview_prepare(host)));
  coop_webview_suspend(host);
  CHECK((*host)->standby && (*host)->parking && !(*host)->controller && workbench.expired());
  CHECK(!(*host)->accelerator_registered && !(*host)->context_menu_registered &&
        !(*host)->navigation_registered && !(*host)->zoom_registered);
  CHECK(SUCCEEDED(coop_webview_mount(host, window, entry, L"")));
  CHECK(!(*host)->standby && (*host)->controller);
  CHECK(SUCCEEDED(coop_webview_prepare(host)));
  coop_webview_close(host);
  CHECK(!(*host)->standby && !(*host)->parking && workbench.expired());
  CHECK(coop_window_zoom(window, 0.0) == 1.0);
  CHECK(SUCCEEDED(handler->Invoke(nullptr, &event)) && inbox.failed == -1);
  CHECK(FAILED(navigate(entry)));
  CHECK(DestroyWindow(window));
}
}  // namespace

int main(int argc, char** argv) {
  late_completion();
  mocks::test_shell_and_menu([](bool ok) { CHECK(ok); });
  CHECK(coop_surface_theme(nullptr, 1) == E_INVALIDARG);
  CHECK(coop_surface_zoom(nullptr, 1) == E_INVALIDARG);
  CHECK(coop_surface_zoom(L"", 1) == E_INVALIDARG);
  CHECK(coop_surface_clip(nullptr, nullptr, 0) == E_INVALIDARG);
  CHECK(coop_surface_clip(L"x", nullptr, 1) == E_INVALIDARG);
  coop_webview_close(nullptr);
  coop_webview_destroy(nullptr);
  CHECK(FAILED(coop_webview_set_callbacks(nullptr, nullptr, nullptr, nullptr)));
  constexpr auto name = L"WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS";
  CHECK(SetEnvironmentVariableW(name, L"--disable-gpu \"--Remote-Debugging-Port=1234\" "
                                    L"--remote-debugging-port 4567 --remote-debugging-port-other"));
  Owner* host = nullptr;
  wchar_t profile[1024]{};
  const auto size = GetFullPathNameW(L"webview-test-profile", 1024, profile, nullptr);
  CHECK(size && size < 1024);
  CHECK(SUCCEEDED(coop_webview_create(profile, nullptr, resolve, &host)));
  wchar_t flags[256]{};
  CHECK(GetEnvironmentVariableW(name, flags, 256) && std::wstring_view(flags) == L"--disable-gpu");
  Inbox inbox;
  CHECK(SUCCEEDED(coop_webview_set_callbacks(host, &inbox, receive, failed)));
  round_trip(host, L"http://coop-code.localhost/", inbox);
  if (argc == 2) {
    const std::string port(argv[1]);
    const auto gateway = L"http://127.0.0.1:" + std::wstring(port.begin(), port.end()) + L"/";
    round_trip(host, gateway.c_str(), inbox);
  }
  std::weak_ptr<Host> weak = *host;
  const auto dispatcher = (*host)->dispatcher;
  std::thread worker([host] { coop_webview_destroy(host); });
  worker.join();
  MSG msg{};
  CHECK(PeekMessageW(&msg, dispatcher, WM_CLOSE, WM_CLOSE, PM_REMOVE));
  DispatchMessageW(&msg);
  CHECK(!IsWindow(dispatcher) && weak.expired());

  // Early dispatcher teardown tombstones Host without freeing Owner* (no double-free / UAF).
  Owner* early = nullptr;
  CHECK(SUCCEEDED(coop_webview_create(profile, nullptr, resolve, &early)));
  std::weak_ptr<Host> early_weak = *early;
  const auto early_disp = (*early)->dispatcher;
  CHECK(DestroyWindow(early_disp));
  CHECK((*early)->tombstone.load() && !(*early)->assets && !(*early)->resolve);
  CHECK(coop_webview_set_callbacks(early, nullptr, nullptr, nullptr) == S_OK);
  coop_webview_destroy(early);
  CHECK(early_weak.expired());
}
