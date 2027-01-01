// Standalone Windows test. Include the private STA helper to simulate late completion.
#include "../src/webview2.cpp"
#include "webview2_mocks.inc"
#include <chrono>
#include <cstdio>
#include <filesystem>
#include <limits>
#include <thread>
#include <vector>

#define CHECK(condition) do { if (!(condition)) { \
  std::fprintf(stderr, "line %d: %s\n", __LINE__, #condition); std::exit(1); \
} } while (false)

namespace {
#include "webview2_drop_test.inc"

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

struct TestProfiles {
  std::filesystem::path root;
  std::vector<std::unique_ptr<void, decltype(&CloseHandle)>> browsers;
  TestProfiles() {
    GUID id{};
    wchar_t name[40]{};
    CHECK(SUCCEEDED(CoCreateGuid(&id)) && StringFromGUID2(id, name, 40));
    root = std::filesystem::temp_directory_path() / (std::wstring(L"coop-webview2-") + name);
    CHECK(std::filesystem::create_directory(root));
  }
  void track(ICoreWebView2* view) {
    UINT32 pid{};
    CHECK(SUCCEEDED(view->get_BrowserProcessId(&pid)) && pid);
    auto process = OpenProcess(SYNCHRONIZE, FALSE, pid);
    CHECK(process);
    std::printf("Tracking browser PID %lu\n", static_cast<unsigned long>(pid));
    browsers.emplace_back(process, CloseHandle);
  }
  static bool remove_pass(const std::filesystem::path& path) {
    // MinGW remove_all can revisit a locked WebView cache entry indefinitely.
    // Visit each entry once per pass and never descend through a reparse point.
    const auto attrs = GetFileAttributesW(path.c_str());
    if (attrs == INVALID_FILE_ATTRIBUTES) return GetLastError() == ERROR_FILE_NOT_FOUND;
    std::error_code ec;
    if ((attrs & FILE_ATTRIBUTE_DIRECTORY) && !(attrs & FILE_ATTRIBUTE_REPARSE_POINT)) {
      std::filesystem::directory_iterator it(path, ec), end;
      while (!ec && it != end) {
        const auto child = it->path();
        it.increment(ec);
        if (!remove_pass(child)) return false;
      }
      if (ec) return false;
    }
    if (attrs & FILE_ATTRIBUTE_DIRECTORY) return RemoveDirectoryW(path.c_str()) != FALSE;
    return DeleteFileW(path.c_str()) != FALSE;
  }
  void cleanup() {
    // All profiles share the original five-second budget. Keep dispatching STA
    // callbacks until each browser has released its user data directory.
    const auto deadline = GetTickCount64() + 5000;
    for (const auto& browser : browsers) {
      const HANDLE process = browser.get();
      for (;;) {
        const auto now = GetTickCount64();
        CHECK(now < deadline);
        const auto result = MsgWaitForMultipleObjectsEx(1, &process, static_cast<DWORD>(deadline - now),
                                                       QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        if (result == WAIT_OBJECT_0) break;
        CHECK(result == WAIT_OBJECT_0 + 1);
        MSG message{};
        if (PeekMessageW(&message, nullptr, 0, 0, PM_REMOVE)) {
          CHECK(message.message != WM_QUIT);
          TranslateMessage(&message);
          DispatchMessageW(&message);
        }
      }
    }
    browsers.clear();
    CHECK(remove_pass(root));
    CHECK(!std::filesystem::exists(root));
  }
};

struct Inbox {
  mutable std::string json;
  mutable int32_t failed = -1;
  mutable unsigned ready = 0, resumes = 0;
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

template<class Ready>
void dispatch_until(Ready ready) {
  const auto deadline = GetTickCount64() + 10000;
  while (!ready()) {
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
}

void wait_for(Inbox& inbox, std::string_view expected) {
  dispatch_until([&] { return !inbox.json.empty(); });
  CHECK(inbox.json == expected);
  inbox.json.clear();
}

#include "webview2_resource_test.inc"
#include "webview2_rescue_test.inc"
#include "webview2_prewarm_test.inc"

void check_bounds(HWND window, Owner* host) {
  RECT bounds{}, client{};
  CHECK(GetClientRect(window, &client));
  CHECK(SUCCEEDED((*host)->controller->get_Bounds(&bounds)));
  CHECK(EqualRect(&client, &bounds));
}

void controlled_suspend(HWND window, Owner* host, Inbox& inbox) {
  auto& active = **host;
  CHECK(SUCCEEDED(coop_webview_configure_idle(host, 30000, [](const void* ctx, int32_t event) {
    const auto& target = *static_cast<const Inbox*>(ctx);
    if (event == document_ready) ++target.ready;
    if (event == resumed) ++target.resumes;
  })));
  const auto before = inbox.resumes;
  SendMessageW(window, WM_SIZE, SIZE_MINIMIZED, 0);
  const auto timer = active.suspend_timer;
  BOOL visible = TRUE;
  CHECK(timer && !active.suspend_pending && !active.suspend_confirmed);
  CHECK(SUCCEEDED(active.controller->get_IsVisible(&visible)) && !visible);
  SendMessageW(window, WM_SHOWWINDOW, FALSE, 0);
  CHECK(active.suspend_timer == timer);
  SendMessageW(window, WM_SIZE, SIZE_RESTORED, 0);
  CHECK(active.suspend_timer == timer);
  SendMessageW(window, WM_SHOWWINDOW, TRUE, 0);
  CHECK(!active.suspend_timer && !active.idle_suspended && inbox.resumes == before);
  CHECK(SUCCEEDED(active.controller->get_IsVisible(&visible)) && visible);

  // A WM_TIMER already queued before KillTimer cannot freeze a later interval.
  active.suspend_delay_ms = 20;
  SendMessageW(window, WM_SHOWWINDOW, FALSE, 0);
  CHECK(active.suspend_timer && active.suspend_timer != timer);
  SendMessageW(active.dispatcher, WM_TIMER, timer, 0);
  CHECK(active.suspend_timer && !active.suspend_pending);
  CHECK(standby::dispatch_until(GetTickCount64() + 10000, [&] {
    return !active.suspend_timer && !active.suspend_pending;
  }));
  CHECK(active.suspend_confirmed && inbox.resumes == before);
  SendMessageW(window, WM_SHOWWINDOW, TRUE, 0);
  CHECK(inbox.resumes == before + 1);

  // Deliver the exact success path after restore and after a subsequent hide.
  const auto stale = active.suspend_epoch - 1;
  const auto gen = active.generation;
  CHECK(SUCCEEDED(active.controller->put_IsVisible(FALSE)));
  CHECK(SUCCEEDED(active.controller->put_Bounds({0, 0, 1, 1})));
  active.deferred_url = L"http://coop-code.localhost/late";
  active.finish_suspend(stale, gen + 1, true);
  active.finish_suspend(stale, gen, false);
  CHECK(!active.deferred_url.empty() && inbox.resumes == before + 1);
  const auto ready = inbox.ready;
  active.finish_suspend(stale, gen, true);
  CHECK(active.deferred_url.empty() && inbox.resumes == before + 2);
  CHECK(SUCCEEDED(active.controller->get_IsVisible(&visible)) && visible);
  check_bounds(window, host);
  wait_for(inbox, "\"/late\"");
  CHECK(standby::dispatch_until(GetTickCount64() + 10000, [&] { return inbox.ready > ready; }));
  SendMessageW(window, WM_SIZE, SIZE_MINIMIZED, 0);
  active.finish_suspend(stale, gen, true);
  CHECK(SUCCEEDED(active.controller->get_IsVisible(&visible)) && !visible);
  CHECK(inbox.resumes == before + 2);
  SendMessageW(window, WM_SIZE, SIZE_RESTORED, 0);
  CHECK(inbox.resumes == before + 3);
  CHECK(!active.suspend_timer && !active.idle_suspended);
  CHECK(SUCCEEDED(coop_webview_configure_idle(host, 0, nullptr)));
}

void surface_theme(TestProfiles& profiles, HWND window, PCWSTR id, bool dark) {
  const auto directory = profiles.root / (dark ? L"chat" : L"preview");
  const auto folder = directory.c_str();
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
  profiles.track(slot->view.Get());
  // An eviction queued before reactivation must leave a live profile intact.
  const auto pool = surfaces::env_pool.at(slot->folder);
  surfaces::release_idle_environment(pool);
  CHECK(!pool->evicted && pool->env && surfaces::env_pool.at(slot->folder) == pool);
  // Close and reopen an unused surface through the actual standby cache.
  auto blank = slot->controller;
  slot->close();
  CHECK(!pool->evicted && pool->standby_count == 1);
  close_all_surfaces(false);
  CHECK(pool->parked_for_tray && !pool->evicted);
  CHECK(SUCCEEDED(coop_surface_apply(window, id, folder, nullptr, 0, 0, 400, 200, 1, 0, dark)));
  slot = surfaces::slots.at(id);
  CHECK(!pool->parked_for_tray);
  CHECK(slot->controller.Get() == blank.Get() && !pool->standby_count);
  blank.Reset();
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
  SendMessageW(window, WM_SIZE, SIZE_MINIMIZED, 0);
  SendMessageW(window, WM_SHOWWINDOW, TRUE, 0);
  CHECK(!(GetWindowLongW(slot->child, GWL_STYLE) & WS_VISIBLE));
  SendMessageW(window, WM_SIZE, SIZE_RESTORED, 0);
  CHECK(GetWindowLongW(slot->child, GWL_STYLE) & WS_VISIBLE);
  CHECK(SUCCEEDED(coop_surface_mute(id, 1)));
  CHECK(SUCCEEDED(coop_surface_mute(id, 0)));
  static std::wstring reply;
  auto cdp = [&](PCWSTR method, PCWSTR params) {
    reply.clear();
    CHECK(SUCCEEDED(coop_surface_cdp(id, method, params, 42,
        [](uint64_t token, PCWSTR data, size_t size) noexcept {
          try {
            CHECK(token == 42 && data && size);
            reply.assign(data, size);
          } catch (...) { std::exit(2); }
        })));
    while (reply.empty()) pump();
  };
  cdp(L"Runtime.evaluate", LR"({"expression":"document.title","returnByValue":true})");
  CHECK(reply.find(L"Ready") != reply.npos);
  cdp(L"Page.captureScreenshot", LR"({"format":"png"})");
  CHECK(reply.find(L"iVBORw0KGgo") != reply.npos);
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
  const auto key = slot->key();
  slot->close();
  CHECK(!surfaces::slot_registry.contains(key));
  CHECK(!slot->child);
  CHECK(!slot->focus_registered && !slot->zoom_registered &&
        !slot->process_failed_registered && !slot->navigation_registered);
  close_all_surfaces(false);
  CHECK(pool->parked_for_tray);
  CHECK(standby::dispatch_until(GetTickCount64() + 5000, [&] { return pool->evicted; }));
  CHECK(pool->evicted && !pool->env && !surfaces::env_pool.contains(slot->folder));
}

LRESULT CALLBACK snap_target(HWND hwnd, UINT message, WPARAM wp, LPARAM lp,
                             UINT_PTR, DWORD_PTR) noexcept try {
  if (message == WM_NCHITTEST && lp == MAKELPARAM(100, 23)) return HTMAXBUTTON;
  return DefSubclassProc(hwnd, message, wp, lp);
} catch (...) { return 0; }

void round_trip(TestProfiles& profiles, Owner* host, PCWSTR entry, Inbox& inbox) {
  HWND window = CreateWindowExW(WS_EX_TOOLWINDOW, L"STATIC", L"Test", WS_OVERLAPPEDWINDOW,
      -20000, -20000, 900, 500, nullptr, nullptr, nullptr, nullptr);
  CHECK(window);
  constexpr auto script = LR"(
    window.previousBoot = true;
    chrome.webview.addEventListener('message', async e => {
      const reply = e.data === 'permission' ? await Notification.requestPermission() : e.data;
      chrome.webview.postMessage(reply);
    });
    chrome.webview.postMessage(location.pathname);
  )";
  auto* warmed = (*host)->warming ? (*host)->warming->object.Get() : nullptr;
  CHECK(SUCCEEDED(coop_webview_mount(host, window, entry, script)));
  CHECK(!(*host)->warming && (!warmed || warmed == (*host)->controller.Get()));
  CHECK(coop_webview_begin_prepare(host) == E_UNEXPECTED);
  profiles.track((*host)->view.Get());
  CHECK(FAILED(coop_webview_mount(host, window, entry, script)));
  CHECK((*host)->accelerator_registered && (*host)->context_menu_registered &&
        (*host)->navigation_registered && (*host)->zoom_registered);
  // Safe zoom bounds & NaN/negative/unmounted fallback to 1.0.
  CHECK(coop_window_zoom(nullptr, 0.0) == 1.0);
  CHECK(coop_window_zoom(window, 0.0) == 1.0);
  CHECK(coop_window_zoom(window, std::numeric_limits<double>::quiet_NaN()) == 1.0);
  CHECK(coop_window_zoom(window, -1.0) == 1.0);
  CHECK((*host)->hidden && (*host)->idle_suspended);
  ShowWindow(window, SW_SHOWNOACTIVATE);
  CHECK(!(*host)->hidden);
  // Zero idle power: minimize & hide suspend controller; restore resumes.
  SendMessageW(window, WM_SIZE, SIZE_MINIMIZED, 0);
  SendMessageW(window, WM_SHOWWINDOW, TRUE, 0);
  BOOL vis = TRUE;
  CHECK((*host)->idle_suspended && SUCCEEDED((*host)->controller->get_IsVisible(&vis)) && !vis);
  SendMessageW(window, WM_SIZE, SIZE_RESTORED, MAKELPARAM(900, 500));
  CHECK(!(*host)->idle_suspended && SUCCEEDED((*host)->controller->get_IsVisible(&vis)) && vis);
  SendMessageW(window, WM_SHOWWINDOW, FALSE, 0);
  SendMessageW(window, WM_SIZE, SIZE_RESTORED, 0);
  CHECK((*host)->idle_suspended && SUCCEEDED((*host)->controller->get_IsVisible(&vis)) && !vis);
  SendMessageW(window, WM_SHOWWINDOW, TRUE, 0);
  CHECK(!(*host)->idle_suspended && SUCCEEDED((*host)->controller->get_IsVisible(&vis)) && vis);
  wait_for(inbox, "\"/\"");
  SendMessageW(window, WM_SIZE, SIZE_MINIMIZED, 0);
  const auto deadline = GetTickCount64() + 10000;
  while ((*host)->suspend_pending) {
    const auto now = GetTickCount64();
    CHECK(now < deadline);
    CHECK(MsgWaitForMultipleObjectsEx(0, nullptr, static_cast<DWORD>(deadline - now),
                                     QS_ALLINPUT, MWMO_INPUTAVAILABLE) == WAIT_OBJECT_0);
    MSG msg{};
    if (PeekMessageW(&msg, nullptr, 0, 0, PM_REMOVE)) DispatchMessageW(&msg);
  }
  CHECK((*host)->suspend_confirmed);
  SendMessageW(window, WM_SIZE, SIZE_MAXSHOW, 0);
  SendMessageW(window, WM_SIZE, SIZE_MAXHIDE, 0);
  CHECK((*host)->minimized && (*host)->idle_suspended);
  CHECK(SUCCEEDED((*host)->navigate(L"http://coop-code.localhost/deferred")));
  CHECK((*host)->deferred_url == L"http://coop-code.localhost/deferred");
  CHECK((*host)->suspend_confirmed);
  const auto restore = std::chrono::steady_clock::now();
  SendMessageW(window, WM_SIZE, SIZE_RESTORED, MAKELPARAM(900, 500));
  CHECK((*host)->deferred_url.empty());
  wait_for(inbox, "\"/deferred\"");
  CHECK(SUCCEEDED((*host)->view->ExecuteScript(
      LR"(requestAnimationFrame(()=>chrome.webview.postMessage('resumed')))", nullptr)));
  wait_for(inbox, "\"resumed\"");
  const auto elapsed = std::chrono::steady_clock::now() - restore;
  std::printf("Restore to renderer animation callback: %.3f ms\n",
              std::chrono::duration<double, std::milli>(elapsed).count());
  controlled_suspend(window, host, inbox);
  if (app_origin(entry) == L"http://coop-code.localhost") check_resource_protocol(*host, inbox);
  auto web_child = GetWindow(window, GW_CHILD);
  CHECK(web_child);
  CHECK(SetWindowSubclass(window, snap_target, 7, 0));
  CHECK(SendMessageW(web_child, WM_NCHITTEST, 0, MAKELPARAM(100, 23)) == HTTRANSPARENT);
  CHECK(RemoveWindowSubclass(window, snap_target, 7));
  surface_theme(profiles, window, L"preview:test", false);
  surface_theme(profiles, window, L"webchat:test", true);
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
  auto original = (*host)->controller;
  CHECK(SUCCEEDED(coop_webview_prepare(host)));
  coop_webview_suspend(host);
  CHECK((*host)->standby && (*host)->parking && !(*host)->controller && workbench.expired());
  CHECK((*host)->standby.Get() == original.Get() && (*host)->bootstrap_id.empty());
  ComPtr<ICoreWebView2> parked;
  CHECK(SUCCEEDED(original->get_CoreWebView2(&parked)) && standby::is_blank(parked.Get()));
  BOOL back = TRUE;
  CHECK(SUCCEEDED(parked->get_CanGoBack(&back)) && !back);
  CHECK(!(*host)->accelerator_registered && !(*host)->context_menu_registered &&
        !(*host)->navigation_registered && !(*host)->zoom_registered);
  CHECK(SUCCEEDED(coop_webview_mount(host, window, entry,
      L"chrome.webview.postMessage(window.previousBoot ? 'stale' : 'fresh');")));
  wait_for(inbox, "\"fresh\"");
  CHECK(SUCCEEDED(coop_webview_prepare(host)));
  coop_webview_suspend(host);
  CHECK((*host)->standby.Get() == original.Get());
  CHECK(SUCCEEDED(coop_webview_mount(host, window, entry, L"")));
  CHECK(!(*host)->standby && (*host)->controller);
  CHECK(SUCCEEDED(coop_webview_prepare(host)));
  CHECK(SUCCEEDED(coop_webview_configure_idle(host, 30000, nullptr)));
  SendMessageW(window, WM_SHOWWINDOW, FALSE, 0);
  CHECK((*host)->suspend_timer);
  coop_webview_close(host);
  CHECK(!(*host)->suspend_timer && !(*host)->navigation_start_registered);
  CHECK(SUCCEEDED(coop_webview_configure_idle(host, 0, nullptr)));
  CHECK(!(*host)->standby && !(*host)->parking && workbench.expired());
  CHECK(coop_window_zoom(window, 0.0) == 1.0);
  CHECK(SUCCEEDED(handler->Invoke(nullptr, &event)) && inbox.failed == -1);
  CHECK(FAILED(navigate(entry)));
  if (app_origin(entry) == L"http://coop-code.localhost") check_rescue(profiles, host, window, inbox);
  CHECK(DestroyWindow(window));
}
}  // namespace

int main(int argc, char** argv) {
  drop_objects();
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
  // Background network requests can stall browser shutdown after the last
  // controller closes. Only the resource handler and optional gateway are local.
  constexpr auto local = L"--disable-gpu \"--host-resolver-rules=MAP * ~NOTFOUND, "
                         L"EXCLUDE coop-code.localhost, EXCLUDE 127.0.0.1\"";
  const auto arguments = std::wstring(local) + L" \"--Remote-Debugging-Port=1234\" "
                         L"--remote-debugging-port 4567 --remote-debugging-port-other";
  CHECK(SetEnvironmentVariableW(name, arguments.c_str()));
  // Keep the STA available for asynchronous shutdown after the last Host releases COM.
  Apartment sta;
  CHECK(SUCCEEDED(sta.status));
  cancel_prewarm();
  TestProfiles profiles;
  Owner* host = nullptr;
  const auto profile = profiles.root / L"main";
  CHECK(SUCCEEDED(coop_webview_create(profile.c_str(), &test_store, resolve, &host)));
  CHECK((*host)->exit_source);
  CHECK(app_origin(L"http://127.0.0.1:80/path") == L"http://127.0.0.1");
  CHECK(app_origin(L"http://coop-code.localhost:80/") == L"http://coop-code.localhost");
  CHECK(app_origin(L"http://127.0.0.1:8080/") == L"http://127.0.0.1:8080");
  CHECK(app_origin(L"http://127.0.0.1:80@attacker/").empty());
  check_resource_emit();
  wchar_t flags[256]{};
  CHECK(GetEnvironmentVariableW(name, flags, 256) && std::wstring_view(flags) == local);
  Inbox inbox;
  CHECK(SUCCEEDED(coop_webview_set_callbacks(host, &inbox, receive, failed)));
  start_prewarm(host);
  round_trip(profiles, host, L"http://coop-code.localhost/", inbox);
  if (argc == 2) {
    const std::string port(argv[1]);
    const auto gateway = L"http://127.0.0.1:" + std::wstring(port.begin(), port.end()) + L"/";
    round_trip(profiles, host, gateway.c_str(), inbox);
  }
  std::weak_ptr<Host> weak = *host;
  const auto dispatcher = (*host)->dispatcher;
  std::thread worker([host] { coop_webview_destroy(host); });
  worker.join();
  MSG msg{};
  CHECK(PeekMessageW(&msg, dispatcher, WM_CLOSE, WM_CLOSE, PM_REMOVE));
  DispatchMessageW(&msg);
  CHECK(!IsWindow(dispatcher) && weak.expired());

  // A standby controller has no ProcessFailed listener. Only the environment
  // can request browser recovery when this dedicated test process exits.
  Owner* standby_host = nullptr;
  const auto isolated = profiles.root / L"exit";
  CHECK(SUCCEEDED(coop_webview_create(isolated.c_str(), &test_store, resolve, &standby_host)));
  Inbox standby_inbox;
  CHECK(SUCCEEDED(coop_webview_set_callbacks(standby_host, &standby_inbox, receive, failed)));
  CHECK(SUCCEEDED(coop_webview_begin_prepare(standby_host)));
  CHECK((*standby_host)->warming && !(*standby_host)->standby);
  CHECK(SUCCEEDED(coop_webview_prepare(standby_host)));
  CHECK(!(*standby_host)->warming && (*standby_host)->standby);
  {
    ComPtr<ICoreWebView2Environment7> env;
    CHECK(SUCCEEDED((*standby_host)->environment->QueryInterface(IID_ICoreWebView2Environment7,
        reinterpret_cast<void**>(env.GetAddressOf()))));
    TaskString folder;
    CHECK(SUCCEEDED(env->get_UserDataFolder(&folder.value)) && folder.value);
    CHECK(std::filesystem::equivalent(isolated, folder.value));
    ComPtr<ICoreWebView2> page;
    CHECK(SUCCEEDED((*standby_host)->standby->get_CoreWebView2(&page)) && page);
    UINT32 pid{};
    CHECK(SUCCEEDED(page->get_BrowserProcessId(&pid)) && pid);
    profiles.track(page.Get());
    auto child = OpenProcess(PROCESS_TERMINATE, FALSE, pid);
    CHECK(child && WaitForSingleObject(profiles.browsers.back().get(), 0) == WAIT_TIMEOUT);
    CHECK(TerminateProcess(child, 1));
    CloseHandle(child);
  }
  dispatch_until([&] { return standby_inbox.failed != -1; });
  CHECK(standby_inbox.failed == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED);
  coop_webview_destroy(standby_host);

  // Early dispatcher teardown tombstones Host without freeing Owner* (no double-free / UAF).
  Owner* early = nullptr;
  CHECK(SUCCEEDED(coop_webview_create(profile.c_str(), &test_store, resolve, &early)));
  std::weak_ptr<Host> early_weak = *early;
  const auto early_disp = (*early)->dispatcher;
  CHECK(DestroyWindow(early_disp));
  CHECK((*early)->tombstone.load() && !(*early)->assets && !(*early)->resolve);
  CHECK(coop_webview_set_callbacks(early, nullptr, nullptr, nullptr) == S_OK);
  coop_webview_destroy(early);
  CHECK(early_weak.expired());
  CHECK(surfaces::slots.empty() && surfaces::slot_registry.empty() &&
        surfaces::env_pool.empty() && !surfaces::env_parking);
  profiles.cleanup();
}
