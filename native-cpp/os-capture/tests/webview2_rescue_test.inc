void check_popup(ICoreWebView2* view, bool blocked) {
  // Observe the host's decision first, then suppress the popup even on a normal page.
  bool seen = false;
  auto observer = callback<ICoreWebView2NewWindowRequestedEventHandler,
      IID_ICoreWebView2NewWindowRequestedEventHandler, ICoreWebView2*,
      ICoreWebView2NewWindowRequestedEventArgs*>([&](auto*, auto* args) {
        BOOL handled = FALSE;
        CHECK(SUCCEEDED(args->get_Handled(&handled)));
        CHECK(SUCCEEDED(args->put_Handled(TRUE)));
        CHECK((handled != FALSE) == blocked);
        seen = true;
        return S_OK;
      });
  EventRegistrationToken token{};
  CHECK(SUCCEEDED(view->add_NewWindowRequested(observer.Get(), &token)));
  CHECK(SUCCEEDED(view->ExecuteScript(L"window.open('/popup', '_blank')", nullptr)));
  CHECK(standby::dispatch_until(GetTickCount64() + 10000, [&] { return seen; }));
  CHECK(SUCCEEDED(view->remove_NewWindowRequested(token)));
}

void check_rescue(TestProfiles& profiles, Owner* host, HWND window, Inbox& inbox) {
  constexpr auto rescue = L"http://coop-code.localhost/offline-rescue.html";
  constexpr auto query = L"http://coop-code.localhost/offline-rescue.html?test=1";
  constexpr auto other = L"http://coop-code.localhost/next";
  // webview2_ffi.rs wraps even the empty rescue script in this origin guard.
  constexpr auto guard =
      L"if (window === window.top && location.origin === 'http://coop-code.localhost') {  }";
  auto& active = **host;
  CHECK(SUCCEEDED(coop_webview_configure_idle(host, 0, [](const void* ctx, int32_t event) {
    if (event == document_ready) ++static_cast<const Inbox*>(ctx)->ready;
  })));
  auto navigate = [&](PCWSTR url) {
    return coop_webview_navigate(host, reinterpret_cast<const uint16_t*>(url));
  };
  auto wait_ready = [&](unsigned before, PCWSTR expected) {
    CHECK(standby::dispatch_until(GetTickCount64() + 10000, [&] { return inbox.ready > before; }));
    TaskString source;
    CHECK(SUCCEEDED(active.view->get_Source(&source.value)) && source.value &&
          std::wstring_view(source.value) == expected);
  };
  auto mount_page = [&](PCWSTR entry, bool restricted) {
    const auto before = inbox.ready;
    CHECK(SUCCEEDED(coop_webview_mount(host, window, entry, guard)));
    if (restricted) CHECK(navigate(other) == E_ACCESSDENIED);
    profiles.track(active.view.Get());
    wait_ready(before, entry);
    CHECK(active.offline_rescue == restricted && active.new_window_registered == restricted);
    CHECK(active.accelerator_registered == !restricted);
    ComPtr<ICoreWebView2Settings> settings;
    BOOL enabled = FALSE;
    CHECK(SUCCEEDED(active.view->get_Settings(&settings)));
    CHECK(SUCCEEDED(settings->get_AreDevToolsEnabled(&enabled)) && (enabled != FALSE) == !restricted);
    check_popup(active.view.Get(), restricted);
  };

  mount_page(rescue, true);
  CHECK(navigate(L"http://coop-code.localhost/offline-rescue.html#other") == E_ACCESSDENIED);
  for (auto target : {other, query, L"http://127.0.0.1:8080/"}) {
    CHECK(navigate(target) == E_ACCESSDENIED);
    // Bypass the FFI check to exercise the independent NavigationStarting guard.
    bool seen = false;
    auto observer = callback<ICoreWebView2NavigationStartingEventHandler,
        IID_ICoreWebView2NavigationStartingEventHandler, ICoreWebView2*,
        ICoreWebView2NavigationStartingEventArgs*>([&](auto*, auto* args) {
          TaskString uri;
          BOOL cancelled = FALSE;
          CHECK(SUCCEEDED(args->get_Uri(&uri.value)) && uri.value &&
                std::wstring_view(uri.value) == target);
          CHECK(SUCCEEDED(args->get_Cancel(&cancelled)) && cancelled);
          seen = true;
          return S_OK;
        });
    EventRegistrationToken token{};
    CHECK(SUCCEEDED(active.view->add_NavigationStarting(observer.Get(), &token)));
    CHECK(SUCCEEDED(active.view->Navigate(target)));
    CHECK(standby::dispatch_until(GetTickCount64() + 10000, [&] { return seen; }));
    CHECK(SUCCEEDED(active.view->remove_NavigationStarting(token)));
  }
  CHECK(SUCCEEDED(active.view->ExecuteScript(
      L"chrome.webview.postMessage(location.href)", nullptr)));
  wait_for(inbox, "\"http://coop-code.localhost/offline-rescue.html\"");
  CHECK(SUCCEEDED(coop_webview_prepare(host)));
  coop_webview_suspend(host);
  CHECK(!active.controller && !active.view && !active.standby && !active.parking);
  CHECK(!active.offline_rescue && active.bootstrap_id.empty() && !mounted_windows.contains(window));
  CHECK(!active.new_window_registered && !active.navigation_start_registered && workbench.expired());

  for (auto entry : {query, L"http://coop-code.localhost/offline-rescue.html.bak"}) {
    mount_page(entry, false);
    const auto before = inbox.ready;
    CHECK(SUCCEEDED(navigate(other)));
    wait_ready(before, other);
    coop_webview_close(host);
    CHECK(!active.controller && !active.view && !active.standby && !active.parking);
    CHECK(!active.accelerator_registered && !active.navigation_start_registered && workbench.expired());
  }
  CHECK(SUCCEEDED(coop_webview_configure_idle(host, 0, nullptr)));
}
