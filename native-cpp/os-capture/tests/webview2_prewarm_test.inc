// Keep the completion object out of the callback's ownership graph.
void cancel_prewarm() {
  CHECK(coop_webview_begin_prepare(nullptr) == E_POINTER);
  Owner host = std::make_shared<Host>();
  ComPtr<ControllerHandler> late;
  const auto arm = [&] {
    host->warming = std::make_shared<Creation<ICoreWebView2Controller>>();
    const auto result = begin_creation<ControllerHandler, ctrl_id>(
        host->warming, [&](auto* handler) { late = handler; return S_OK; }, true);
    CHECK(SUCCEEDED(result));
  };
  arm();
  const auto epoch = host->generation;
  std::weak_ptr first = host->warming;
  coop_webview_close(&host);
  CHECK(first.expired() && host->generation != epoch);
  auto previous = late;
  arm();
  CHECK(previous->Invoke(S_OK, nullptr) == E_ABORT);
  CHECK(host->warming->status == E_PENDING);
  {
    FlagGuard delivering(host->warming->delivering);
    CHECK(coop_webview_prepare(&host) == E_UNEXPECTED);
    CHECK(coop_webview_begin_prepare(&host) == E_UNEXPECTED);
  }
  PostQuitMessage(73);
  CHECK(coop_webview_prepare(&host) == E_ABORT);
  CHECK(!host->warming && !host->standby && !host->preparing);
  MSG message{};
  CHECK(PeekMessageW(&message, nullptr, WM_QUIT, WM_QUIT, PM_REMOVE) && message.wParam == 73);
  CHECK(late->Invoke(E_ABORT, nullptr) == E_ABORT);
  arm();
  CHECK(late->Invoke(E_OUTOFMEMORY, nullptr) == S_OK);
  CHECK(coop_webview_prepare(&host) == E_OUTOFMEMORY);
  CHECK(!host->warming && !host->standby);
}

void start_prewarm(Owner* host) {
  HRESULT wrong = S_OK;
  std::thread worker([&] { wrong = coop_webview_begin_prepare(host); });
  worker.join();
  CHECK(wrong == RPC_E_WRONG_THREAD && !(*host)->warming);
  CHECK(SUCCEEDED(coop_webview_begin_prepare(host)));
  auto& active = **host;
  CHECK(active.warming && !active.controller && !active.standby && !active.view);
  const auto* request = active.warming.get();
  CHECK(SUCCEEDED(coop_webview_begin_prepare(host)));
  CHECK(active.warming.get() == request);
  dispatch_until([&] { return active.warming->status != E_PENDING; });
  CHECK(SUCCEEDED(active.warming->status) && active.warming->object);
  BOOL visible = TRUE;
  CHECK(SUCCEEDED(active.warming->object->get_IsVisible(&visible)) && !visible);
  HWND parent{};
  CHECK(SUCCEEDED(active.warming->object->get_ParentWindow(&parent)));
  CHECK(parent == active.parking && IsWindow(parent) && !IsWindowVisible(parent));
  CHECK(!active.view && !active.registered && active.origin.empty() && active.bootstrap_id.empty());
  CHECK(!active.window && active.pending_url.empty() && active.deferred_url.empty());
}
