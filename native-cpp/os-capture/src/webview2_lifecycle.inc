// Subclass window procs, idle suspend, and reverse-order controller teardown for WebView2 Host.
void Host::sync_caption_message(bool force) {
  auto page = view;
  if (!window || !page || !controller || destroying.load(std::memory_order_acquire)) return;
  const bool is_max = IsZoomed(window) != FALSE;
  const double z = current_zoom();
  publish_zoom_prop(z);
  if (!force && is_max == maximized && z == last_zoom) return;
  maximized = is_max;
  last_zoom = z;
  std::wstring msg = LR"({"kind":"caption","maximized":)";
  msg += is_max ? L"true" : L"false";
  msg += LR"(,"zoom":)";
  msg += format_zoom(z);
  msg += L"}";
  page->PostWebMessageAsJson(msg.c_str());
}

void Host::sync_document_state() {
  auto page = view;
  if (!window || !page || !controller || destroying.load(std::memory_order_acquire)) return;
  maximized = IsZoomed(window) != FALSE;
  last_zoom = current_zoom();
  publish_zoom_prop(last_zoom);
  if (!trusted(nullptr)) return;
  const auto z = format_zoom(last_zoom);
  const std::wstring flag = maximized ? L"true" : L"false";
  std::wstring js = L"if(window===window.top){window.__coopMaximized=" + flag +
      L";window.__coopZoom=" + z + L";if(window.__COOP_BOOT__)window.__COOP_BOOT__.zoomFactor=" +
      z + L";window.dispatchEvent(new CustomEvent('coop-caption',{detail:{maximized:" + flag +
      L",zoom:" + z + L"}}));}";
  page->ExecuteScript(js.c_str(), nullptr);
}

void Host::enter_idle_suspend() {
  if (!controller || idle_suspended) return;
  idle_suspended = true;
  auto ctrl = controller;
  auto page = view;
  ctrl->put_IsVisible(FALSE);
  if (page) {
    ComPtr<ICoreWebView2_3> v3;
    if (SUCCEEDED(page->QueryInterface(IID_ICoreWebView2_3,
            reinterpret_cast<void**>(v3.GetAddressOf()))) && v3) {
      auto done = callback<ICoreWebView2TrySuspendCompletedHandler,
          IID_ICoreWebView2TrySuspendCompletedHandler, HRESULT, BOOL>(
          [](HRESULT, BOOL) { return S_OK; });
      v3->TrySuspend(done.Get());
    }
  }
}

void Host::leave_idle_suspend() {
  if (!controller || !idle_suspended) return;
  idle_suspended = false;
  auto ctrl = controller;
  auto page = view;
  if (page) {
    ComPtr<ICoreWebView2_3> v3;
    if (SUCCEEDED(page->QueryInterface(IID_ICoreWebView2_3,
            reinterpret_cast<void**>(v3.GetAddressOf()))) && v3) {
      v3->Resume();
    }
  }
  ctrl->put_IsVisible(TRUE);
}

LRESULT CALLBACK resize_proc(HWND hwnd, UINT message, WPARAM wp, LPARAM lp,
                             UINT_PTR, DWORD_PTR) noexcept {
  try {
    auto lookup_active = [hwnd]() -> Owner {
      auto it = mounted_windows.find(hwnd);
      return it != mounted_windows.end() ? it->second.lock() : Owner{};
    };
    if (message == WM_NCDESTROY) {
      auto active = lookup_active();
      mounted_windows.erase(hwnd);
      RemovePropW(hwnd, L"CoopZoomMilli");
      if (active && active->window == hwnd) close_controller(*active, false, false);
      else RemoveWindowSubclass(hwnd, resize_proc, 1);
      return DefSubclassProc(hwnd, message, wp, lp);
    }
    if (message != WM_SIZE && message != WM_DPICHANGED && message != WM_MOVE &&
        message != WM_SHOWWINDOW)
      return DefSubclassProc(hwnd, message, wp, lp);
    const auto result = DefSubclassProc(hwnd, message, wp, lp);
    if (auto active = lookup_active(); active && active->window == hwnd && active->controller) {
      if (message == WM_SHOWWINDOW) {
        active->hidden = (wp == FALSE);
        if (active->minimized || active->hidden) active->enter_idle_suspend();
        else { active->leave_idle_suspend(); active->resize(); }
      } else if (message == WM_SIZE) {
        active->minimized = (wp == SIZE_MINIMIZED);
        if (active->minimized || active->hidden) {
          active->enter_idle_suspend();
        } else {
          active->leave_idle_suspend();
          active->resize();
          active->sync_caption_message(false);
        }
      } else {
        if (message != WM_MOVE && !active->idle_suspended) active->resize();
        active->controller->NotifyParentWindowPositionChanged();
      }
    }
    return result;
  } catch (...) {
    OutputDebugStringW(L"WebView2 resize_proc exception\n");
    return DefSubclassProc(hwnd, message, wp, lp);
  }
}

void close_controller(Host& host, bool keep_standby, bool teardown) {
  close_all_surfaces();
  ++host.generation;
  if (teardown) {
    host.assets = nullptr;
    host.resolve = nullptr;
    host.context = nullptr;
    host.on_msg = nullptr;
    host.on_failed = nullptr;
  }
  if (!keep_standby) {
    ComPtr<ICoreWebView2Controller> standby;
    standby.Swap(host.standby);
    if (standby) standby->Close();
    if (auto parking = std::exchange(host.parking, nullptr)) DestroyWindow(parking);
  }
  if (auto window = std::exchange(host.window, nullptr)) {
    mounted_windows.erase(window);
    RemovePropW(window, L"CoopZoomMilli");
    RemoveWindowSubclass(window, resize_proc, 1);
  }
  host.origin.clear();
  host.pending_url.clear();
  host.minimized = host.hidden = host.idle_suspended = false;
  host.last_zoom = 1.0;
  ComPtr<ICoreWebView2> view;
  view.Swap(host.view);
  ComPtr<ICoreWebView2Controller> controller;
  controller.Swap(host.controller);
  if (controller && host.zoom_registered) {
    host.zoom_registered = false;
    controller->remove_ZoomFactorChanged(host.zoom_token);
  }
  if (view && host.navigation_registered) {
    host.navigation_registered = false;
    view->remove_NavigationCompleted(host.navigation_token);
  }
  if (view) {
    if (host.registered >= 4) view->remove_PermissionRequested(host.permission_token);
    if (host.registered >= 3) view->remove_ProcessFailed(host.failure_token);
    if (host.registered >= 2) view->remove_WebMessageReceived(host.message_token);
    if (host.registered >= 1) view->remove_WebResourceRequested(host.resource_token);
    host.registered = 0;
    if (host.context_menu_registered) {
      host.context_menu_registered = false;
      ComPtr<ICoreWebView2_11> menus;
      if (SUCCEEDED(view->QueryInterface(IID_ICoreWebView2_11,
              reinterpret_cast<void**>(menus.GetAddressOf()))) && menus) {
        menus->remove_ContextMenuRequested(host.context_menu_token);
      }
    }
  } else {
    host.registered = 0;
    host.context_menu_registered = host.navigation_registered = false;
  }
  if (controller && host.accelerator_registered) {
    host.accelerator_registered = false;
    controller->remove_AcceleratorKeyPressed(host.accelerator_token);
  } else {
    host.accelerator_registered = host.zoom_registered = false;
  }
  if (workbench.lock().get() == &host) workbench.reset();
  if (controller) controller->Close();
}

LRESULT CALLBACK destroy_proc(HWND hwnd, UINT message, WPARAM wp, LPARAM lp,
                              UINT_PTR, DWORD_PTR data) noexcept {
  try {
    auto* ref = reinterpret_cast<DispatchRef*>(data);
    if (message == WM_CLOSE && (!ref || !ref->host ||
        !ref->host->destroying.load(std::memory_order_acquire))) return 0;
    if (message == WM_NCDESTROY) {
      RemoveWindowSubclass(hwnd, destroy_proc, 1);
      std::unique_ptr<DispatchRef> owned(ref);
      if (owned && owned->host) {
        owned->host->tombstone.store(true, std::memory_order_release);
        close_controller(*owned->host, false, true);
      }
    }
    return DefSubclassProc(hwnd, message, wp, lp);
  } catch (...) {
    OutputDebugStringW(L"WebView2 destroy_proc exception\n");
    return DefSubclassProc(hwnd, message, wp, lp);
  }
}
