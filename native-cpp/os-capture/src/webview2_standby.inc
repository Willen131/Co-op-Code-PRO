// A tray round trip must discard the page, but creating a new controller per
// round can retain a browser process handle for the lifetime of the host.
namespace standby {
// The caller holds an Owner and either the mounting or preparing guard.
// A nested Close revokes this result before it tears down the parking HWND.
HRESULT finish(Host& host) {
  const auto generation = host.generation;
  auto result = host.warming;
  const auto hr = wait_creation(result);
  if (host.warming != result) return E_ABORT;
  host.warming.reset();
  if (FAILED(hr)) return hr;
  if (host.generation != generation || host.destroying.load() || host.tombstone.load() ||
      !IsWindow(host.parking)) return E_ABORT;
  host.standby.Swap(result->object);
  return S_OK;
}

HRESULT prepare(Host& host, bool wait) {
  if (host.destroying.load() || host.tombstone.load()) return E_ABORT;
  if (host.busy() || (!wait && host.controller)) return E_UNEXPECTED;
  if (host.standby) return S_OK;
  FlagGuard guard(host.preparing);
  if (host.warming) return wait ? finish(host) : S_OK;
  const auto generation = host.generation;
  auto valid = [&] {
    return generation == host.generation && !host.tombstone.load() && !host.destroying.load();
  };
  if (!host.parking) {
    auto parking = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, L"STATIC", nullptr,
        WS_POPUP, 0, 0, 1, 1, nullptr, nullptr, GetModuleHandleW(nullptr), nullptr);
    if (!parking) return HRESULT_FROM_WIN32(GetLastError());
    if (!valid()) {
      DestroyWindow(parking);
      return E_ABORT;
    }
    host.parking = parking;
  }
  // On ordinary tray suspension retire_document can reuse the mounted controller.
  if (host.controller && host.view && !host.bootstrap_id.empty() && !host.suspend_pending)
    return S_OK;
  auto result = std::make_shared<Creation<ICoreWebView2Controller>>();
  const auto hr = begin_creation<ControllerHandler, ctrl_id>(result, [&](auto* done) {
    return host.environment->CreateCoreWebView2Controller(host.parking, done);
  }, true);
  if (FAILED(hr)) return hr;
  if (!valid() || !IsWindow(host.parking)) return E_ABORT;
  host.warming = std::move(result);
  return wait ? finish(host) : S_OK;
}

struct Transition {
  bool blank = false;
  HRESULT history = E_PENDING;
};

template<class Done>
bool dispatch_until(ULONGLONG deadline, Done done) {
  while (!done()) {
    const auto now = GetTickCount64();
    if (now >= deadline) return false;
    const auto result = MsgWaitForMultipleObjectsEx(0, nullptr, static_cast<DWORD>(deadline - now),
                                                    QS_ALLINPUT, MWMO_INPUTAVAILABLE);
    if (result == WAIT_TIMEOUT || result == WAIT_FAILED) return false;
    MSG message{};
    if (!PeekMessageW(&message, nullptr, 0, 0, PM_REMOVE)) continue;
    if (message.message == WM_QUIT) {
      PostQuitMessage(static_cast<int>(message.wParam));
      return false;
    }
    TranslateMessage(&message);
    DispatchMessageW(&message);
  }
  return true;
}

bool is_blank(ICoreWebView2* view) {
  TaskString url;
  return SUCCEEDED(view->get_Source(&url.value)) && url.value &&
         std::wstring_view(url.value) == L"about:blank";
}
}  // namespace standby

bool retire_document(Host& host, ICoreWebView2Controller* controller,
                     ICoreWebView2* view, const std::wstring& bootstrap) noexcept try {
  const auto epoch = host.generation;
  const auto valid = [&] {
    return host.generation == epoch && !host.destroying.load() && !host.tombstone.load() &&
           !host.controller && !host.standby && IsWindow(host.parking);
  };
  if (!valid() || FAILED(controller->put_IsVisible(FALSE)) ||
      FAILED(controller->put_ParentWindow(host.parking)) ||
      FAILED(view->RemoveScriptToExecuteOnDocumentCreated(bootstrap.c_str())) ||
      FAILED(view->RemoveWebResourceRequestedFilter(L"http://coop-code.localhost/*",
                                                   COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL))) return false;
  ComPtr<ICoreWebView2_3> page;
  if (FAILED(view->QueryInterface(IID_ICoreWebView2_3,
          reinterpret_cast<void**>(page.GetAddressOf()))) || !page ||
      FAILED(page->Resume()) || FAILED(view->Stop()) || !valid()) return false;

  // No callbacks from the old page are attached during the navigation. The
  // timeout and every failure fall back to Close, never to a partially reset tab.
  const auto deadline = GetTickCount64() + 500;
  auto state = std::make_shared<standby::Transition>();
  auto finished = callback<ICoreWebView2NavigationCompletedEventHandler,
      IID_ICoreWebView2NavigationCompletedEventHandler, ICoreWebView2*,
      ICoreWebView2NavigationCompletedEventArgs*>([state](auto* sender, auto* args) {
        BOOL ok = FALSE;
        if (SUCCEEDED(args->get_IsSuccess(&ok)) && ok && standby::is_blank(sender))
          state->blank = true;
        return S_OK;
      });
  EventRegistrationToken token{};
  if (FAILED(view->add_NavigationCompleted(finished.Get(), &token))) return false;
  const bool blank = SUCCEEDED(view->Navigate(L"about:blank")) &&
      standby::dispatch_until(deadline, [&] { return state->blank || !valid(); });
  if (FAILED(view->remove_NavigationCompleted(token)) || !blank || !valid() ||
      !standby::is_blank(view)) return false;
  auto reset = callback<ICoreWebView2CallDevToolsProtocolMethodCompletedHandler,
      IID_ICoreWebView2CallDevToolsProtocolMethodCompletedHandler, HRESULT, PCWSTR>(
      [state](HRESULT result, PCWSTR) {
        state->history = result;
        return S_OK;
      });
  BOOL back = TRUE, forward = TRUE;
  return SUCCEEDED(view->CallDevToolsProtocolMethod(L"Page.resetNavigationHistory", L"{}", reset.Get())) &&
      standby::dispatch_until(deadline, [&] { return state->history != E_PENDING || !valid(); }) &&
      SUCCEEDED(state->history) && standby::is_blank(view) &&
      SUCCEEDED(view->get_CanGoBack(&back)) && !back &&
      SUCCEEDED(view->get_CanGoForward(&forward)) && !forward && valid();
} catch (...) {
  return false;
}
