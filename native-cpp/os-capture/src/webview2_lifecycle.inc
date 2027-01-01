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
  EnumChildWindows(window, attach_snap, reinterpret_cast<LPARAM>(window));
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

enum LifecycleEvent : int32_t { navigating = 0, document_ready = 1, resumed = 2 };

auto current_view(const Owner& owner) {
  return [weak = std::weak_ptr(owner), generation = owner->generation]() -> Owner {
    auto active = weak.lock();
    if (!active || active->generation != generation || !active->view) return {};
    return active;
  };
}

HRESULT observe_navigation(const Owner& owner) {
  const bool recovery = owner->offline_rescue;
  auto page = owner->view;
  auto current = current_view(owner);
  auto start = callback<ICoreWebView2NavigationStartingEventHandler,
      IID_ICoreWebView2NavigationStartingEventHandler, ICoreWebView2*,
      ICoreWebView2NavigationStartingEventArgs*>([current, recovery](auto*, auto* args) {
        if (recovery) {
          if (!args) return E_POINTER;
          TaskString uri;
          if (FAILED(args->get_Uri(&uri.value)) || !uri.value || recovery_page != uri.value)
            return args->put_Cancel(TRUE);
        }
        UINT64 id{};
        if (args && SUCCEEDED(args->get_NavigationId(&id))) {
          if (auto active = current()) {
            active->navigation_id = id;
            if (active->on_lifecycle) active->on_lifecycle(active->context, navigating);
          }
        }
        return S_OK;
      });
  if (recovery) {
    auto block = callback<ICoreWebView2NewWindowRequestedEventHandler,
        IID_ICoreWebView2NewWindowRequestedEventHandler, ICoreWebView2*,
        ICoreWebView2NewWindowRequestedEventArgs*>([](auto*, auto* args) {
          return args ? args->put_Handled(TRUE) : E_POINTER;
        });
    const auto registered = page->add_NewWindowRequested(block.Get(), &owner->new_window_token);
    if (FAILED(registered)) return registered;
    owner->new_window_registered = true;
  }
  auto hr = page->add_NavigationStarting(start.Get(), &owner->navigation_start_token);
  if (FAILED(hr)) return hr;
  owner->navigation_start_registered = true;
  auto done = callback<ICoreWebView2NavigationCompletedEventHandler,
      IID_ICoreWebView2NavigationCompletedEventHandler, ICoreWebView2*,
      ICoreWebView2NavigationCompletedEventArgs*>([current](auto*, auto* args) {
        auto active = current();
        if (!active) return S_OK;
        active->sync_document_state();
        BOOL ok = FALSE;
        UINT64 id{};
        if (args && SUCCEEDED(args->get_IsSuccess(&ok)) && ok &&
            SUCCEEDED(args->get_NavigationId(&id)) && active->trusted(nullptr) &&
            current() && active->navigation_id == id && active->on_lifecycle)
          active->on_lifecycle(active->context, document_ready);
        return S_OK;
      });
  hr = page->add_NavigationCompleted(done.Get(), &owner->navigation_token);
  owner->navigation_registered = SUCCEEDED(hr);
  return hr;
}

void cancel_suspend_timer(Host& host) {
  if (auto timer = std::exchange(host.suspend_timer, 0)) KillTimer(host.dispatcher, timer);
}

void Host::enter_idle_suspend() {
  if (!controller || destroying.load() || suspend_timer || suspend_pending ||
      (idle_suspended && suspend_confirmed)) return;
  const auto epoch = ++suspend_epoch;
  idle_suspended = true;
  auto ctrl = controller;
  if (FAILED(ctrl->put_IsVisible(FALSE)) || suspend_confirmed || !view || destroying.load() ||
      epoch != suspend_epoch || ctrl.Get() != controller.Get()) return;
  // Stop compositing immediately. The desktop grants live streams one short
  // grace interval. Each interval owns a unique timer on the host dispatcher.
  if (suspend_delay_ms && dispatcher) {
    suspend_timer = SetTimer(dispatcher, static_cast<UINT_PTR>(epoch), suspend_delay_ms, nullptr);
    if (suspend_timer) return;
  }
  try_suspend();
}

void Host::try_suspend() {
  if (!idle_suspended || (!hidden && !minimized) || destroying.load() || !view) return;
  const auto epoch = suspend_epoch;
  auto page = view;
  ComPtr<ICoreWebView2_3> v3;
  if (FAILED(page->QueryInterface(IID_ICoreWebView2_3,
      reinterpret_cast<void**>(v3.GetAddressOf()))) || !v3 || epoch != suspend_epoch ||
      destroying.load()) return;
  auto done = callback<ICoreWebView2TrySuspendCompletedHandler,
      IID_ICoreWebView2TrySuspendCompletedHandler, HRESULT, BOOL>(
      [weak = weak_from_this(), epoch, gen = generation](HRESULT status, BOOL ok) {
        if (auto host = weak.lock()) host->finish_suspend(epoch, gen, SUCCEEDED(status) && ok);
        return S_OK;
      });
  suspend_pending = true;
  if (FAILED(v3->TrySuspend(done.Get())) && epoch == suspend_epoch) suspend_pending = false;
}

void Host::finish_suspend(uint64_t epoch, uint64_t gen, bool success) {
  if (destroying.load() || generation != gen || !controller) return;
  if (suspend_epoch == epoch) suspend_pending = false;
  if (!success) return;
  // A late success can also land in the *next* hidden interval. Remember it
  // there so the next restore resumes the renderer even during its grace.
  if (idle_suspended || minimized || hidden) {
    cancel_suspend_timer(*this);
    suspend_confirmed = true;
    return;
  }
  restore_view(true, true);
}

void Host::leave_idle_suspend() {
  if (!controller || destroying.load() || !idle_suspended || minimized || hidden) return;
  cancel_suspend_timer(*this);
  ++suspend_epoch;
  const bool confirmed = suspend_confirmed;
  const bool resume = confirmed || suspend_pending;
  idle_suspended = suspend_pending = suspend_confirmed = false;
  restore_view(resume, confirmed);
}

void Host::restore_view(bool resume, bool notify) {
  const auto epoch = suspend_epoch;
  auto ctrl = controller;
  auto page = view;
  auto current = [&] {
    return epoch == suspend_epoch && !destroying.load() && ctrl && ctrl.Get() == controller.Get() &&
           !hidden && !minimized && !idle_suspended;
  };
  if (!current()) return;
  HRESULT hr = S_OK;
  if (resume && page) {
    ComPtr<ICoreWebView2_3> v3;
    if (SUCCEEDED(page->QueryInterface(IID_ICoreWebView2_3,
        reinterpret_cast<void**>(v3.GetAddressOf()))) && v3 && current()) hr = v3->Resume();
  }
  if (current() && FAILED(ctrl->put_IsVisible(TRUE))) hr = E_FAIL;
  if (current() && FAILED(resize())) hr = E_FAIL;
  if (current() && SUCCEEDED(hr) && !deferred_url.empty()) {
    const auto target = std::exchange(deferred_url, {});
    hr = navigate(target.c_str());
  }
  if (!current()) return;
  if (FAILED(hr)) {
    if (on_failed) on_failed(context, COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED);
  } else if (notify && on_lifecycle) on_lifecycle(context, resumed);
}

LRESULT CALLBACK resize_proc(HWND hwnd, UINT message, WPARAM wp, LPARAM lp,
                             UINT_PTR, DWORD_PTR) noexcept {
  bool forwarded = false;
  LRESULT result = 0;
  auto forward = [&] {
    forwarded = true;
    result = DefSubclassProc(hwnd, message, wp, lp);
    return result;
  };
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
      return forward();
    }
    if (message != WM_SIZE && message != WM_DPICHANGED && message != WM_MOVE &&
        message != WM_SHOWWINDOW) return forward();
    auto active = lookup_active();
    if (!active) return forward();
    const auto gen = active->generation;
    auto current = [&] {
      return active->window == hwnd && active->controller && active->generation == gen &&
             !active->destroying.load(std::memory_order_acquire);
    };
    if (message == WM_SHOWWINDOW) active->hidden = wp == FALSE;
    if (message == WM_SIZE && wp <= SIZE_MAXIMIZED)
      active->minimized = wp == SIZE_MINIMIZED || IsIconic(hwnd);
    forward();
    if (!current()) return result;
    if (message == WM_SHOWWINDOW || message == WM_SIZE) {
      if (active->minimized || active->hidden) active->enter_idle_suspend();
      else {
        if (active->idle_suspended) active->leave_idle_suspend();
        else active->resize();
        if (current() && !active->idle_suspended) active->sync_caption_message(false);
      }
    } else {
      if (message != WM_MOVE && !active->idle_suspended) active->resize();
      if (current()) {
        auto ctrl = active->controller;
        ctrl->NotifyParentWindowPositionChanged();
      }
    }
    return result;
  } catch (...) {
    OutputDebugStringW(L"WebView2 resize_proc exception\n");
    return forwarded ? result : DefSubclassProc(hwnd, message, wp, lp);
  }
}

void close_controller(Host& host, bool keep_standby, bool teardown) {
  FlagGuard guard(host.closing);
  if (auto pending = std::exchange(host.warming, nullptr)) pending->status = E_ABORT;
  // Do not carry rescue-only settings into a later workbench mount.
  if (std::exchange(host.offline_rescue, false)) keep_standby = false;
  close_all_surfaces(!keep_standby);
  cancel_suspend_timer(host);
  ++host.generation;
  ++host.suspend_epoch;
  host.suspend_pending = host.suspend_confirmed = false;
  if (teardown) {
    host.assets = nullptr;
    host.resolve = nullptr;
    host.context = nullptr;
    host.on_msg = nullptr;
    host.on_failed = nullptr;
    host.on_lifecycle = nullptr;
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
  host.deferred_url.clear();
  std::wstring bootstrap;
  bootstrap.swap(host.bootstrap_id);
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
  if (view && host.navigation_start_registered)
    view->remove_NavigationStarting(host.navigation_start_token);
  host.navigation_start_registered = false;
  host.navigation_id = 0;
  if (view && host.new_window_registered)
    view->remove_NewWindowRequested(host.new_window_token);
  host.new_window_registered = false;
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
  if (keep_standby && !host.standby && controller && view && !bootstrap.empty() &&
      retire_document(host, controller.Get(), view.Get(), bootstrap)) {
    host.standby.Swap(controller);
    return;
  }
  if (controller) controller->Close();
}

LRESULT CALLBACK destroy_proc(HWND hwnd, UINT message, WPARAM wp, LPARAM lp,
                              UINT_PTR, DWORD_PTR data) noexcept {
  try {
    auto* ref = reinterpret_cast<DispatchRef*>(data);
    if (message == WM_TIMER && ref && ref->host && wp && wp == ref->host->suspend_timer) {
      auto active = ref->host;
      cancel_suspend_timer(*active);
      active->try_suspend();
      return 0;
    }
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

auto failure_handler(const Owner& owner) {
  return callback<ICoreWebView2ProcessFailedEventHandler, failed_id, ICoreWebView2*,
      ICoreWebView2ProcessFailedEventArgs*>([current = current_view(owner)](auto*, auto* args) {
        auto active = current();
        if (!active || !active->on_failed) return S_OK;
        if (!args) return E_POINTER;
        COREWEBVIEW2_PROCESS_FAILED_KIND kind{};
        const auto status = args->get_ProcessFailedKind(&kind);
        if (SUCCEEDED(status)) active->on_failed(active->context, static_cast<int32_t>(kind));
        return status;
      });
}

// The environment outlives individual controllers, including a tray standby.
// Normal exits after closing the last controller must not reopen the window.
void watch_browser_exit(const Owner& owner) {
  ComPtr<ICoreWebView2Environment5> env;
  if (FAILED(owner->environment->QueryInterface(IID_ICoreWebView2Environment5,
      reinterpret_cast<void**>(env.GetAddressOf()))) || !env) return;
  auto exited = callback<ICoreWebView2BrowserProcessExitedEventHandler,
      IID_ICoreWebView2BrowserProcessExitedEventHandler, ICoreWebView2Environment*,
      ICoreWebView2BrowserProcessExitedEventArgs*>(
      [weak = std::weak_ptr(owner)](auto*, auto* args) {
        if (!args) return E_POINTER;
        COREWEBVIEW2_BROWSER_PROCESS_EXIT_KIND kind{};
        const HRESULT hr = args->get_BrowserProcessExitKind(&kind);
        if (FAILED(hr) || kind != COREWEBVIEW2_BROWSER_PROCESS_EXIT_KIND_FAILED) return hr;
        if (auto host = weak.lock(); host && !host->destroying && !host->tombstone &&
            host->on_failed && host->context) {
          host->on_failed(host->context, COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED);
        }
        return S_OK;
      });
  if (SUCCEEDED(env->add_BrowserProcessExited(exited.Get(), &owner->exit_token)))
    owner->exit_source = std::move(env);
}
