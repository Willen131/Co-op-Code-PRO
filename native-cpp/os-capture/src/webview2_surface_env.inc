// Warm per-profile WebView2 environment pool with 15s one-shot idle eviction.
struct PoolEntry : std::enable_shared_from_this<PoolEntry> {
  std::wstring folder;
  UINT_PTR timer_id = 0;
  bool evicted = false, exit_registered = false;
  bool parked_for_tray = false;
  ComPtr<ICoreWebView2Environment> env;
  ComPtr<ICoreWebView2Controller> keeper;
  std::array<ComPtr<ICoreWebView2Controller>, 2> standby;
  size_t standby_count = 0;
  EventRegistrationToken exit_token{};
  std::vector<std::weak_ptr<Slot>> waiters;
};

thread_local std::map<std::wstring, std::shared_ptr<PoolEntry>, std::less<>> env_pool;
thread_local HWND env_parking = nullptr;
thread_local UINT_PTR next_env_timer = 1;
constexpr UINT kEnvIdleReleaseMs = 15000;
// Coalesce rapid tray restores without leaving the normal 15s eviction
// pending after the host has settled. Acquiring the profile cancels it.
constexpr UINT kTrayEnvReleaseMs = 1500;

inline bool folder_has_live_slots(std::wstring_view folder) {
  for (const auto& [_, s] : slots) {
    if (!s->closed && s->folder == folder) return true;
  }
  return false;
}

inline void close_pool_entry(PoolEntry& entry) noexcept {
  if (entry.evicted) return;
  entry.evicted = true;
  if (env_parking && entry.timer_id) KillTimer(env_parking, entry.timer_id);
  auto parked = std::move(entry.standby);
  entry.standby_count = 0;
  for (auto& c : parked) {
    if (c) c->Close();
  }
  ComPtr<ICoreWebView2Controller> k;
  k.Swap(entry.keeper);
  if (k) k->Close();
  ComPtr<ICoreWebView2Environment> e;
  e.Swap(entry.env);
  if (e && entry.exit_registered) {
    entry.exit_registered = false;
    ComPtr<ICoreWebView2Environment5> e5;
    if (SUCCEEDED(e->QueryInterface(IID_ICoreWebView2Environment5,
        reinterpret_cast<void**>(e5.GetAddressOf()))) && e5) {
      e5->remove_BrowserProcessExited(entry.exit_token);
    }
  }
}

inline bool remove_environment(const std::shared_ptr<PoolEntry>& entry) noexcept {
  auto it = env_pool.find(entry->folder);
  if (it == env_pool.end() || it->second != entry) return false;
  env_pool.erase(it);
  return true;
}

inline void release_idle_environment(std::shared_ptr<PoolEntry> entry) noexcept {
  if (!folder_has_live_slots(entry->folder) && remove_environment(entry)) close_pool_entry(*entry);
}

inline LRESULT CALLBACK env_parking_proc(HWND hwnd, UINT msg, WPARAM wp, LPARAM lp) noexcept {
  try {
    if (msg == WM_TIMER) {
      KillTimer(hwnd, wp);
      for (auto it = env_pool.begin(); it != env_pool.end(); ++it) {
        if (it->second->timer_id == wp) {
          release_idle_environment(it->second);
          break;
        }
      }
      return 0;
    }
  } catch (...) {}
  return DefWindowProcW(hwnd, msg, wp, lp);
}

inline HWND ensure_env_parking() {
  if (env_parking && IsWindow(env_parking)) return env_parking;
  static const ATOM cls = [] {
    WNDCLASSW wc{};
    wc.lpfnWndProc = env_parking_proc;
    wc.hInstance = GetModuleHandleW(nullptr);
    wc.lpszClassName = L"CoopSurfaceEnvParking";
    return RegisterClassW(&wc);
  }();
  if (!cls) return nullptr;
  env_parking = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
      MAKEINTRESOURCEW(cls), nullptr, WS_POPUP, 0, 0, 1, 1,
      nullptr, nullptr, GetModuleHandleW(nullptr), nullptr);
  return env_parking;
}

inline void schedule_env_idle_release(std::wstring_view folder) noexcept {
  if (folder_has_live_slots(folder)) return;
  auto it = env_pool.find(folder);
  if (it == env_pool.end() || it->second->evicted || !it->second->env) return;
  auto entry = it->second;
  HWND hwnd = ensure_env_parking();
  if (entry->evicted || folder_has_live_slots(entry->folder)) return;
  const auto delay = entry->parked_for_tray ? kTrayEnvReleaseMs : kEnvIdleReleaseMs;
  if (!hwnd || !SetTimer(hwnd, entry->timer_id, delay, nullptr))
    release_idle_environment(entry);
}

inline void park_surface_env_pool() {
  // A failed SetTimer closes the entry and can pump COM callbacks.
  std::vector<std::shared_ptr<PoolEntry>> parked;
  for (const auto& [_, entry] : env_pool) {
    entry->parked_for_tray = true;
    parked.push_back(entry);
  }
  for (const auto& entry : parked) {
    if (!entry->evicted) schedule_env_idle_release(entry->folder);
  }
}

inline void shutdown_surface_env_pool() noexcept {
  while (!env_pool.empty()) {
    auto it = env_pool.begin();
    auto dead = std::move(it->second);
    env_pool.erase(it);
    close_pool_entry(*dead);
  }
  if (auto hwnd = std::exchange(env_parking, nullptr)) DestroyWindow(hwnd);
}

inline bool recycle_blank_controller(std::wstring_view folder, ICoreWebView2Environment* env,
                                     ICoreWebView2Controller* ctrl) noexcept {
  if (!ctrl || !env || folder.ends_with(L"\\private")) return false;
  auto it = env_pool.find(folder);
  if (it == env_pool.end()) return false;
  auto entry = it->second;
  const auto can_park = [&] {
    return !entry->evicted && entry->env.Get() == env &&
           entry->standby_count < entry->standby.size();
  };
  if (!can_park()) return false;
  HWND park = ensure_env_parking();
  if (!park) return false;
  ComPtr<ICoreWebView2> page;
  if (SUCCEEDED(ctrl->get_CoreWebView2(&page)) && page) {
    ComPtr<ICoreWebView2_3> v3;
    if (SUCCEEDED(page->QueryInterface(IID_ICoreWebView2_3,
        reinterpret_cast<void**>(v3.GetAddressOf()))) && v3) v3->Resume();
  }
  // COM calls may pump a nested eviction, shutdown or another slot close.
  if (FAILED(ctrl->put_IsVisible(FALSE)) || FAILED(ctrl->put_ParentWindow(park)) ||
      FAILED(ctrl->put_ZoomFactor(1.0)) || !can_park()) return false;
  entry->standby[entry->standby_count++] = ctrl;
  return true;
}

inline HRESULT Slot::create_controller(ICoreWebView2Environment* env) {
  if (!env) return E_POINTER;
  // A WebView2 policy or environment override can redirect all profiles to one UDF.
  ComPtr<ICoreWebView2Environment7> info;
  auto hr = env->QueryInterface(IID_ICoreWebView2Environment7,
                               reinterpret_cast<void**>(info.GetAddressOf()));
  if (FAILED(hr)) return hr;
  TaskString actual;
  hr = info->get_UserDataFolder(&actual.value);
  if (FAILED(hr)) return hr;
  if (!actual.value ||
      CompareStringOrdinal(folder.c_str(), -1, profile_path(actual.value).c_str(), -1,
                           TRUE) != CSTR_EQUAL) return E_ACCESSDENIED;
  if (closed) return E_ABORT;
  environment = env;
  if (folder.ends_with(L"\\private")) {
    auto done = callback<ControllerHandler, ctrl_id, HRESULT, ICoreWebView2Controller*>(
        [weak = weak_from_this()](HRESULT status, auto* ctrl) {
          auto slot = weak.lock();
          if (!slot || slot->closed) {
            if (ctrl) ctrl->Close();
          } else {
            HRESULT result = E_FAIL;
            try { result = slot->attach(status, ctrl); }
            catch (...) { OutputDebugStringW(L"WebView2 surface attach failed"); }
            slot->finish(result);
          }
          return S_OK;
        });
    ComPtr<ICoreWebView2Environment10> modern;
    hr = env->QueryInterface(IID_ICoreWebView2Environment10,
        reinterpret_cast<void**>(modern.GetAddressOf()));
    if (FAILED(hr)) return hr;
    ComPtr<ICoreWebView2ControllerOptions> options;
    hr = modern->CreateCoreWebView2ControllerOptions(&options);
    if (FAILED(hr)) return hr;
    hr = options->put_IsInPrivateModeEnabled(TRUE);
    if (FAILED(hr)) return hr;
    return modern->CreateCoreWebView2ControllerWithOptions(child, options.Get(), done.Get());
  }
  HWND host_hwnd = ensure_env_parking();
  if (!host_hwnd) host_hwnd = child;
  auto done = callback<ControllerHandler, ctrl_id, HRESULT, ICoreWebView2Controller*>(
      [weak = weak_from_this(), key_folder = folder, origin = environment](HRESULT status, auto* ctrl) {
        auto slot = weak.lock();
        if (!slot || slot->closed || !slot->child) {
          if (ctrl && (FAILED(status) || !recycle_blank_controller(key_folder, origin.Get(), ctrl)))
            ctrl->Close();
        } else {
          HRESULT result = status;
          if (SUCCEEDED(result) && ctrl) result = ctrl->put_ParentWindow(slot->child);
          if (SUCCEEDED(result)) {
            try { result = slot->attach(result, ctrl); }
            catch (...) { result = E_FAIL; OutputDebugStringW(L"WebView2 surface attach failed"); }
          } else if (ctrl) {
            ctrl->Close();
          }
          slot->finish(result);
        }
        return S_OK;
      });
  return env->CreateCoreWebView2Controller(host_hwnd, done.Get());
}

inline HRESULT acquire_pooled_environment(Slot& slot) {
  if (auto it = env_pool.find(slot.folder); it != env_pool.end() && !it->second->evicted) {
    auto entry = it->second;
    entry->parked_for_tray = false;
    if (env_parking && entry->timer_id) KillTimer(env_parking, entry->timer_id);
    while (entry->standby_count) {
      auto ctrl = std::move(entry->standby[--entry->standby_count]);
      if (ctrl && SUCCEEDED(ctrl->put_ParentWindow(slot.child)) && !entry->evicted && !slot.closed) {
        slot.environment = entry->env;
        return slot.attach(S_OK, ctrl.Get());
      }
      if (ctrl) ctrl->Close();
      if (entry->evicted || slot.closed) return E_ABORT;
    }
    if (entry->env) {
      auto env = entry->env;
      const auto hr = slot.create_controller(env.Get());
      if (SUCCEEDED(hr)) return hr;
      if (slot.closed || !remove_environment(entry)) return hr;
      close_pool_entry(*entry);
      if (slot.closed || env_pool.contains(slot.folder)) return hr;
    } else {
      entry->waiters.push_back(slot.weak_from_this());
      return S_OK;
    }
  }
  while (env_pool.size() >= 4) {
    auto victim = env_pool.end();
    for (auto it = env_pool.begin(); it != env_pool.end(); ++it) {
      if (it->second->env && !folder_has_live_slots(it->first)) { victim = it; break; }
    }
    if (victim == env_pool.end()) break;
    auto dead = std::move(victim->second);
    env_pool.erase(victim);
    close_pool_entry(*dead);
  }
  auto entry = std::make_shared<PoolEntry>();
  entry->folder = slot.folder;
  entry->timer_id = next_env_timer++;
  entry->waiters.push_back(slot.weak_from_this());
  auto ready = callback<EnvironmentHandler, env_id, HRESULT, ICoreWebView2Environment*>(
      [weak_entry = std::weak_ptr(entry)](HRESULT status, auto* env) {
        auto active = weak_entry.lock();
        if (!active || active->evicted) return S_OK;
        std::vector<std::weak_ptr<Slot>> batch;
        batch.swap(active->waiters);
        if (FAILED(status) || !env) {
          remove_environment(active);
          active->evicted = true;
          for (const auto& w : batch) {
            if (auto s = w.lock(); s && !s->closed) s->finish(FAILED(status) ? status : E_POINTER);
          }
          return S_OK;
        }
        active->env = env;
        ComPtr<ICoreWebView2Environment5> e5;
        if (SUCCEEDED(env->QueryInterface(IID_ICoreWebView2Environment5,
            reinterpret_cast<void**>(e5.GetAddressOf()))) && e5) {
          auto exited = callback<ICoreWebView2BrowserProcessExitedEventHandler,
              IID_ICoreWebView2BrowserProcessExitedEventHandler,
              ICoreWebView2Environment*, ICoreWebView2BrowserProcessExitedEventArgs*>(
              [weak_entry](auto*, auto*) {
                if (auto cur = weak_entry.lock(); cur && !cur->evicted) {
                  remove_environment(cur);
                  close_pool_entry(*cur);
                }
                return S_OK;
              });
          if (SUCCEEDED(e5->add_BrowserProcessExited(exited.Get(), &active->exit_token)))
            active->exit_registered = true;
        }
        if (HWND park = ensure_env_parking()) {
          auto keep_done = callback<ControllerHandler, ctrl_id, HRESULT, ICoreWebView2Controller*>(
              [weak_entry](HRESULT hr, auto* ctrl) {
                auto cur = weak_entry.lock();
                if (!cur || cur->evicted || FAILED(hr) || !ctrl) {
                  if (ctrl) ctrl->Close();
                  return S_OK;
                }
                if (FAILED(ctrl->put_IsVisible(FALSE)) || cur->evicted) {
                  ctrl->Close();
                  return S_OK;
                }
                cur->keeper = ctrl;
                schedule_env_idle_release(cur->folder);
                return S_OK;
              });
          env->CreateCoreWebView2Controller(park, keep_done.Get());
        }
        for (const auto& w : batch) {
          if (auto s = w.lock(); s && !s->closed) {
            try { s->finish(s->create_controller(env)); }
            catch (...) { s->finish(E_FAIL); }
          }
        }
        schedule_env_idle_release(active->folder);
        return S_OK;
      });
  // Allocate the callback before publishing a pending entry. A synchronous
  // exception must not leave future tabs waiting on a request that never ran.
  if (slot.closed || !env_pool.emplace(slot.folder, entry).second) return E_ABORT;
  HRESULT hr;
  try { hr = create_environment(slot.folder.c_str(), ready.Get()); }
  catch (const std::bad_alloc&) { hr = E_OUTOFMEMORY; }
  catch (...) { hr = E_FAIL; }
  if (FAILED(hr)) {
    remove_environment(entry);
    entry->evicted = true;
    for (const auto& w : entry->waiters) {
      if (auto s = w.lock(); s && s.get() != &slot && !s->closed) s->finish(hr);
    }
  }
  return hr;
}
